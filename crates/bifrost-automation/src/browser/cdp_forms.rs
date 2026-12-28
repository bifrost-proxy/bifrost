use std::path::Path;

use base64::Engine as _;
use serde_json::{json, Value};

use crate::browser::cdp::CdpSession;
use crate::config::{AutomationError, Result};

pub(crate) const MODERN_SET_VALUE_JS: &str = r#"function(v) {
  const el = (this && this.nodeType === 3) ? this.parentElement : this;
  if (!el) throw new Error('target element is null');
  if (el.disabled || el.readOnly || el.matches(':disabled,[aria-readonly=true],[aria-disabled=true]'))
    throw new Error('target is disabled or read-only');
  if (!el.isContentEditable && !el.matches('textarea,select,input:not([type=file],[type=checkbox],[type=radio],[type=button],[type=submit],[type=reset],[type=image],[type=hidden])'))
    throw new Error('target is not editable');
  const doc = el.ownerDocument || document;
  const win = (doc && doc.defaultView) || window;
  const dispatchInputEvent = (target, eventType, inputType, data, cancelable, targetRange) => {
    const Ctor = win.InputEvent || (typeof InputEvent !== 'undefined' ? InputEvent : null);
    if (Ctor) {
      try {
        const init = {
          bubbles: true,
          composed: true,
          cancelable: Boolean(cancelable),
          inputType,
          data,
        };
        if (targetRange && typeof StaticRange !== 'undefined') {
          try { init.targetRanges = [new StaticRange(targetRange)]; } catch (_) {}
        }
        const ev = new Ctor(eventType, init);
        target.dispatchEvent(ev);
        return ev;
      } catch (_) {}
    }
    const fallback = new (win.Event || Event)(eventType, {
      bubbles: true,
      composed: true,
      cancelable: Boolean(cancelable),
    });
    target.dispatchEvent(fallback);
    return fallback;
  };
  if (typeof el.scrollIntoView === 'function') {
    const r = typeof el.getBoundingClientRect === 'function' ? el.getBoundingClientRect() : null;
    const vw = win && typeof win.innerWidth === 'number' ? win.innerWidth : 0;
    const vh = win && typeof win.innerHeight === 'number' ? win.innerHeight : 0;
    const inView = Boolean(r && r.width > 0 && r.height > 0 && vw > 0 && vh > 0 && r.left >= 0 && r.top >= 0 && r.right <= vw && r.bottom <= vh);
    if (!inView) el.scrollIntoView({ block: 'center', inline: 'center' });
  }
  if (typeof el.focus === 'function') el.focus();
  const inputType = v === '' ? 'deleteContentBackward' : 'insertText';
  const inputData = v === '' ? null : v;
  if (el.isContentEditable) {
    const sel = win.getSelection ? win.getSelection() : null;
    let selectedRange = null;
    if (sel && doc.createRange) {
      const r = doc.createRange();
      r.selectNodeContents(el);
      sel.removeAllRanges();
      sel.addRange(r);
      selectedRange = r;
    }
    const readText = () => (el.textContent ?? '');
    let ok = false;
    try {
      ok = v === ''
        ? doc.execCommand('delete', false)
        : doc.execCommand('insertText', false, v);
    } catch (_) {}
    if (!ok && readText() === v) {
      ok = true;
    }
    if (!ok) {
      const beforeEv = dispatchInputEvent(el, 'beforeinput', inputType, inputData, true, selectedRange);
      if (beforeEv.defaultPrevented || readText() === v) {
        ok = true;
      }
    }
    if (!ok) {
      return { kind: 'contenteditable', needs_cdp_insert: true, value: readText() };
    }
    el.dispatchEvent(new (win.Event || Event)('change', { bubbles: true, composed: true }));
    return { kind: 'contenteditable', value: readText() };
  }
  const tag = (el.tagName || '').toUpperCase();
  if (tag === 'SELECT') {
    const opts = Array.from(el.options || []);
    const m = opts.find(o => o.value === v) || opts.find(o => (o.textContent || '').trim() === v);
    if (!m || m.matches(':disabled')) throw new Error('no enabled matching option');
    el.value = m.value;
    el.dispatchEvent(new (win.Event || Event)('input', { bubbles: true, composed: true }));
    el.dispatchEvent(new (win.Event || Event)('change', { bubbles: true, composed: true }));
    return { kind: 'select', value: el.value, label: (m.textContent || '').trim() };
  }
  if (tag === 'TEXTAREA') {
    const getCS = typeof win.getComputedStyle === 'function'
      ? (n) => win.getComputedStyle(n)
      : (typeof getComputedStyle === 'function' ? (n) => getComputedStyle(n) : null);
    const cs = getCS ? getCS(el) : null;
    const hiddenByDisplay = Boolean(cs && (cs.display === 'none' || cs.visibility === 'hidden'));
    const root = typeof el.getRootNode === 'function' ? el.getRootNode() : doc;
    const active = root && 'activeElement' in root
      ? root.activeElement
      : (doc && 'activeElement' in doc ? doc.activeElement : undefined);
    const focusOk = active === undefined || active === null || active === el;
    let isHiddenProxy = false;
    if (!hiddenByDisplay && focusOk) {
      const r = typeof el.getBoundingClientRect === 'function' ? el.getBoundingClientRect() : null;
      if (r && (r.width <= 4 || r.height <= 4 || r.right < -1000 || r.bottom < -1000)) {
        isHiddenProxy = true;
      }
      if (!isHiddenProxy && cs) {
        const op = parseFloat(cs.opacity);
        if (!Number.isNaN(op) && op <= 0.05) isHiddenProxy = true;
        else if (cs.color === 'rgba(0, 0, 0, 0)' || cs.color === 'transparent') isHiddenProxy = true;
        else if (cs.clip === 'rect(0px, 0px, 0px, 0px)' || (typeof cs.clipPath === 'string' && /inset\(\s*(?:50|100)%/.test(cs.clipPath))) isHiddenProxy = true;
      }
      if (!isHiddenProxy) {
        let p = el.parentElement;
        for (let depth = 0; p && depth < 3; depth++, p = p.parentElement) {
          const pcs = getCS ? getCS(p) : null;
          const ov = pcs ? (pcs.overflow || '') + ' ' + (pcs.overflowX || '') + ' ' + (pcs.overflowY || '') : '';
          if (/(?:hidden|clip)/.test(ov)) {
            const pr = typeof p.getBoundingClientRect === 'function' ? p.getBoundingClientRect() : null;
            if (pr && (pr.width <= 4 || pr.height <= 4)) {
              isHiddenProxy = true;
              break;
            }
          }
        }
      }
    }
    if (isHiddenProxy) {
      const nav = win.navigator || (typeof navigator !== 'undefined' ? navigator : null);
      const plat = String((nav && (nav.platform || nav.userAgent)) || '');
      return {
        kind: 'textarea',
        needs_cdp_insert: true,
        needs_cdp_select_all: true,
        select_all_platform: /mac/i.test(plat) ? 'mac' : 'other',
        value: el.value,
      };
    }
  }
  const proto = tag === 'TEXTAREA' ? win.HTMLTextAreaElement?.prototype : tag === 'INPUT' ? win.HTMLInputElement?.prototype : null;
  const desc = proto ? Object.getOwnPropertyDescriptor(proto, 'value') : null;
  if (desc && typeof desc.set === 'function') desc.set.call(el, v); else el.value = v;
  dispatchInputEvent(el, 'input', inputType, inputData, false, null);
  el.dispatchEvent(new (win.Event || Event)('change', { bubbles: true, composed: true }));
  return { kind: tag === 'TEXTAREA' ? 'textarea' : tag === 'INPUT' ? 'input' : 'generic', value: el.value };
}"#;

// All offsets stay in the browser's native UTF-16 units, including astral
// characters. Never return text from the control to the caller.
const SELECT_TEXT_JS: &str = r#"function({text,prefix,suffix,mode}) {
  const el = (this && this.nodeType === 3) ? this.parentElement : this;
  if (!el) throw new Error('target element is null');
  const doc = el.ownerDocument || document;
  const win = (doc && doc.defaultView) || window;
  const isFormInput = Boolean(el.matches && el.matches('input,textarea'));
  const rich = Boolean(el.isContentEditable);
  if (isFormInput) {
    if (el.type === 'password' ||
        el.matches(':disabled,[readonly],[aria-readonly=true],[aria-disabled=true]') ||
        el.selectionStart == null) {
      throw new Error('target must be an editable non-password text field');
    }
  } else if (rich) {
    if (el.matches && el.matches(':disabled,[readonly],[aria-readonly=true],[aria-disabled=true]')) {
      throw new Error('target must be an editable non-password text field');
    }
  } else if (el.matches && el.matches(':disabled,[aria-disabled=true]')) {
    throw new Error('target element is disabled');
  }
  const value = isFormInput ? (el.value || '') : (el.textContent || '');
  const needle = prefix + text + suffix;
  const index = value.indexOf(needle);
  if (index < 0) throw new Error('text not found in target');
  if (value.indexOf(needle, index + 1) >= 0) throw new Error('ambiguous text, specify prefix or suffix');
  const pos = index + prefix.length;
  const start = mode === 'cursor_after' ? pos + text.length : pos;
  const end = mode === 'cursor_before' ? pos : pos + text.length;
  if (isFormInput || rich) {
    el.focus();
    if (!el.isConnected || el.getRootNode().activeElement !== el ||
        (isFormInput ? el.value : el.textContent) !== value) {
      throw new Error('target changed while focusing');
    }
  } else if (!el.isConnected) {
    throw new Error('target element is disconnected');
  }
  if (isFormInput) {
    el.setSelectionRange(start, end);
  } else {
    const walker = doc.createTreeWalker(el, (win.NodeFilter || NodeFilter).SHOW_TEXT);
    const range = doc.createRange();
    let offset = 0, found = false;
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
      const next = offset + node.length;
      if (!found && start <= next) {
        range.setStart(node, start - offset);
        found = true;
      }
      if (end <= next) {
        range.setEnd(node, end - offset);
        const selection = (win.getSelection ? win.getSelection() : doc.getSelection());
        selection.removeAllRanges();
        selection.addRange(range);
        break;
      }
      offset = next;
    }
    if (!found) throw new Error('text range could not be resolved in target');
  }
  return { start, end };
}"#;

const SELECT_OPTION_JS: &str = r#"function(req) {
  const el = (this && this.nodeType === 3) ? this.parentElement : this;
  if (!el) throw new Error('target element is null');
  const tag = (el.tagName || '').toUpperCase();
  if (tag !== 'SELECT') throw new Error('target element is not a <select> (got ' + tag + ')');
  if (el.matches(':disabled,[aria-disabled=true]')) throw new Error('disabled option');
  if (typeof el.focus === 'function') el.focus();
  const opts = Array.from(el.options || []);
  const values = Array.isArray(req && req.values) ? req.values : [];
  const labels = Array.isArray(req && req.labels) ? req.labels : [];
  const indices = Array.isArray(req && req.indices) ? req.indices : [];
  const isMultiArgs = values.length > 0 || labels.length > 0 || indices.length > 0;
  const additive = Boolean(req && req.additive);
  const matchedIndices = [];
  const pushUnique = (idx) => {
    if (idx < 0 || idx >= opts.length) throw new Error('no matching <option> found in <select>');
    if (opts[idx].matches(':disabled')) throw new Error('disabled option');
    if (!matchedIndices.includes(idx)) matchedIndices.push(idx);
  };
  if (isMultiArgs) {
    for (const v of values) pushUnique(opts.findIndex(o => o.value === v));
    for (const l of labels) pushUnique(opts.findIndex(o => (o.textContent || '').trim() === l || o.label === l));
    for (const i of indices) pushUnique((typeof i === 'number' && i >= 0 && i < opts.length) ? i : -1);
  } else {
    let idx = -1;
    if (req && req.value !== null && req.value !== undefined) idx = opts.findIndex(o => o.value === req.value);
    else if (req && req.label !== null && req.label !== undefined) idx = opts.findIndex(o => (o.textContent || '').trim() === req.label || o.label === req.label);
    else if (req && req.index !== null && req.index !== undefined && req.index >= 0 && req.index < opts.length) idx = req.index;
    pushUnique(idx);
  }
  if (matchedIndices.length > 1 && !el.multiple) {
    throw new Error('target <select> does not support multiple selection');
  }
  if (el.multiple) {
    if (!additive) {
      for (const o of opts) o.selected = false;
    }
    for (const idx of matchedIndices) {
      opts[idx].selected = true;
    }
  } else {
    const idx = matchedIndices[0];
    el.selectedIndex = idx;
    el.value = opts[idx].value;
  }
  el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
  el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
  const selectedOpts = opts.map((o, i) => ({ o, i })).filter(x => x.o.selected);
  const first = selectedOpts[0] || { o: opts[matchedIndices[0]], i: matchedIndices[0] };
  return {
    selected_value: first.o.value,
    selected_label: (first.o.textContent || '').trim(),
    selected_index: first.i,
    selected_values: selectedOpts.map(x => x.o.value),
    selected_labels: selectedOpts.map(x => (x.o.textContent || '').trim()),
    selected_indices: selectedOpts.map(x => x.i),
    multiple: Boolean(el.multiple),
  };
}"#;

const MAX_EXTENSION_UPLOAD_TOTAL_BYTES: u64 = 512 * 1024;

const EXTENSION_UPLOAD_FILES_JS: &str = r#"function(entries) {
  const el = (this && this.nodeType === 3) ? this.parentElement : this;
  if (!el) throw new Error('target file input is null');
  const dt = new DataTransfer();
  for (const item of entries) {
    const bin = atob(item.b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    dt.items.add(new File([bytes], item.name, { type: item.mime || 'application/octet-stream' }));
  }
  el.files = dt.files;
  el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
  el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
  return el.files.length;
}"#;

#[derive(Debug, Clone, Default)]
pub(crate) struct SelectOptionRequest<'a> {
    pub value: Option<&'a str>,
    pub label: Option<&'a str>,
    pub index: Option<usize>,
    pub values: Vec<String>,
    pub labels: Vec<String>,
    pub indices: Vec<usize>,
    pub additive: bool,
}

impl SelectOptionRequest<'_> {
    pub(crate) fn has_selection(&self) -> bool {
        self.value.is_some()
            || self.label.is_some()
            || self.index.is_some()
            || !self.values.is_empty()
            || !self.labels.is_empty()
            || !self.indices.is_empty()
    }
}

const DEFAULT_SELECT_ALL_MODIFIERS: u32 = if cfg!(target_os = "macos") { 4 } else { 2 };

pub(crate) fn select_all_cdp_modifiers(platform: Option<&str>) -> u32 {
    match platform {
        Some("mac") => 4,
        Some("other") => 2,
        _ => DEFAULT_SELECT_ALL_MODIFIERS,
    }
}

impl CdpSession {
    pub async fn set_backend_node_value(
        &mut self,
        backend_node_id: i64,
        value: &str,
    ) -> Result<Value> {
        self.set_element_value(Some(backend_node_id), None, value)
            .await
    }

    pub async fn set_selector_value(&mut self, selector: &str, value: &str) -> Result<Value> {
        self.set_element_value(None, Some(selector), value).await
    }

    pub(crate) async fn select_text_in_session(
        &mut self,
        backend: Option<i64>,
        selector: Option<&str>,
        options: Value,
        sid: Option<&str>,
    ) -> Result<Value> {
        let id = self
            .resolve_target_object_id_in_session(backend, selector, sid)
            .await?;
        let res = self
            .send_scoped_command(
                sid,
                "Runtime.callFunctionOn",
                json!({
                    "objectId":id, "functionDeclaration": SELECT_TEXT_JS,
                    "arguments":[{"value":options}], "returnByValue":true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(crate::browser::cdp_observability::format_cdp_js_exception(
                "select_text failed",
                exc,
            ));
        }
        res.pointer("/result/value")
            .cloned()
            .ok_or_else(|| AutomationError::BrowserCdp("missing selection result".into()))
    }

    pub async fn set_element_value(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        value: &str,
    ) -> Result<Value> {
        self.set_element_value_in_session(backend_node_id, selector, value, None)
            .await
    }

    pub(crate) async fn set_element_value_in_session(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        value: &str,
        oopif_session_id: Option<&str>,
    ) -> Result<Value> {
        let object_id = self
            .resolve_target_object_id_in_session(backend_node_id, selector, oopif_session_id)
            .await?;
        let res = self
            .send_scoped_command(
                oopif_session_id,
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": MODERN_SET_VALUE_JS,
                    "arguments": [{ "value": value }],
                    "returnByValue": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(crate::browser::cdp_observability::format_cdp_js_exception(
                "set_value failed",
                exc,
            ));
        }
        let mut out = res
            .pointer("/result/value")
            .cloned()
            .unwrap_or_else(|| json!({ "kind": "unknown" }));
        if out.get("needs_cdp_insert").and_then(Value::as_bool) == Some(true) {
            let needs_select_all = out
                .get("needs_cdp_select_all")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if needs_select_all {
                let modifiers = select_all_cdp_modifiers(
                    out.get("select_all_platform").and_then(Value::as_str),
                );
                self.send_scoped_command(
                    oopif_session_id,
                    "Input.dispatchKeyEvent",
                    json!({
                        "type": "keyDown",
                        "modifiers": modifiers,
                        "key": "a",
                        "code": "KeyA",
                        "windowsVirtualKeyCode": 65,
                        "nativeVirtualKeyCode": 65,
                        "commands": ["selectAll"]
                    }),
                )
                .await?;
                self.send_scoped_command(
                    oopif_session_id,
                    "Input.dispatchKeyEvent",
                    json!({
                        "type": "keyUp",
                        "modifiers": modifiers,
                        "key": "a",
                        "code": "KeyA",
                        "windowsVirtualKeyCode": 65,
                        "nativeVirtualKeyCode": 65
                    }),
                )
                .await?;
                self.dispatch_backspace_in_session(oopif_session_id).await?;
                if !value.is_empty() {
                    self.send_scoped_command(
                        oopif_session_id,
                        "Input.insertText",
                        json!({ "text": value }),
                    )
                    .await?;
                }
            } else if value.is_empty() {
                self.dispatch_backspace_in_session(oopif_session_id).await?;
            } else {
                self.send_scoped_command(
                    oopif_session_id,
                    "Input.insertText",
                    json!({ "text": value }),
                )
                .await?;
            }
            if let Some(obj) = out.as_object_mut() {
                obj.remove("needs_cdp_insert");
                obj.remove("needs_cdp_select_all");
                obj.remove("select_all_platform");
                obj.insert("method".to_string(), json!("cdp_insert_text"));
                obj.insert("value".to_string(), json!(value));
            }
        }
        Ok(out)
    }

    async fn dispatch_backspace_in_session(
        &mut self,
        oopif_session_id: Option<&str>,
    ) -> Result<()> {
        self.send_scoped_command(
            oopif_session_id,
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyDown",
                "key": "Backspace",
                "code": "Backspace",
                "windowsVirtualKeyCode": 8,
                "nativeVirtualKeyCode": 8
            }),
        )
        .await?;
        self.send_scoped_command(
            oopif_session_id,
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyUp",
                "key": "Backspace",
                "code": "Backspace",
                "windowsVirtualKeyCode": 8,
                "nativeVirtualKeyCode": 8
            }),
        )
        .await?;
        Ok(())
    }

    pub async fn select_option(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        value: Option<&str>,
        label: Option<&str>,
        index: Option<usize>,
    ) -> Result<Value> {
        self.select_option_in_session(backend_node_id, selector, value, label, index, None)
            .await
    }

    pub(crate) async fn select_option_in_session(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        value: Option<&str>,
        label: Option<&str>,
        index: Option<usize>,
        oopif_session_id: Option<&str>,
    ) -> Result<Value> {
        self.select_options_in_session(
            backend_node_id,
            selector,
            SelectOptionRequest {
                value,
                label,
                index,
                ..Default::default()
            },
            oopif_session_id,
        )
        .await
    }

    pub(crate) async fn select_options_in_session(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        req: SelectOptionRequest<'_>,
        oopif_session_id: Option<&str>,
    ) -> Result<Value> {
        if !req.has_selection() {
            return Err(AutomationError::InvalidArgument(
                "select_option requires one of 'value', 'label', 'index', 'values', 'labels', or 'indices'".to_string(),
            ));
        }
        let object_id = self
            .resolve_target_object_id_in_session(backend_node_id, selector, oopif_session_id)
            .await?;
        let req_payload = json!({
            "value": req.value,
            "label": req.label,
            "index": req.index,
            "values": req.values,
            "labels": req.labels,
            "indices": req.indices,
            "additive": req.additive,
        });
        let res = self
            .send_scoped_command(
                oopif_session_id,
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": SELECT_OPTION_JS,
                    "arguments": [{ "value": req_payload }],
                    "returnByValue": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(crate::browser::cdp_observability::format_cdp_js_exception(
                "select_option failed",
                exc,
            ));
        }
        let val = res.pointer("/result/value").cloned().unwrap_or(Value::Null);
        let mut out = json!({
            "selected_value": val.get("selected_value").cloned().unwrap_or(Value::Null),
            "selected_label": val.get("selected_label").cloned().unwrap_or(Value::Null),
            "selected_index": val.get("selected_index").cloned().unwrap_or(Value::Null),
        });
        for key in [
            "selected_values",
            "selected_labels",
            "selected_indices",
            "multiple",
        ] {
            if let Some(v) = val.get(key) {
                out[key] = v.clone();
            }
        }
        Ok(out)
    }

    pub async fn upload_files(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        files: &[String],
    ) -> Result<Value> {
        self.upload_files_in_session(backend_node_id, selector, files, None)
            .await
    }

    pub(crate) async fn upload_files_in_session(
        &mut self,
        backend_node_id: Option<i64>,
        selector: Option<&str>,
        files: &[String],
        oopif_session_id: Option<&str>,
    ) -> Result<Value> {
        if files.is_empty() {
            return Err(AutomationError::InvalidArgument(
                "upload_file requires a non-empty 'files' array".to_string(),
            ));
        }
        self.enable_default_domains().await?;
        let mut resolved_object_id: Option<String> = None;
        let cdp_res = if let Some(node_id) = backend_node_id {
            self.send_scoped_command(
                oopif_session_id,
                "DOM.setFileInputFiles",
                json!({ "files": files, "backendNodeId": node_id }),
            )
            .await
        } else if let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty()) {
            let object_id = self.resolve_selector_object_id(sel).await?;
            resolved_object_id = Some(object_id.clone());
            self.send_command(
                "DOM.setFileInputFiles",
                json!({ "files": files, "objectId": object_id }),
            )
            .await
        } else {
            return Err(AutomationError::InvalidArgument(
                "upload_file requires either 'element_index' or 'selector'".to_string(),
            ));
        };

        if let Err(err) = cdp_res {
            let not_allowed = err.to_string().to_ascii_lowercase().contains("not allowed");
            if !self.is_extension_transport() || !not_allowed {
                return Err(err);
            }
            let object_id = match resolved_object_id {
                Some(oid) => oid,
                None => {
                    self.resolve_target_object_id_in_session(
                        backend_node_id,
                        selector,
                        oopif_session_id,
                    )
                    .await?
                }
            };
            let mut entries = Vec::with_capacity(files.len());
            let mut total_bytes: u64 = 0;
            for raw_path in files {
                let path = Path::new(raw_path);
                let meta = std::fs::metadata(path)?;
                total_bytes = total_bytes.saturating_add(meta.len());
                if total_bytes > MAX_EXTENSION_UPLOAD_TOTAL_BYTES {
                    return Err(AutomationError::InvalidArgument(format!(
                        "upload_file total size exceeds extension native messaging limit ({} bytes)",
                        MAX_EXTENSION_UPLOAD_TOTAL_BYTES
                    )));
                }
                let bytes = std::fs::read(path)?;
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("upload.bin");
                entries.push(json!({
                    "name": name,
                    "mime": "application/octet-stream",
                    "b64": base64::engine::general_purpose::STANDARD.encode(&bytes),
                }));
            }
            let res = self
                .send_scoped_command(
                    oopif_session_id,
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId": object_id,
                        "functionDeclaration": EXTENSION_UPLOAD_FILES_JS,
                        "arguments": [{ "value": entries }],
                        "returnByValue": true
                    }),
                )
                .await?;
            if let Some(exc) = res.get("exceptionDetails") {
                return Err(crate::browser::cdp_observability::format_cdp_js_exception(
                    "upload_file DataTransfer fallback failed",
                    exc,
                ));
            }
            return Ok(json!({
                "uploaded_count": files.len(),
                "files": files,
                "method": "data_transfer_fallback",
            }));
        }
        Ok(json!({ "uploaded_count": files.len(), "files": files }))
    }
}
