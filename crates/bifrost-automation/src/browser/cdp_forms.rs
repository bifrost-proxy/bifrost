use std::path::Path;

use base64::Engine as _;
use serde_json::{json, Value};

use crate::browser::cdp::CdpSession;
use crate::config::{AutomationError, Result};

const MODERN_SET_VALUE_JS: &str = r#"function(v) {
  const el = this;
  if (!el) throw new Error('target element is null');
  if (el.disabled || el.readOnly || el.matches(':disabled,[aria-readonly=true],[aria-disabled=true]'))
    throw new Error('target is disabled or read-only');
  if (!el.isContentEditable && !el.matches('textarea,select,input:not([type=file],[type=checkbox],[type=radio],[type=button],[type=submit],[type=reset],[type=image],[type=hidden])'))
    throw new Error('target is not editable');
  const doc = el.ownerDocument || document;
  const win = (doc && doc.defaultView) || window;
  if (typeof el.scrollIntoView === 'function') el.scrollIntoView({ block: 'center', inline: 'center' });
  if (typeof el.focus === 'function') el.focus();
  if (el.isContentEditable) {
    const sel = win.getSelection ? win.getSelection() : null;
    if (sel && doc.createRange) { const r = doc.createRange(); r.selectNodeContents(el); sel.removeAllRanges(); sel.addRange(r); }
    let ok = false;
    try { ok = doc.execCommand('insertText', false, v); } catch (_) {}
    if (!ok) {
      el.textContent = v;
      try { el.dispatchEvent(new (win.InputEvent || InputEvent)('input', { bubbles: true, composed: true, data: v, inputType: 'insertText' })); }
      catch (_) { el.dispatchEvent(new (win.Event || Event)('input', { bubbles: true, composed: true })); }
    }
    el.dispatchEvent(new (win.Event || Event)('change', { bubbles: true, composed: true }));
    return { kind: 'contenteditable', value: el.textContent ?? '' };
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
  const proto = tag === 'TEXTAREA' ? win.HTMLTextAreaElement?.prototype : tag === 'INPUT' ? win.HTMLInputElement?.prototype : null;
  const desc = proto ? Object.getOwnPropertyDescriptor(proto, 'value') : null;
  if (desc && typeof desc.set === 'function') desc.set.call(el, v); else el.value = v;
  el.dispatchEvent(new (win.Event || Event)('input', { bubbles: true, composed: true }));
  el.dispatchEvent(new (win.Event || Event)('change', { bubbles: true, composed: true }));
  return { kind: tag === 'TEXTAREA' ? 'textarea' : tag === 'INPUT' ? 'input' : 'generic', value: el.value };
}"#;

// All offsets stay in the browser's native UTF-16 units, including astral
// characters. Never return text from the control to the caller.
const SELECT_TEXT_JS: &str = r#"function({text,prefix,suffix,mode}) {
  const el = this, doc = el.ownerDocument;
  const rich = el.isContentEditable;
  if (el.matches(':disabled,[readonly],[aria-readonly=true],[aria-disabled=true]') ||
      (!rich && (!el.matches('input,textarea') || el.type === 'password' || el.selectionStart == null)))
    throw new Error('target must be an editable non-password text field');
  const value = rich ? el.textContent : el.value;
  const needle = prefix + text + suffix;
  const index = value.indexOf(needle);
  if (index < 0) throw new Error('text not found in target');
  if (value.indexOf(needle, index+1) >= 0) throw new Error('ambiguous text, specify prefix or suffix');
  const pos = index + prefix.length;
  const start = mode === 'cursor_after' ? pos + text.length : pos;
  const end = mode === 'cursor_before' ? pos : pos + text.length;
  el.focus();
  if (!el.isConnected || el.getRootNode().activeElement !== el ||
      (rich ? el.textContent : el.value) !== value)
    throw new Error('target changed while focusing');
  if (!rich) {
    el.setSelectionRange(start,end);
  } else {
    const walker = doc.createTreeWalker(el, doc.defaultView.NodeFilter.SHOW_TEXT);
    const range = doc.createRange();
    let offset = 0, found = false;
    for (let node=walker.nextNode(); node; node=walker.nextNode()) {
      const next = offset + node.length;
      if (!found && start <= next) {
        range.setStart(node,start-offset);
        found = true;
      }
      if (end <= next) {
        range.setEnd(node,end-offset);
        const selection = doc.getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
        break;
      }
      offset = next;
    }
  }
  return {start,end};
}"#;

const SELECT_OPTION_JS: &str = r#"function(value, label, index) {
  const el = this;
  if (!el) throw new Error('target element is null');
  const tag = (el.tagName || '').toUpperCase();
  if (tag !== 'SELECT') throw new Error('target element is not a <select> (got ' + tag + ')');
  if (typeof el.focus === 'function') el.focus();
  const opts = Array.from(el.options || []);
  let idx = -1;
  if (value !== null && value !== undefined) idx = opts.findIndex(o => o.value === value);
  else if (label !== null && label !== undefined) idx = opts.findIndex(o => (o.textContent || '').trim() === label || o.label === label);
  else if (index !== null && index !== undefined && index >= 0 && index < opts.length) idx = index;
  if (idx < 0 || idx >= opts.length) throw new Error('no matching <option> found in <select>');
  const m = opts[idx];
  if (el.matches(':disabled,[aria-disabled=true]') || m.matches(':disabled')) throw new Error('disabled option');
  el.selectedIndex = idx;
  el.value = m.value;
  el.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
  el.dispatchEvent(new Event('change', { bubbles: true, composed: true }));
  return { selected_value: m.value, selected_label: (m.textContent || '').trim(), selected_index: idx };
}"#;

const MAX_EXTENSION_UPLOAD_TOTAL_BYTES: u64 = 512 * 1024;

const EXTENSION_UPLOAD_FILES_JS: &str = r#"function(entries) {
  const el = this;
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
        Ok(res
            .pointer("/result/value")
            .cloned()
            .unwrap_or_else(|| json!({ "kind": "unknown" })))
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
        if value.is_none() && label.is_none() && index.is_none() {
            return Err(AutomationError::InvalidArgument(
                "select_option requires one of 'value', 'label', or 'index'".to_string(),
            ));
        }
        let object_id = self
            .resolve_target_object_id_in_session(backend_node_id, selector, oopif_session_id)
            .await?;
        let res = self
            .send_scoped_command(
                oopif_session_id,
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": SELECT_OPTION_JS,
                    "arguments": [{ "value": value }, { "value": label }, { "value": index }],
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
        Ok(json!({
            "selected_value": val.get("selected_value").cloned().unwrap_or(Value::Null),
            "selected_label": val.get("selected_label").cloned().unwrap_or(Value::Null),
            "selected_index": val.get("selected_index").cloned().unwrap_or(Value::Null),
        }))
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
