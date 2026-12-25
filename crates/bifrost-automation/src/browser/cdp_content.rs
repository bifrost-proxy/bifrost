use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::browser::cdp::CdpSession;
use crate::config::{AutomationError, Result};

pub const DEFAULT_EXTRACT_MAX_CHARS: usize = 20_000;
pub const DEFAULT_ACTION_TIMEOUT_MS: u64 = 1_500;
const ACTIONABILITY_POLL_MS: u64 = 100;
const ANIMATION_SETTLE_POLL_MS: u64 = 50;
const ANIMATION_SETTLE_THRESHOLD_PX: f64 = 1.5;

/// Recursive Shadow DOM piercing `querySelectorDeep(root, sel)` helper.
/// Uses `root.querySelector(sel)` first (preserving native `SyntaxError` on invalid selectors),
/// then BFS-traverses any open `el.shadowRoot` trees when the light DOM query returns null.
pub(crate) const DEEP_QUERY_SELECTOR_JS: &str = r#"function querySelectorDeep(root, sel) {
  if (!root || typeof root.querySelector !== 'function') return null;
  const direct = root.querySelector(sel);
  if (direct) return direct;
  const queue = [];
  const scan = (r) => {
    if (!r || typeof r.querySelectorAll !== 'function') return;
    const all = r.querySelectorAll('*');
    for (let i = 0; i < all.length; i++) {
      if (all[i].shadowRoot) queue.push(all[i].shadowRoot);
    }
  };
  scan(root);
  while (queue.length > 0) {
    const sr = queue.shift();
    const hit = sr.querySelector(sel);
    if (hit) return hit;
    scan(sr);
  }
  return null;
}"#;

pub(crate) fn query_selector_deep_expr(selector_json: &str) -> String {
    format!("(() => {{ {DEEP_QUERY_SELECTOR_JS} return querySelectorDeep(document, {selector_json}); }})()")
}

pub(crate) const ACTIONABILITY_FN_JS: &str = r#"function() {
  const el = this;
  if (!el || el.isConnected === false) {
    return { ok: false, ready: false, found: false, occluded: false, reason: 'element is disconnected' };
  }
  if (el.disabled || (typeof el.getAttribute === 'function' && el.getAttribute('aria-disabled') === 'true')) {
    return { ok: false, ready: false, found: true, occluded: false, reason: 'element is disabled' };
  }
  if (typeof el.scrollIntoView === 'function') el.scrollIntoView({ block: 'center', inline: 'center' });
  const style = window.getComputedStyle ? window.getComputedStyle(el) : null;
  if (style && (style.display === 'none' || style.visibility === 'hidden')) {
    return { ok: false, ready: false, found: true, occluded: false, reason: 'element is hidden' };
  }
  const r = typeof el.getBoundingClientRect === 'function'
    ? el.getBoundingClientRect()
    : { left: 0, top: 0, width: 1, height: 1 };
  if (!(r.width > 0 && r.height > 0)) {
    return { ok: false, ready: false, found: true, occluded: false, reason: 'element has zero bounding rect' };
  }
  const x = typeof r.left === 'number' ? r.left : (r.x || 0);
  const y = typeof r.top === 'number' ? r.top : (r.y || 0);
  const cx = x + r.width / 2;
  const cy = y + r.height / 2;
  let occluded = false;
  if (typeof document.elementFromPoint === 'function') {
    const hit = document.elementFromPoint(cx, cy);
    if (hit && hit !== el && !(el.contains && el.contains(hit)) && !(hit.contains && hit.contains(el))) {
      let sameShadow = false;
      let cur = el;
      while (cur) {
        const root = typeof cur.getRootNode === 'function' ? cur.getRootNode() : null;
        if (root && root.host) {
          const host = root.host;
          if (hit === host || (hit.contains && hit.contains(host)) || (host.contains && host.contains(hit))) {
            sameShadow = true;
            break;
          }
          if (typeof root.elementFromPoint === 'function') {
            const innerHit = root.elementFromPoint(cx, cy);
            if (innerHit && (innerHit === el || (el.contains && el.contains(innerHit)) || (innerHit.contains && innerHit.contains(el)))) {
              sameShadow = true;
              break;
            }
          }
          cur = host;
        } else {
          break;
        }
      }
      occluded = !sameShadow;
    }
  }
  return {
    ok: !occluded,
    ready: !occluded,
    found: true,
    occluded,
    reason: occluded ? 'element is occluded by another element' : '',
    cx,
    cy,
    x,
    y,
    width: r.width,
    height: r.height,
  };
}"#;

pub(crate) const EXTRACT_CONTENT_BODY_JS: &str = r#"
let root = null;
if (rootSelector) {
  root = querySelectorDeep(document, rootSelector);
} else if (mainOnly) {
  const candidate = document.querySelector('main, article, [role="main"]');
  const candidateText = candidate ? ((candidate.innerText || candidate.textContent || '').trim()) : '';
  root = candidateText.length >= 40 ? candidate : (document.body || document.documentElement);
} else {
  root = document.body || document.documentElement;
}
if (!root) return { found: false };
const SKIP = new Set(['SCRIPT', 'STYLE', 'NOSCRIPT', 'SVG', 'TEMPLATE', 'IFRAME']);
const NOISE_TAGS = new Set(['NAV', 'FOOTER', 'ASIDE']);
const NOISE_ROLES = new Set(['navigation', 'banner', 'contentinfo']);
function isNoise(node, tag) {
  if (!mainOnly) return false;
  if (NOISE_TAGS.has(tag)) return true;
  const role = (node.getAttribute?.('role') || '').trim().toLowerCase();
  return NOISE_ROLES.has(role);
}
const headings = [];
const links = [];
const seenLinks = new Set();
const mdParts = [];
const textParts = [];
function inlineText(node) {
  if (!node) return '';
  if (node.nodeType === 3) return (node.nodeValue || '').replace(/\s+/g, ' ');
  if (node.nodeType !== 1) return '';
  const tag = (node.tagName || '').toUpperCase();
  if (SKIP.has(tag) || isNoise(node, tag) || node.hidden || node.getAttribute?.('aria-hidden') === 'true') return '';
  let out = '';
  const children = node.shadowRoot ? node.shadowRoot.childNodes : node.childNodes;
  for (let i = 0; i < children.length; i++) out += inlineText(children[i]);
  return out;
}
function renderTable(table) {
  const rowNodes = [];
  const collectRows = (parent) => {
    const chList = parent && parent.children ? parent.children : [];
    for (let i = 0; i < chList.length; i++) {
      const ch = chList[i];
      const t = (ch.tagName || '').toUpperCase();
      if (t === 'TR') rowNodes.push(ch);
      else if (t === 'THEAD' || t === 'TBODY' || t === 'TFOOT') collectRows(ch);
    }
  };
  collectRows(table);
  const rows = [];
  for (let i = 0; i < rowNodes.length; i++) {
    const cells = [];
    const chList = rowNodes[i].children || [];
    for (let j = 0; j < chList.length; j++) {
      const cell = chList[j];
      const ct = (cell.tagName || '').toUpperCase();
      if (ct === 'TH' || ct === 'TD') {
        cells.push(inlineText(cell).trim().replace(/\|/g, '\\|').replace(/\r?\n/g, ' '));
      }
    }
    if (cells.length > 0) rows.push(cells);
  }
  if (rows.length === 0) return;
  let colCount = 0;
  for (let i = 0; i < rows.length; i++) {
    if (rows[i].length > colCount) colCount = rows[i].length;
  }
  if (colCount === 0) return;
  const pad = (r) => {
    const out = r.slice();
    while (out.length < colCount) out.push('');
    return out;
  };
  const header = pad(rows[0]);
  const lines = [
    '| ' + header.join(' | ') + ' |',
    '| ' + header.map(() => '---').join(' | ') + ' |',
  ];
  const textLines = [header.join('\t')];
  for (let i = 1; i < rows.length; i++) {
    const r = pad(rows[i]);
    lines.push('| ' + r.join(' | ') + ' |');
    textLines.push(r.join('\t'));
  }
  mdParts.push('\n\n' + lines.join('\n') + '\n\n');
  textParts.push('\n' + textLines.join('\n') + '\n');
}
function walk(node) {
  if (!node) return;
  if (node.nodeType === 3) {
    const t = (node.nodeValue || '').replace(/\s+/g, ' ');
    if (t.trim()) { mdParts.push(t); textParts.push(t); }
    return;
  }
  if (node.nodeType !== 1) return;
  const tag = (node.tagName || '').toUpperCase();
  if (SKIP.has(tag) || isNoise(node, tag) || node.hidden || node.getAttribute?.('aria-hidden') === 'true') return;
  if (tag === 'TABLE') {
    renderTable(node);
    return;
  }
  if (/^H[1-6]$/.test(tag)) {
    const level = Number(tag.slice(1));
    const t = inlineText(node).trim();
    if (t) {
      if (headings.length < 100) headings.push(t);
      mdParts.push('\n\n' + '#'.repeat(level) + ' ' + t + '\n\n');
      textParts.push('\n' + t + '\n');
    }
    return;
  }
  if (tag === 'PRE') {
    const code = (node.textContent || '').replace(/\n+$/, '');
    if (code.trim()) {
      mdParts.push('\n\n```\n' + code + '\n```\n\n');
      textParts.push('\n' + code + '\n');
    }
    return;
  }
  if (tag === 'CODE') {
    const code = inlineText(node).trim();
    if (code) {
      mdParts.push('`' + code + '`');
      textParts.push(code);
    }
    return;
  }
  if (tag === 'A') {
    const t = inlineText(node).trim();
    const href = node.href || node.getAttribute?.('href') || '';
    if (href && links.length < 200) {
      const key = t + '\0' + href;
      if (!seenLinks.has(key)) {
        seenLinks.add(key);
        links.push({ text: t, href });
      }
    }
    if (t && href) mdParts.push('[' + t + '](' + href + ')');
    else if (t) mdParts.push(t);
    if (t) textParts.push(t);
    return;
  }
  if (tag === 'BR') { mdParts.push('\n'); textParts.push('\n'); return; }
  if (tag === 'LI') {
    const t = inlineText(node).trim();
    if (t) { mdParts.push('\n- ' + t); textParts.push('\n- ' + t); }
    return;
  }
  if (tag === 'BLOCKQUOTE') {
    const t = inlineText(node).trim();
    if (t) { mdParts.push('\n> ' + t + '\n'); textParts.push('\n' + t + '\n'); }
    return;
  }
  const block = tag === 'P' || tag === 'DIV' || tag === 'SECTION' || tag === 'ARTICLE' || tag === 'TR' || tag === 'UL' || tag === 'OL';
  if (block) { mdParts.push('\n'); textParts.push('\n'); }
  const children = node.shadowRoot ? node.shadowRoot.childNodes : node.childNodes;
  for (let i = 0; i < children.length; i++) walk(children[i]);
  if (block) { mdParts.push('\n'); textParts.push('\n'); }
}
walk(root);
const rawMd = mdParts.join('').replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim();
const rawText = textParts.join('').replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim();
const truncated = rawMd.length > maxChars || rawText.length > maxChars;
return {
  found: true,
  title: document.title || '',
  url: location.href || '',
  markdown: rawMd.slice(0, maxChars),
  text: rawText.slice(0, maxChars),
  headings,
  links,
  truncated,
};
"#;

impl CdpSession {
    /// Navigates backward (`delta = -1`) or forward (`delta = 1`) in tab history.
    pub async fn navigate_history(&mut self, forward: bool) -> Result<Value> {
        self.enable_default_domains().await?;
        let history = self
            .send_command("Page.getNavigationHistory", json!({}))
            .await?;
        let current_index = history
            .get("currentIndex")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let entries = history
            .get("entries")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let target_index = if forward {
            current_index + 1
        } else {
            current_index - 1
        };
        if target_index < 0 || (target_index as usize) >= entries.len() {
            let reason = if forward {
                "already at end of history"
            } else {
                "already at start of history"
            };
            return Ok(json!({ "navigated": false, "reason": reason }));
        }

        let entry = &entries[target_index as usize];
        let entry_id = entry.get("id").and_then(Value::as_i64).ok_or_else(|| {
            AutomationError::BrowserCdp(
                "Page.getNavigationHistory entry missing numeric id".to_string(),
            )
        })?;
        self.send_command(
            "Page.navigateToHistoryEntry",
            json!({ "entryId": entry_id }),
        )
        .await?;
        let _ = self.drain_events(Duration::from_millis(20)).await;
        Ok(json!({
            "navigated": true,
            "entry_id": entry_id,
            "url": entry.get("url").and_then(Value::as_str).unwrap_or_default(),
            "title": entry.get("title").and_then(Value::as_str).unwrap_or_default(),
        }))
    }

    /// Reloads the current tab with optional cache bypass and load readiness wait.
    pub async fn reload_page(
        &mut self,
        ignore_cache: bool,
        wait_until: &str,
        timeout_ms: u64,
    ) -> Result<Value> {
        self.enable_default_domains().await?;
        let start_load_seq = self.events.load_event_seq;
        let start_page_load_seq = self.events.page_load_seq;
        self.send_command("Page.reload", json!({ "ignoreCache": ignore_cache }))
            .await?;
        let (loaded, ready_state) = self
            .wait_for_load_state(
                wait_until,
                timeout_ms,
                start_load_seq,
                start_page_load_seq,
                true,
            )
            .await;
        Ok(json!({
            "reloaded": true,
            "ignore_cache": ignore_cache,
            "loaded": loaded,
            "ready_state": ready_state,
            "dialog": self.events.pending_dialog,
            "console_error_count": self.console_error_count(),
        }))
    }

    /// Brings the target tab to the foreground across WebSocket and Extension transports.
    pub async fn activate_tab(&mut self, target_id: &str) -> Result<Value> {
        let bring_err = match self.send_command("Page.bringToFront", json!({})).await {
            Ok(_) => None,
            Err(err) if self.is_broken() => return Err(err),
            Err(err) => Some(err),
        };
        if let Some((client, tab_id)) = self.extension_bridge() {
            let client = client.clone();
            if let Err(err) = client.call("activateTab", json!({ "tabId": tab_id })).await {
                if bring_err.is_some() {
                    return Err(err);
                }
            }
            if client.mode == crate::browser::extension::BridgeProtocolMode::CodexCompat {
                let _ = client.call("focusTab", json!({ "tabId": tab_id })).await;
            }
        } else if let Err(err) = self
            .send_browser_command("Target.activateTarget", json!({ "targetId": target_id }))
            .await
        {
            if self.is_broken() {
                return Err(err);
            }
        }
        Ok(json!({ "tab_id": target_id, "activated": true }))
    }

    /// Extracts clean Markdown, plain text, headings, and links from the page or a subtree.
    pub async fn extract_content(
        &mut self,
        selector: Option<&str>,
        max_chars: usize,
    ) -> Result<Value> {
        self.extract_content_with_options(selector, max_chars, false)
            .await
    }

    /// Extracts clean Markdown, plain text, headings, and links with optional Readability
    /// main-content filtering (`full_page == false` enables `mainOnly` when no `selector` is set).
    pub async fn extract_content_with_options(
        &mut self,
        selector: Option<&str>,
        max_chars: usize,
        full_page: bool,
    ) -> Result<Value> {
        let clamped_max = max_chars.clamp(100, 200_000);
        let trimmed_sel = selector.map(str::trim).filter(|s| !s.is_empty());
        let root_sel_json = match trimmed_sel {
            Some(sel) => serde_json::to_string(sel)?,
            None => "null".to_string(),
        };
        let main_only = !full_page && trimmed_sel.is_none();
        let expr = format!(
            "(() => {{ {DEEP_QUERY_SELECTOR_JS} const rootSelector = {root_sel_json}; const mainOnly = {main_only}; const maxChars = {clamped_max}; {EXTRACT_CONTENT_BODY_JS} }})()"
        );
        let val = self.eval_js(&expr).await?;
        if val.get("found").and_then(Value::as_bool) == Some(false) {
            return Err(AutomationError::NotFound(format!(
                "extract_content root selector '{}' not found",
                selector.unwrap_or("")
            )));
        }
        Ok(json!({
            "title": val.get("title").and_then(Value::as_str).unwrap_or_default(),
            "url": val.get("url").and_then(Value::as_str).unwrap_or_default(),
            "markdown": val.get("markdown").and_then(Value::as_str).unwrap_or_default(),
            "text": val.get("text").and_then(Value::as_str).unwrap_or_default(),
            "headings": val.get("headings").cloned().unwrap_or_else(|| json!([])),
            "links": val.get("links").cloned().unwrap_or_else(|| json!([])),
            "truncated": val.get("truncated").and_then(Value::as_bool).unwrap_or(false),
        }))
    }

    /// Playwright-style bounded actionability check before interactive mutations.
    /// Zero extra delay when the element is already connected, enabled, visible, unobstructed, and stationary.
    pub async fn ensure_actionable(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        timeout_ms: u64,
    ) -> Result<()> {
        self.ensure_actionable_with_options(backend_node_id, selector, timeout_ms, false, None)
            .await
    }

    pub async fn ensure_actionable_with_options(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        timeout_ms: u64,
        force: bool,
        oopif_session_id: Option<&str>,
    ) -> Result<()> {
        let sel = selector.map(str::trim).filter(|s| !s.is_empty());
        if backend_node_id.is_none() && sel.is_none() {
            return Ok(());
        }
        let clamped_timeout = timeout_ms.min(30_000);
        let deadline = Instant::now() + Duration::from_millis(clamped_timeout);
        let mut prev_pos: Option<(f64, f64)> = None;

        loop {
            let probe = if let Some(node_id) = backend_node_id {
                match self
                    .resolve_backend_node_object_id_in_session(node_id, oopif_session_id)
                    .await
                {
                    Ok(object_id) => {
                        let res = self
                            .send_scoped_command(
                                oopif_session_id,
                                "Runtime.callFunctionOn",
                                json!({
                                    "objectId": object_id,
                                    "functionDeclaration": ACTIONABILITY_FN_JS,
                                    "returnByValue": true
                                }),
                            )
                            .await?;
                        if let Some(exc) = res.get("exceptionDetails") {
                            return Err(AutomationError::BrowserCdp(format!(
                                "actionability check failed: {exc}"
                            )));
                        }
                        res.pointer("/result/value").cloned().unwrap_or(Value::Null)
                    }
                    Err(_) if !self.is_broken() => return Ok(()),
                    Err(e) => return Err(e),
                }
            } else {
                let sel_json = serde_json::to_string(sel.unwrap_or_default())?;
                let expr = format!(
                    "(() => {{\
                        {DEEP_QUERY_SELECTOR_JS}\
                        const el = querySelectorDeep(document, {sel_json});\
                        if (!el) return {{ ok: false, ready: false, found: false, occluded: false, reason: 'element not found' }};\
                        return ({ACTIONABILITY_FN_JS}).call(el);\
                    }})()"
                );
                self.eval_js(&expr).await?
            };

            let parsed = parse_actionability_probe(&probe);
            let effective_ready = if force {
                parsed.ready || (parsed.found && parsed.occluded)
            } else {
                parsed.ready && !parsed.occluded
            };

            if effective_ready {
                if force {
                    return Ok(());
                }
                match (prev_pos, parsed.pos) {
                    (_, None) => return Ok(()),
                    (None, Some(pos)) => {
                        prev_pos = Some(pos);
                        if Instant::now() >= deadline {
                            return Ok(());
                        }
                        // Quick consecutive sample (0ms extra sleep when already stationary).
                        continue;
                    }
                    (Some((px, py)), Some((x, y))) => {
                        if (x - px).abs() < ANIMATION_SETTLE_THRESHOLD_PX
                            && (y - py).abs() < ANIMATION_SETTLE_THRESHOLD_PX
                        {
                            return Ok(());
                        }
                        prev_pos = Some((x, y));
                        let now = Instant::now();
                        if now >= deadline {
                            return Err(AutomationError::BrowserCdp(format!(
                                "element is not actionable after {clamped_timeout}ms: element position is still animating"
                            )));
                        }
                        tokio::time::sleep(
                            (deadline - now).min(Duration::from_millis(ANIMATION_SETTLE_POLL_MS)),
                        )
                        .await;
                        continue;
                    }
                }
            }

            prev_pos = None;
            let now = Instant::now();
            if now >= deadline {
                if !parsed.found {
                    return Err(AutomationError::NotFound(format!(
                        "element not actionable (not found): {}",
                        parsed.reason
                    )));
                }
                return Err(AutomationError::BrowserCdp(format!(
                    "element is not actionable after {clamped_timeout}ms: {}",
                    parsed.reason
                )));
            }
            tokio::time::sleep((deadline - now).min(Duration::from_millis(ACTIONABILITY_POLL_MS)))
                .await;
        }
    }

    /// Configures download behavior (when `download_dir` is provided), optionally waits for
    /// in-progress downloads to settle, and returns tracked downloads with resolved `local_path`.
    pub async fn manage_downloads(
        &mut self,
        download_dir: Option<&str>,
        wait_ms: u64,
    ) -> Result<Value> {
        let dir = download_dir.map(str::trim).filter(|s| !s.is_empty());
        if let Some(path_str) = dir {
            let _ = std::fs::create_dir_all(path_str);
            let browser_res = self
                .send_browser_command(
                    "Browser.setDownloadBehavior",
                    json!({
                        "behavior": "allowAndName",
                        "downloadPath": path_str,
                        "eventsEnabled": true
                    }),
                )
                .await;
            if let Err(err) = browser_res {
                if self.is_broken() {
                    return Err(err);
                }
                let page_res = self
                    .send_command(
                        "Page.setDownloadBehavior",
                        json!({
                            "behavior": "allow",
                            "downloadPath": path_str
                        }),
                    )
                    .await;
                if let Err(err2) = page_res {
                    if self.is_broken() {
                        return Err(err2);
                    }
                }
            }
        }

        let _ = self.drain_events(Duration::from_millis(20)).await;
        if wait_ms > 0 {
            let deadline = Instant::now() + Duration::from_millis(wait_ms.min(60_000));
            while self.downloads().iter().any(|d| d.state == "inProgress") {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let step = (deadline - now).min(Duration::from_millis(50));
                if self.is_extension_transport() {
                    tokio::time::sleep(step).await;
                    let _ = self.drain_events(Duration::ZERO).await;
                } else {
                    let _ = self.drain_events(step).await;
                }
            }
        }

        let downloads: Vec<Value> = self
            .downloads()
            .iter()
            .map(|d| {
                let resolved = dir.map(|base| resolve_download_local_path(base, d));
                json!({
                    "guid": d.guid,
                    "url": d.url,
                    "suggested_filename": d.suggested_filename,
                    "state": d.state,
                    "local_path": resolved.as_ref().map(|r| r.local_path.as_str()),
                    "exists": resolved.as_ref().map(|r| r.exists).unwrap_or(false),
                    "bytes": resolved.and_then(|r| r.bytes),
                })
            })
            .collect();

        Ok(json!({
            "download_dir": dir,
            "downloads": downloads,
        }))
    }

    /// Reads, sets, or clears browser cookies via CDP `Network.*` commands.
    pub async fn manage_cookies(&mut self, args: &Value) -> Result<Value> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("get")
            .trim()
            .to_ascii_lowercase();
        match action.as_str() {
            "get" => {
                let mut params = json!({});
                if let Some(urls) = args.get("urls").and_then(Value::as_array) {
                    params["urls"] = Value::Array(urls.clone());
                } else if let Some(url) = args.get("url").and_then(Value::as_str) {
                    params["urls"] = json!([url]);
                }
                let res = self.send_command("Network.getCookies", params).await?;
                Ok(json!({
                    "action": "get",
                    "cookies": res.get("cookies").cloned().unwrap_or_else(|| json!([])),
                }))
            }
            "set" => {
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AutomationError::InvalidArgument(
                            "cookies set requires non-empty 'name'".to_string(),
                        )
                    })?;
                let value = args.get("value").and_then(Value::as_str).ok_or_else(|| {
                    AutomationError::InvalidArgument("cookies set requires 'value'".to_string())
                })?;
                let mut params = json!({ "name": name, "value": value });
                for (arg_key, cdp_key) in [
                    ("url", "url"),
                    ("domain", "domain"),
                    ("path", "path"),
                    ("secure", "secure"),
                    ("http_only", "httpOnly"),
                    ("httpOnly", "httpOnly"),
                    ("same_site", "sameSite"),
                    ("sameSite", "sameSite"),
                    ("expires", "expires"),
                ] {
                    if let Some(v) = args.get(arg_key) {
                        if !v.is_null() {
                            params[cdp_key] = v.clone();
                        }
                    }
                }
                let res = self.send_command("Network.setCookie", params).await?;
                Ok(json!({
                    "action": "set",
                    "name": name,
                    "success": res.get("success").and_then(Value::as_bool).unwrap_or(true),
                }))
            }
            "clear" => {
                if let Some(name) = args
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let mut params = json!({ "name": name });
                    for key in ["url", "domain", "path"] {
                        if let Some(v) = args.get(key).and_then(Value::as_str) {
                            params[key] = json!(v);
                        }
                    }
                    self.send_command("Network.deleteCookies", params).await?;
                    Ok(json!({ "action": "clear", "deleted": name }))
                } else {
                    self.send_command("Network.clearBrowserCookies", json!({}))
                        .await?;
                    Ok(json!({ "action": "clear", "cleared_all": true }))
                }
            }
            other => Err(AutomationError::InvalidArgument(format!(
                "unsupported cookies action '{other}' (expected get, set, or clear)"
            ))),
        }
    }

    /// Reads, sets, removes, or clears `localStorage` or `sessionStorage` via `Runtime.evaluate`.
    pub async fn manage_storage(&mut self, args: &Value) -> Result<Value> {
        let kind = args
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("local")
            .trim()
            .to_ascii_lowercase();
        let store_expr = match kind.as_str() {
            "local" => "window.localStorage",
            "session" => "window.sessionStorage",
            other => {
                return Err(AutomationError::InvalidArgument(format!(
                    "unsupported storage kind '{other}' (expected 'local' or 'session')"
                )));
            }
        };
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("get")
            .trim()
            .to_ascii_lowercase();
        match action.as_str() {
            "get" => {
                if let Some(key) = args.get("key").and_then(Value::as_str) {
                    let key_json = serde_json::to_string(key)?;
                    let val = self
                        .eval_js(&format!("{store_expr}.getItem({key_json})"))
                        .await?;
                    Ok(json!({
                        "kind": kind,
                        "action": "get",
                        "key": key,
                        "value": val,
                    }))
                } else {
                    let expr = format!(
                        "(() => {{\
                            const s = {store_expr};\
                            const entries = {{}};\
                            for (let i = 0; i < s.length; i++) {{\
                                const k = s.key(i);\
                                if (k !== null) entries[k] = s.getItem(k);\
                            }}\
                            return entries;\
                        }})()"
                    );
                    let entries = self.eval_js(&expr).await?;
                    let count = entries.as_object().map(|m| m.len()).unwrap_or(0);
                    Ok(json!({
                        "kind": kind,
                        "action": "get",
                        "entries": entries,
                        "count": count,
                    }))
                }
            }
            "set" => {
                let key = args.get("key").and_then(Value::as_str).ok_or_else(|| {
                    AutomationError::InvalidArgument("storage set requires 'key'".to_string())
                })?;
                let value = args.get("value").and_then(Value::as_str).ok_or_else(|| {
                    AutomationError::InvalidArgument("storage set requires 'value'".to_string())
                })?;
                let key_json = serde_json::to_string(key)?;
                let val_json = serde_json::to_string(value)?;
                self.eval_js(&format!(
                    "(() => {{ {store_expr}.setItem({key_json}, {val_json}); return true; }})()"
                ))
                .await?;
                Ok(json!({ "kind": kind, "action": "set", "key": key, "ok": true }))
            }
            "remove" => {
                let key = args.get("key").and_then(Value::as_str).ok_or_else(|| {
                    AutomationError::InvalidArgument("storage remove requires 'key'".to_string())
                })?;
                let key_json = serde_json::to_string(key)?;
                self.eval_js(&format!(
                    "(() => {{ {store_expr}.removeItem({key_json}); return true; }})()"
                ))
                .await?;
                Ok(json!({ "kind": kind, "action": "remove", "key": key, "ok": true }))
            }
            "clear" => {
                self.eval_js(&format!(
                    "(() => {{ {store_expr}.clear(); return true; }})()"
                ))
                .await?;
                Ok(json!({ "kind": kind, "action": "clear", "ok": true }))
            }
            other => Err(AutomationError::InvalidArgument(format!(
                "unsupported storage action '{other}' (expected get, set, remove, or clear)"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ActionabilityProbe {
    pub ready: bool,
    pub found: bool,
    pub occluded: bool,
    pub reason: String,
    pub pos: Option<(f64, f64)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedDownloadPath {
    pub local_path: String,
    pub exists: bool,
    pub bytes: Option<u64>,
}

fn parse_actionability_probe(probe: &Value) -> ActionabilityProbe {
    if probe.is_null() {
        return ActionabilityProbe {
            ready: false,
            found: false,
            occluded: false,
            reason: "element not found".to_string(),
            pos: None,
        };
    }
    let Some(obj) = probe.as_object() else {
        return ActionabilityProbe {
            ready: true,
            found: true,
            occluded: false,
            reason: String::new(),
            pos: None,
        };
    };
    let occluded = obj
        .get("occluded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let pos = match (
        obj.get("x").and_then(Value::as_f64),
        obj.get("y").and_then(Value::as_f64),
    ) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    let Some(ready) = obj
        .get("ok")
        .and_then(Value::as_bool)
        .or_else(|| obj.get("ready").and_then(Value::as_bool))
    else {
        return ActionabilityProbe {
            ready: !occluded,
            found: true,
            occluded,
            reason: if occluded {
                "element is occluded".to_string()
            } else {
                String::new()
            },
            pos,
        };
    };
    let found = obj.get("found").and_then(Value::as_bool).unwrap_or(true);
    let default_reason = if occluded {
        "element is occluded"
    } else {
        "not actionable"
    };
    let reason = obj
        .get("reason")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_reason)
        .to_string();
    ActionabilityProbe {
        ready,
        found,
        occluded,
        reason,
        pos,
    }
}

pub(crate) fn resolve_download_local_path(
    base_dir: &str,
    download: &crate::browser::cdp::DownloadEvent,
) -> ResolvedDownloadPath {
    let base = Path::new(base_dir);
    if !download.suggested_filename.is_empty() {
        let by_name = base.join(&download.suggested_filename);
        if let Ok(meta) = std::fs::metadata(&by_name) {
            return ResolvedDownloadPath {
                local_path: by_name.display().to_string(),
                exists: true,
                bytes: Some(meta.len()),
            };
        }
    }
    if !download.guid.is_empty() {
        let by_guid = base.join(&download.guid);
        if let Ok(meta) = std::fs::metadata(&by_guid) {
            return ResolvedDownloadPath {
                local_path: by_guid.display().to_string(),
                exists: true,
                bytes: Some(meta.len()),
            };
        }
    }
    let name = if !download.suggested_filename.is_empty() {
        download.suggested_filename.as_str()
    } else {
        download.guid.as_str()
    };
    ResolvedDownloadPath {
        local_path: base.join(name).display().to_string(),
        exists: false,
        bytes: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::cdp::DownloadEvent;
    use tempfile::tempdir;

    #[test]
    fn actionability_probe_and_download_path_helpers_cover_all_cases() {
        let p_null = parse_actionability_probe(&Value::Null);
        assert!(!p_null.ready && !p_null.found && p_null.reason == "element not found");

        let p_bool = parse_actionability_probe(&json!(true));
        assert!(p_bool.ready && p_bool.found && !p_bool.occluded);

        let p_plain = parse_actionability_probe(&json!({"x": 10.0, "y": 20.0}));
        assert!(p_plain.ready && p_plain.pos == Some((10.0, 20.0)));

        let p_occ_only = parse_actionability_probe(&json!({"occluded": true}));
        assert!(!p_occ_only.ready && p_occ_only.occluded && p_occ_only.reason.contains("occluded"));

        let p_not_ready = parse_actionability_probe(&json!({"ready": false}));
        assert!(!p_not_ready.ready && p_not_ready.found && p_not_ready.reason == "not actionable");

        let p_gone = parse_actionability_probe(
            &json!({"ok": false, "found": false, "reason": "gone", "occluded": false}),
        );
        assert!(!p_gone.ready && !p_gone.found && p_gone.reason == "gone");

        let p_occ = parse_actionability_probe(
            &json!({"ok": false, "found": true, "occluded": true, "x": 5.0, "y": 6.0}),
        );
        assert!(
            !p_occ.ready
                && p_occ.found
                && p_occ.occluded
                && p_occ.pos == Some((5.0, 6.0))
                && p_occ.reason.contains("occluded")
        );

        let dir = tempdir().unwrap();
        let base = dir.path().to_str().unwrap();
        let dl_no_name = DownloadEvent {
            guid: "g-only".to_string(),
            url: "https://example.com/x".to_string(),
            suggested_filename: String::new(),
            state: "completed".to_string(),
        };
        assert_eq!(
            resolve_download_local_path(base, &dl_no_name),
            ResolvedDownloadPath {
                local_path: dir.path().join("g-only").display().to_string(),
                exists: false,
                bytes: None,
            }
        );

        let dl_named = DownloadEvent {
            guid: "g-missing".to_string(),
            url: "https://example.com/x".to_string(),
            suggested_filename: "report.pdf".to_string(),
            state: "completed".to_string(),
        };
        assert_eq!(
            resolve_download_local_path(base, &dl_named),
            ResolvedDownloadPath {
                local_path: dir.path().join("report.pdf").display().to_string(),
                exists: false,
                bytes: None,
            }
        );

        // Only guid exists on disk -> resolves to guid with exists=true and exact byte size.
        std::fs::write(dir.path().join("g-on-disk"), b"ok123").unwrap();
        let dl_disk = DownloadEvent {
            guid: "g-on-disk".to_string(),
            url: "https://example.com/x".to_string(),
            suggested_filename: "report.pdf".to_string(),
            state: "completed".to_string(),
        };
        assert_eq!(
            resolve_download_local_path(base, &dl_disk),
            ResolvedDownloadPath {
                local_path: dir.path().join("g-on-disk").display().to_string(),
                exists: true,
                bytes: Some(5),
            }
        );

        // Suggested filename exists on disk -> takes precedence over guid!
        std::fs::write(dir.path().join("report.pdf"), b"pdf-content").unwrap();
        assert_eq!(
            resolve_download_local_path(base, &dl_disk),
            ResolvedDownloadPath {
                local_path: dir.path().join("report.pdf").display().to_string(),
                exists: true,
                bytes: Some(11),
            }
        );

        let expr = query_selector_deep_expr("\"#btn\"");
        assert!(expr.contains("querySelectorDeep"));
        assert!(expr.contains("shadowRoot"));
        assert!(ACTIONABILITY_FN_JS.contains("elementFromPoint"));
        assert!(EXTRACT_CONTENT_BODY_JS.contains("mainOnly"));
        assert!(EXTRACT_CONTENT_BODY_JS.contains("renderTable"));
    }
}
