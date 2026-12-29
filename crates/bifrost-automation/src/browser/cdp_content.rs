use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::browser::cdp::CdpSession;
pub(crate) use crate::browser::cdp_dom::{
    query_selector_deep_expr, ACTIONABILITY_FN_JS, DEEP_QUERY_SELECTOR_JS,
};
use crate::config::{AutomationError, Result};

pub const DEFAULT_EXTRACT_MAX_CHARS: usize = 20_000;
pub const DEFAULT_ACTION_TIMEOUT_MS: u64 = 1_500;
const ACTIONABILITY_POLL_MS: u64 = 100;
const ANIMATION_SETTLE_POLL_MS: u64 = 50;
const ANIMATION_SETTLE_THRESHOLD_PX: f64 = 1.5;

pub(crate) const EXTRACT_CONTENT_BODY_JS: &str = r#"
let root = __bifrostRootOverride;
if (!root) {
  if (rootSelector) {
    root = querySelectorDeep(document, rootSelector);
  } else if (mainOnly) {
    const candidate = document.querySelector('main, article, [role="main"]');
    const candidateText = candidate ? ((candidate.innerText || candidate.textContent || '').trim()) : '';
    root = candidateText.length >= 40 ? candidate : (document.body || document.documentElement);
  } else {
    root = document.body || document.documentElement;
  }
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
let totalHeadings = 0;
const links = [];
let totalLinks = 0;
let skippedIframes = 0;
const seenLinks = new Set();
const mdParts = [];
const textParts = [];
function isHiddenNode(node) {
  if (!node || node.nodeType !== 1) return false;
  if (node.hidden || node.getAttribute?.('aria-hidden') === 'true') return true;
  const view = (node.ownerDocument && node.ownerDocument.defaultView) || window;
  if (view && typeof view.getComputedStyle === 'function') {
    const st = view.getComputedStyle(node);
    if (st && (st.display === 'none' || st.visibility === 'hidden')) return true;
  }
  return false;
}
function inlineText(node) {
  if (!node) return '';
  if (node.nodeType === 3) return (node.nodeValue || '').replace(/\s+/g, ' ');
  if (node.nodeType !== 1) return '';
  const tag = (node.tagName || '').toUpperCase();
  if (tag === 'IFRAME') { skippedIframes++; return ''; }
  if (SKIP.has(tag) || isNoise(node, tag) || isHiddenNode(node)) return '';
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
  if (tag === 'IFRAME') { skippedIframes++; return; }
  if (SKIP.has(tag) || isNoise(node, tag) || isHiddenNode(node)) return;
  if (tag === 'TABLE') {
    renderTable(node);
    return;
  }
  if (/^H[1-6]$/.test(tag)) {
    const level = Number(tag.slice(1));
    const t = inlineText(node).trim();
    if (t) {
      totalHeadings++;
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
    if (href) {
      const key = t + '\0' + href;
      if (!seenLinks.has(key)) {
        seenLinks.add(key);
        totalLinks++;
        if (links.length < 200) links.push({ text: t, href });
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
  total_markdown_chars: rawMd.length,
  total_text_chars: rawText.length,
  headings,
  total_headings: totalHeadings,
  links,
  total_links: totalLinks,
  skipped_iframes: skippedIframes,
  truncated,
};
"#;

pub(crate) const DOWNLOAD_CROSS_PROCESS_REPL_HINT: &str = "Custom download_dir is persisted across CLI invocations and replayed on reconnect, while Chromium may reset CDP download behavior if a standalone CDP connection closes. For multi-step download workflows (configure directory -> click -> wait for completion), prefer `bifrost repl` to keep one persistent CDP session.";

pub(crate) fn normalize_download_dir_path(path_str: &str) -> String {
    let trimmed = path_str.trim();
    let path = Path::new(trimmed);
    if path.is_absolute() {
        trimmed.to_string()
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(path).display().to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn build_browser_download_behavior_params(download_path: &str) -> Value {
    json!({
        "behavior": "allowAndName",
        "downloadPath": download_path,
        "eventsEnabled": true
    })
}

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
        self.detach_oopif_sessions().await;
        self.clear_network_inflight();
        let mut saw_crash = self.prepare_crash_recovery().await?;
        let start_load_seq = self.events.load_event_seq;
        let start_page_load_seq = self.events.page_load_seq;
        let start_reloaded_seq = self.events.reloaded_after_crash_seq;
        let (_, cmd_saw_crash) = self
            .send_crash_recovery_command(
                "Page.reload",
                json!({ "ignoreCache": ignore_cache }),
                Duration::from_secs(15),
            )
            .await?;
        saw_crash |= cmd_saw_crash;
        let (loaded, ready_state) = self
            .wait_for_load_state_with_recovery(
                wait_until,
                timeout_ms,
                start_load_seq,
                start_page_load_seq,
                true,
                saw_crash,
                start_reloaded_seq,
            )
            .await;
        let re_enable_now = loaded || !wait_until.trim().eq_ignore_ascii_case("none");
        self.finish_crash_recovery_domains(saw_crash, re_enable_now)
            .await?;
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
            if self.is_broken() || bring_err.is_some() {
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
        self.extract_content_with_format(selector, max_chars, false, "markdown")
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
        self.extract_content_with_format(selector, max_chars, full_page, "markdown")
            .await
    }

    pub async fn extract_content_with_format(
        &mut self,
        selector: Option<&str>,
        max_chars: usize,
        full_page: bool,
        format: &str,
    ) -> Result<Value> {
        let fmt = match format.trim().to_ascii_lowercase().as_str() {
            "" | "markdown" | "md" => "markdown",
            "text" | "txt" => "text",
            "both" | "all" => "both",
            other => {
                return Err(AutomationError::InvalidArgument(format!(
                    "unsupported extract_content format '{other}' (expected 'markdown', 'text', or 'both')"
                )));
            }
        };
        let clamped_max = max_chars.clamp(100, 200_000);
        let trimmed_sel = selector.map(str::trim).filter(|s| !s.is_empty());
        let root_sel_json = match trimmed_sel {
            Some(sel) => serde_json::to_string(sel)?,
            None => "null".to_string(),
        };
        let main_only = !full_page && trimmed_sel.is_none();
        let expr = format!(
            "(() => {{ {DEEP_QUERY_SELECTOR_JS} const __bifrostRootOverride = null; const rootSelector = {root_sel_json}; const mainOnly = {main_only}; const maxChars = {clamped_max}; {EXTRACT_CONTENT_BODY_JS} }})()"
        );
        let mut val = self.eval_js(&expr).await?;
        if val.get("found").and_then(Value::as_bool) == Some(false) {
            if let Some(sel) = trimmed_sel {
                if let Some(object_id) = self.resolve_closed_shadow_selector_object_id(sel).await? {
                    val = self
                        .extract_content_from_object(&object_id, clamped_max)
                        .await?;
                }
            }
        }
        if val.get("found").and_then(Value::as_bool) == Some(false) {
            return Err(AutomationError::NotFound(format!(
                "extract_content root selector '{}' not found",
                selector.unwrap_or("")
            )));
        }
        let truncated = val
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let headings = val.get("headings").cloned().unwrap_or_else(|| json!([]));
        let links = val.get("links").cloned().unwrap_or_else(|| json!([]));
        let mut out = json!({
            "title": val.get("title").and_then(Value::as_str).unwrap_or_default(),
            "url": val.get("url").and_then(Value::as_str).unwrap_or_default(),
            "headings": headings,
            "links": links,
            "truncated": truncated,
        });
        if fmt == "markdown" || fmt == "both" {
            out["markdown"] = json!(val
                .get("markdown")
                .and_then(Value::as_str)
                .unwrap_or_default());
        }
        if fmt == "text" || fmt == "both" {
            out["text"] = json!(val.get("text").and_then(Value::as_str).unwrap_or_default());
        }
        if truncated {
            let total_chars = if fmt == "text" {
                val.get("total_text_chars").and_then(Value::as_u64)
            } else {
                val.get("total_markdown_chars").and_then(Value::as_u64)
            };
            if let Some(tc) = total_chars {
                out["total_chars"] = json!(tc);
            }
            out["hint"] = json!(
                "Content was truncated; pass --selector to target a subtree or increase --max-chars."
            );
        }
        let total_headings = val
            .get("total_headings")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let returned_headings = out["headings"].as_array().map(|a| a.len()).unwrap_or(0);
        if total_headings > returned_headings {
            out["omitted_headings"] = json!(total_headings - returned_headings);
        }
        let total_links = val.get("total_links").and_then(Value::as_u64).unwrap_or(0) as usize;
        let returned_links = out["links"].as_array().map(|a| a.len()).unwrap_or(0);
        if total_links > returned_links {
            out["omitted_links"] = json!(total_links - returned_links);
        }
        let skipped_iframes = val
            .get("skipped_iframes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if skipped_iframes > 0 {
            out["skipped_iframes"] = json!(skipped_iframes);
        }
        Ok(out)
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
        let _ = self
            .ensure_actionable_point_with_options(
                backend_node_id,
                selector,
                timeout_ms,
                force,
                oopif_session_id,
            )
            .await?;
        Ok(())
    }

    pub(crate) async fn ensure_actionable_point_with_options(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        timeout_ms: u64,
        force: bool,
        oopif_session_id: Option<&str>,
    ) -> Result<Option<(f64, f64)>> {
        Ok(self
            .ensure_actionable_point_with_frame_info(
                backend_node_id,
                selector,
                timeout_ms,
                force,
                oopif_session_id,
            )
            .await?
            .map(|p| p.click_point))
    }

    pub(crate) async fn ensure_actionable_point_with_frame_info(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        timeout_ms: u64,
        force: bool,
        oopif_session_id: Option<&str>,
    ) -> Result<Option<ProbedActionPoint>> {
        let sel = selector.map(str::trim).filter(|s| !s.is_empty());
        if backend_node_id.is_none() && sel.is_none() {
            return Ok(None);
        }
        let clamped_timeout = timeout_ms.min(30_000);
        let deadline = Instant::now() + Duration::from_millis(clamped_timeout);
        let mut prev_pos: Option<(f64, f64)> = None;
        let mut shadow = super::cdp_shadow::ShadowSearch::waiting();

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
                    Err(e) if !self.is_broken() => {
                        let lower = e.to_string().to_ascii_lowercase();
                        if lower.contains("could not find node")
                            || lower.contains("no node with given id")
                            || lower.contains("does not belong to the document")
                        {
                            return Err(AutomationError::coded(
                                "STALE_ELEMENT_REF",
                                "not_found",
                                format!("cached element (backendNodeId={node_id}) is no longer attached to the DOM"),
                                "DOM changed since last snapshot; call `browser state` to refresh `element_index`.",
                                true,
                                Some(json!({ "backend_node_id": node_id })),
                            ));
                        }
                        if lower.contains("missing objectid") {
                            return Ok(None);
                        }
                        return Err(e);
                    }
                    Err(e) => return Err(e),
                }
            } else {
                let sel_str = sel.unwrap_or_default();
                let sel_json = serde_json::to_string(sel_str)?;
                let expr = format!(
                    "(() => {{\
                        {DEEP_QUERY_SELECTOR_JS}\
                        const el = querySelectorDeep(document, {sel_json});\
                        if (!el) return {{ ok: false, ready: false, found: false, occluded: false, cross_origin_iframes: querySelectorDeep.lastSkippedCrossOriginFrames || 0, reason: 'element not found' }};\
                        return ({ACTIONABILITY_FN_JS}).call(el);\
                    }})()"
                );
                let mut probe_val = self.eval_js(&expr).await?;
                if probe_val.get("found").and_then(Value::as_bool) == Some(false) {
                    if let Some(object_id) = self
                        .poll_shadow_selector(sel_str, &mut shadow, deadline)
                        .await?
                    {
                        probe_val = self.probe_object_actionability(&object_id).await?;
                    }
                }
                probe_val
            };

            let parsed = parse_actionability_probe(&probe);
            let effective_ready = if force {
                parsed.ready || (parsed.found && parsed.occluded)
            } else {
                parsed.ready && !parsed.occluded
            };

            if effective_ready {
                let to_probed = || {
                    parsed.click_point.map(|click_point| ProbedActionPoint {
                        click_point,
                        local_point: parsed.local_point,
                        reached_top: parsed.reached_top,
                    })
                };
                if force {
                    return Ok(to_probed());
                }
                match (prev_pos, parsed.pos) {
                    (_, None) => return Ok(to_probed()),
                    (None, Some(pos)) => {
                        prev_pos = Some(pos);
                        if Instant::now() >= deadline {
                            return Ok(to_probed());
                        }
                        // Quick consecutive sample (0ms extra sleep when already stationary).
                        continue;
                    }
                    (Some((px, py)), Some((x, y))) => {
                        if (x - px).abs() < ANIMATION_SETTLE_THRESHOLD_PX
                            && (y - py).abs() < ANIMATION_SETTLE_THRESHOLD_PX
                        {
                            return Ok(to_probed());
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
                    if parsed.reason.contains("disconnected") {
                        return Err(AutomationError::coded(
                            "STALE_ELEMENT_REF",
                            "not_found",
                            "target element is disconnected from the DOM",
                            "DOM changed since last snapshot; call `browser state` to refresh `element_index`.",
                            true,
                            None,
                        ));
                    }
                    if parsed.cross_origin_iframes > 0 {
                        let count = parsed.cross_origin_iframes;
                        let target_desc = sel.unwrap_or("target");
                        return Err(AutomationError::coded(
                            "ELEMENT_NOT_FOUND",
                            "not_found",
                            format!(
                                "no element matched CSS selector '{target_desc}' ({count} cross-origin iframe(s) could not be searched by selector)"
                            ),
                            "Call `browser state` to inspect OOPIF elements and target them by `element_index`.",
                            true,
                            Some(json!({
                                "selector": sel,
                                "cross_origin_iframes": count
                            })),
                        ));
                    }
                    return Err(AutomationError::NotFound(format!(
                        "element not actionable (not found): {}",
                        parsed.reason
                    )));
                }
                if parsed.occluded {
                    let details = parsed
                        .occluded_by
                        .as_deref()
                        .map(|by| json!({ "occluded_by": by, "selector": sel }));
                    return Err(AutomationError::coded(
                        "ELEMENT_OCCLUDED",
                        "browser_cdp",
                        format!(
                            "element is not actionable after {clamped_timeout}ms: {}",
                            parsed.reason
                        ),
                        "Dismiss the blocking overlay/modal or retry with `--force` / `force: true`.",
                        true,
                        details,
                    ));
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

    /// Applies browser-level `Browser.setDownloadBehavior` (falling back to `Page.setDownloadBehavior`)
    /// on this CDP session and records applied/warning diagnostics.
    pub(crate) async fn apply_download_behavior(&mut self, path_str: &str) -> Result<()> {
        let normalized = normalize_download_dir_path(path_str);
        std::fs::create_dir_all(&normalized)?;
        self.configured_download_dir = Some(normalized.clone());
        let browser_res = self
            .send_browser_command(
                "Browser.setDownloadBehavior",
                build_browser_download_behavior_params(&normalized),
            )
            .await;
        match browser_res {
            Ok(_) => {
                self.download_dir_applied = Some(true);
                self.download_dir_warning = None;
                Ok(())
            }
            Err(err) => {
                if self.is_broken() {
                    return Err(err);
                }
                let page_res = self
                    .send_command(
                        "Page.setDownloadBehavior",
                        json!({
                            "behavior": "allow",
                            "downloadPath": normalized
                        }),
                    )
                    .await;
                match page_res {
                    Ok(_) => {
                        self.download_dir_applied = Some(true);
                        self.download_dir_warning = None;
                        Ok(())
                    }
                    Err(err2) => {
                        if self.is_broken() {
                            return Err(err2);
                        }
                        self.download_dir_applied = Some(false);
                        self.download_dir_warning = Some(format!(
                            "custom download_dir '{normalized}' could not be applied via CDP (Browser.setDownloadBehavior: {err}; Page.setDownloadBehavior: {err2}); falling back to browser default download directory"
                        ));
                        Ok(())
                    }
                }
            }
        }
    }

    /// Configures download behavior (when `download_dir` is provided), optionally waits for
    /// in-progress downloads to settle, and returns tracked downloads with resolved `local_path`.
    pub async fn manage_downloads(
        &mut self,
        download_dir: Option<&str>,
        wait_ms: u64,
    ) -> Result<Value> {
        self.manage_downloads_with_fallback(download_dir, None, wait_ms)
            .await
    }

    pub(crate) async fn manage_downloads_with_fallback(
        &mut self,
        download_dir: Option<&str>,
        fallback_dir: Option<&str>,
        wait_ms: u64,
    ) -> Result<Value> {
        let explicit = download_dir.map(str::trim).filter(|s| !s.is_empty());
        let fallback = fallback_dir.map(str::trim).filter(|s| !s.is_empty());

        let dir_to_configure = if let Some(path_str) = explicit {
            Some(path_str)
        } else if self.configured_download_dir.is_none() {
            fallback
        } else {
            None
        };

        if let Some(path_str) = dir_to_configure {
            self.apply_download_behavior(path_str).await?;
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

        let configured_dir = self.configured_download_dir.clone();
        let default_dir = detect_default_download_dir();
        let mut applied = self.download_dir_applied.unwrap_or(true);
        let mut fell_back_to_default = false;
        let is_ext = self.is_extension_transport();

        let downloads: Vec<Value> = self
            .downloads()
            .iter()
            .map(|d| {
                let resolved = match (configured_dir.as_deref(), default_dir.as_deref(), applied) {
                    (Some(req), Some(def), false) => {
                        let from_def = resolve_download_local_path(def, d);
                        if from_def.exists || req == def {
                            Some(from_def)
                        } else {
                            let from_req = resolve_download_local_path(req, d);
                            if from_req.exists {
                                Some(from_req)
                            } else {
                                Some(from_def)
                            }
                        }
                    }
                    (Some(req), Some(def), true) => {
                        let from_req = resolve_download_local_path(req, d);
                        if !from_req.exists && is_ext && req != def {
                            let from_def = resolve_download_local_path(def, d);
                            if from_def.exists {
                                fell_back_to_default = true;
                                Some(from_def)
                            } else {
                                Some(from_req)
                            }
                        } else {
                            Some(from_req)
                        }
                    }
                    (Some(req), None, _) => Some(resolve_download_local_path(req, d)),
                    (None, Some(def), _) => Some(resolve_download_local_path(def, d)),
                    (None, None, _) => None,
                };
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

        if fell_back_to_default {
            applied = false;
            self.download_dir_applied = Some(false);
            if self.download_dir_warning.is_none() {
                self.download_dir_warning = Some(format!(
                    "custom download_dir '{}' was not honored by the browser extension debugger; download was detected in default directory '{}'",
                    configured_dir.as_deref().unwrap_or_default(),
                    default_dir.as_deref().unwrap_or_default(),
                ));
            }
        }

        let effective_dir = if !applied {
            default_dir.clone().or_else(|| configured_dir.clone())
        } else {
            configured_dir.clone().or_else(|| default_dir.clone())
        };
        let reported_dir = configured_dir.or(default_dir);

        let mut resp = json!({
            "download_dir": reported_dir,
            "download_dir_applied": applied,
            "download_dir_effective": effective_dir,
            "downloads": downloads,
            "hint": DOWNLOAD_CROSS_PROCESS_REPL_HINT,
        });
        if let Some(warning) = self.download_dir_warning.as_deref() {
            resp["warning"] = json!(warning);
        }
        Ok(resp)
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
                let ok = res.get("success").and_then(Value::as_bool).unwrap_or(true);
                if !ok {
                    return Err(AutomationError::coded(
                        "COOKIE_REJECTED",
                        "browser_cdp",
                        format!("browser rejected cookie '{name}' (Network.setCookie returned success=false)"),
                        "Verify `url`/`domain`, `secure`, and `same_site` attributes match the target origin.",
                        false,
                        Some(json!({ "name": name })),
                    ));
                }
                Ok(json!({
                    "action": "set",
                    "name": name,
                    "success": true,
                }))
            }
            "clear" => {
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let url = args
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let urls: Vec<String> = args
                    .get("urls")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                let domain = args
                    .get("domain")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let clear_all = args.get("all").and_then(Value::as_bool).unwrap_or(false);

                if let Some(cookie_name) = name {
                    let mut params = json!({ "name": cookie_name });
                    if let Some(v) = url {
                        params["url"] = json!(v);
                    }
                    if let Some(v) = domain {
                        params["domain"] = json!(v);
                    }
                    if let Some(v) = path {
                        params["path"] = json!(v);
                    }
                    self.send_command("Network.deleteCookies", params).await?;
                    return Ok(json!({
                        "action": "clear",
                        "cleared_all": false,
                        "deleted": cookie_name,
                        "deleted_count": 1,
                    }));
                }

                if url.is_some() || !urls.is_empty() || domain.is_some() {
                    let query_urls: Vec<String> = if !urls.is_empty() {
                        urls.clone()
                    } else if let Some(u) = url {
                        vec![u.to_string()]
                    } else {
                        let clean = domain.unwrap_or_default().trim_start_matches('.');
                        vec![format!("https://{clean}/"), format!("http://{clean}/")]
                    };
                    let res = self
                        .send_command("Network.getCookies", json!({ "urls": query_urls }))
                        .await?;
                    let listed = res
                        .get("cookies")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let mut seen = HashSet::new();
                    let mut deleted_names = Vec::new();
                    for cookie in listed {
                        let Some(cname) = cookie
                            .get("name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let cdom = cookie
                            .get("domain")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        let cpath = cookie
                            .get("path")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        if let Some(target_dom) = domain {
                            if !cdom.is_some_and(|d| cookie_matches_domain(d, target_dom)) {
                                continue;
                            }
                        }
                        if url.is_some() || !urls.is_empty() {
                            if let Some(d) = cdom {
                                let matches_any_url =
                                    query_urls.iter().any(|qu| cookie_matches_url_host(d, qu));
                                if !matches_any_url {
                                    continue;
                                }
                            }
                        }
                        if let Some(target_path) = path {
                            if cpath != Some(target_path) {
                                continue;
                            }
                        }
                        let dedup_key = (
                            cname.to_string(),
                            cdom.unwrap_or_default().to_ascii_lowercase(),
                            cpath.unwrap_or_default().to_string(),
                        );
                        if !seen.insert(dedup_key) {
                            continue;
                        }
                        let mut del_params = json!({ "name": cname });
                        if let Some(d) = cdom {
                            del_params["domain"] = json!(d);
                        } else if let Some(u) = url.or_else(|| urls.first().map(String::as_str)) {
                            del_params["url"] = json!(u);
                        } else if let Some(d) = domain {
                            del_params["domain"] = json!(d);
                        }
                        if let Some(p) = cpath.or(path) {
                            del_params["path"] = json!(p);
                        }
                        self.send_command("Network.deleteCookies", del_params)
                            .await?;
                        deleted_names.push(cname.to_string());
                    }
                    return Ok(json!({
                        "action": "clear",
                        "cleared_all": false,
                        "deleted_count": deleted_names.len(),
                        "deleted_names": deleted_names,
                        "url": url,
                        "domain": domain,
                    }));
                }

                if clear_all {
                    self.send_command("Network.clearBrowserCookies", json!({}))
                        .await?;
                    Ok(json!({ "action": "clear", "cleared_all": true }))
                } else {
                    Err(AutomationError::InvalidArgument(
                        "cookies clear without 'name', 'url', or 'domain' would delete ALL cookies across the entire browser; pass --url, --domain, or --name to scope deletion, or pass explicit --all (JSON: \"all\": true) to confirm clearing all browser cookies"
                            .to_string(),
                    ))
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
            .or_else(|| args.get("storage_type"))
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
                let meta = self
                    .eval_js(&format!(
                        "(() => {{ const existed = {store_expr}.getItem({key_json}) !== null; {store_expr}.setItem({key_json}, {val_json}); return {{ existed, count: {store_expr}.length }}; }})()"
                    ))
                    .await?;
                Ok(json!({
                    "kind": kind,
                    "action": "set",
                    "key": key,
                    "value_len": value.chars().count(),
                    "existed": meta.get("existed").and_then(Value::as_bool).unwrap_or(false),
                    "count": meta.get("count").and_then(Value::as_u64).unwrap_or(0),
                    "ok": true,
                }))
            }
            "remove" => {
                let key = args.get("key").and_then(Value::as_str).ok_or_else(|| {
                    AutomationError::InvalidArgument("storage remove requires 'key'".to_string())
                })?;
                let key_json = serde_json::to_string(key)?;
                let meta = self
                    .eval_js(&format!(
                        "(() => {{ const existed = {store_expr}.getItem({key_json}) !== null; {store_expr}.removeItem({key_json}); return {{ existed, count: {store_expr}.length }}; }})()"
                    ))
                    .await?;
                Ok(json!({
                    "kind": kind,
                    "action": "remove",
                    "key": key,
                    "existed": meta.get("existed").and_then(Value::as_bool).unwrap_or(false),
                    "count": meta.get("count").and_then(Value::as_u64).unwrap_or(0),
                    "ok": true,
                }))
            }
            "clear" => {
                let meta = self
                    .eval_js(&format!(
                        "(() => {{ const cleared = {store_expr}.length; {store_expr}.clear(); return {{ cleared_count: cleared, count: {store_expr}.length }}; }})()"
                    ))
                    .await?;
                Ok(json!({
                    "kind": kind,
                    "action": "clear",
                    "cleared_count": meta.get("cleared_count").and_then(Value::as_u64).unwrap_or(0),
                    "ok": true,
                }))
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
    pub occluded_by: Option<String>,
    pub cross_origin_iframes: usize,
    pub reason: String,
    pub pos: Option<(f64, f64)>,
    pub click_point: Option<(f64, f64)>,
    pub local_point: Option<(f64, f64)>,
    pub reached_top: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ProbedActionPoint {
    pub click_point: (f64, f64),
    pub local_point: Option<(f64, f64)>,
    pub reached_top: Option<bool>,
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
            occluded_by: None,
            cross_origin_iframes: 0,
            reason: "element not found".to_string(),
            pos: None,
            click_point: None,
            local_point: None,
            reached_top: None,
        };
    }
    let Some(obj) = probe.as_object() else {
        return ActionabilityProbe {
            ready: true,
            found: true,
            occluded: false,
            occluded_by: None,
            cross_origin_iframes: 0,
            reason: String::new(),
            pos: None,
            click_point: None,
            local_point: None,
            reached_top: None,
        };
    };
    let occluded = obj
        .get("occluded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let occluded_by = obj
        .get("occluded_by")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let cross_origin_iframes = obj
        .get("cross_origin_iframes")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let pos = match (
        obj.get("x").and_then(Value::as_f64),
        obj.get("y").and_then(Value::as_f64),
    ) {
        (Some(x), Some(y)) => Some((x, y)),
        _ => None,
    };
    let click_point = match (
        obj.get("click_x").and_then(Value::as_f64),
        obj.get("click_y").and_then(Value::as_f64),
    ) {
        (Some(cx), Some(cy)) if cx.is_finite() && cy.is_finite() => Some((cx, cy)),
        _ => None,
    };
    let local_point = match (
        obj.get("cx").and_then(Value::as_f64),
        obj.get("cy").and_then(Value::as_f64),
    ) {
        (Some(cx), Some(cy)) if cx.is_finite() && cy.is_finite() => Some((cx, cy)),
        _ => None,
    };
    let reached_top = obj.get("reached_top").and_then(Value::as_bool);
    let Some(ready) = obj
        .get("ok")
        .and_then(Value::as_bool)
        .or_else(|| obj.get("ready").and_then(Value::as_bool))
    else {
        return ActionabilityProbe {
            ready: !occluded,
            found: true,
            occluded,
            occluded_by,
            cross_origin_iframes,
            reason: if occluded {
                "element is occluded".to_string()
            } else {
                String::new()
            },
            pos,
            click_point,
            local_point,
            reached_top,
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
        occluded_by,
        cross_origin_iframes,
        reason,
        pos,
        click_point,
        local_point,
        reached_top,
    }
}

pub(crate) fn cookie_matches_domain(cookie_domain: &str, target_domain: &str) -> bool {
    let c = cookie_domain
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    let t = target_domain
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    !c.is_empty() && !t.is_empty() && (c == t || c.ends_with(&format!(".{t}")))
}

pub(crate) fn cookie_matches_url_host(cookie_domain: &str, url_str: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url_str) else {
        return true;
    };
    let Some(host) = parsed.host_str() else {
        return true;
    };
    let h = host.trim().to_ascii_lowercase();
    let c = cookie_domain
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    !c.is_empty() && (h == c || h.ends_with(&format!(".{c}")))
}

pub(crate) fn detect_default_download_dir() -> Option<String> {
    if let Ok(override_dir) = std::env::var("BIFROST_BROWSER_DEFAULT_DOWNLOAD_DIR") {
        let trimmed = override_dir.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    let downloads = home.join("Downloads");
    if downloads.is_dir() {
        Some(downloads.display().to_string())
    } else {
        None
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

        let sample_dl = dir.path().join("my-downloads").display().to_string();
        let params = build_browser_download_behavior_params(&sample_dl);
        assert_eq!(params["behavior"], "allowAndName");
        assert_eq!(params["downloadPath"], sample_dl);
        assert_eq!(params["eventsEnabled"], true);
        assert!(DOWNLOAD_CROSS_PROCESS_REPL_HINT.contains("bifrost repl"));

        let abs = normalize_download_dir_path(base);
        assert_eq!(abs, base);
        let rel = normalize_download_dir_path("relative-downloads-subdir");
        assert!(Path::new(&rel).is_absolute());
        assert!(rel.ends_with("relative-downloads-subdir"));
    }
}
