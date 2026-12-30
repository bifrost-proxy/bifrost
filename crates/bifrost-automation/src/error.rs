use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::AutomationError;

/// Unified machine-readable error payload shared across Core, LocalHost IPC, CUA Helper IPC,
/// CLI, REPL JS Error, MCP `CallToolResult`, Admin HTTP API, and Remote Invoke Relay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StructuredAutomationError {
    pub error_code: String,
    pub kind: String,
    pub retryable: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl StructuredAutomationError {
    pub fn new(
        error_code: impl Into<String>,
        kind: impl Into<String>,
        retryable: bool,
        message: impl Into<String>,
        hint: Option<String>,
        details: Option<Value>,
    ) -> Self {
        Self {
            error_code: error_code.into(),
            kind: kind.into(),
            retryable,
            message: message.into(),
            hint: hint.filter(|h| !h.trim().is_empty()),
            details: details.filter(|d| !d.is_null()),
        }
    }

    pub fn to_json_value(&self) -> Value {
        let mut obj = serde_json::Map::new();
        obj.insert("ok".to_string(), json!(false));
        obj.insert("error_code".to_string(), json!(self.error_code));
        obj.insert("kind".to_string(), json!(self.kind));
        obj.insert("retryable".to_string(), json!(self.retryable));
        obj.insert("message".to_string(), json!(self.message));
        if let Some(hint) = self.hint.as_deref().filter(|s| !s.trim().is_empty()) {
            obj.insert("hint".to_string(), json!(hint));
        }
        if let Some(details) = &self.details {
            obj.insert("details".to_string(), details.clone());
        }
        Value::Object(obj)
    }

    /// Compact single-line JSON encoding (zero pretty-print whitespace waste).
    pub fn to_compact_json(&self) -> String {
        serde_json::to_string(&self.to_json_value()).unwrap_or_else(|_| {
            format!(
                r#"{{"ok":false,"error_code":"{}","kind":"{}","retryable":{},"message":"{}"}}"#,
                self.error_code,
                self.kind,
                self.retryable,
                self.message.replace('"', "'")
            )
        })
    }

    /// Parses a compact JSON error string produced by `to_compact_json` or `to_json_value`.
    pub fn from_json_str(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
            return None;
        }
        let val: Value = serde_json::from_str(trimmed).ok()?;
        if val.get("error_code").and_then(Value::as_str).is_none()
            || val.get("message").and_then(Value::as_str).is_none()
        {
            return None;
        }
        serde_json::from_value(val).ok()
    }

    /// Maps this error to a semantic CLI exit code.
    pub fn exit_code(&self) -> i32 {
        match self.error_code.as_str() {
            "INVALID_ARGUMENT" | "REPL_SYNTAX_ERROR" => 2,
            "SCREEN_LOCKED"
            | "HELPER_NOT_RUNNING"
            | "ACCESSIBILITY_DENIED"
            | "SCREEN_RECORDING_DENIED"
            | "PERMISSION_DENIED"
            | "POLICY_DENIED"
            | "APP_APPROVAL_REQUIRED"
            | "HIGH_RISK_SHORTCUT_BLOCKED"
            | "RATE_LIMITED" => 3,
            "APP_NOT_FOUND" | "WINDOW_NOT_FOUND" | "TAB_NOT_FOUND" | "ELEMENT_NOT_FOUND"
            | "STALE_ELEMENT_REF" | "NOT_FOUND" => 4,
            "WAIT_TIMEOUT" | "RESPONSE_TIMEOUT" | "REPL_TIMEOUT" | "NAVIGATION_TIMEOUT"
            | "CDP_TIMEOUT" => 5,
            "ABORTED" => 6,
            _ => match self.kind.as_str() {
                "invalid_argument" => 2,
                "permission_denied" | "policy_denied" | "screen_locked" | "helper_not_running" => 3,
                "not_found" => 4,
                "timeout" => 5,
                "aborted" => 6,
                _ => 1,
            },
        }
    }

    /// Maps this error to a semantic HTTP status code for Admin API responses.
    pub fn http_status_code(&self) -> u16 {
        match self.error_code.as_str() {
            "INVALID_ARGUMENT" | "REPL_SYNTAX_ERROR" | "COOKIE_REJECTED" => 400,
            "SCREEN_LOCKED"
            | "ACCESSIBILITY_DENIED"
            | "SCREEN_RECORDING_DENIED"
            | "PERMISSION_DENIED"
            | "POLICY_DENIED"
            | "APP_APPROVAL_REQUIRED"
            | "HIGH_RISK_SHORTCUT_BLOCKED" => 403,
            "APP_NOT_FOUND" | "WINDOW_NOT_FOUND" | "TAB_NOT_FOUND" | "ELEMENT_NOT_FOUND"
            | "NOT_FOUND" => 404,
            "WAIT_TIMEOUT" | "RESPONSE_TIMEOUT" | "REPL_TIMEOUT" | "NAVIGATION_TIMEOUT"
            | "CDP_TIMEOUT" => 408,
            "ABORTED" | "STALE_ELEMENT_REF" | "DIALOG_BLOCKED" | "OWNERSHIP_CONFLICT" => 409,
            "ELEMENT_OCCLUDED"
            | "ELEMENT_DISABLED"
            | "ELEMENT_NOT_ACTIONABLE"
            | "REPL_RUNTIME_ERROR"
            | "JS_EVAL_ERROR" => 422,
            "RATE_LIMITED" => 429,
            "UNSUPPORTED_PLATFORM" | "UNSUPPORTED_IN_BRIDGE_MODE" => 501,
            "CDP_TRANSPORT_ERROR"
            | "BRIDGE_DISCONNECTED"
            | "BROWSER_NOT_CONNECTED"
            | "TARGET_CRASHED" => 502,
            _ => match self.kind.as_str() {
                "invalid_argument" => 400,
                "permission_denied" | "policy_denied" | "screen_locked" => 403,
                "helper_not_running" => 503,
                "not_found" => 404,
                "timeout" => 408,
                "aborted" => 409,
                "unsupported" => 501,
                _ => 500,
            },
        }
    }
}

/// Maps macOS Accessibility `AXError` codes to `(error_code, label, hint, retryable)`.
pub fn classify_macos_ax_error(rc: i32) -> (&'static str, &'static str, &'static str, bool) {
    match rc {
        -25202 => (
            "STALE_ELEMENT_REF",
            "kAXErrorInvalidUIElement",
            "Target UI element handle is stale; call computer state to refresh element_index.",
            true,
        ),
        -25204 => (
            "AX_ACTION_FAILED",
            "kAXErrorCannotComplete",
            "App did not complete the AX request; ensure the app is responsive or fall back to coordinate click.",
            true,
        ),
        -25205 => (
            "AX_ATTRIBUTE_UNSUPPORTED",
            "kAXErrorAttributeUnsupported",
            "Element does not support this AX attribute; use click + paste/type_text instead.",
            false,
        ),
        -25206 => (
            "AX_ACTION_UNSUPPORTED",
            "kAXErrorActionUnsupported",
            "Element does not support this AX action; inspect element actions or use coordinate click.",
            false,
        ),
        -25208 => (
            "AX_NOT_IMPLEMENTED",
            "kAXErrorNotImplemented",
            "Application does not expose this Accessibility API; use coordinate actions.",
            false,
        ),
        -25211 => (
            "ACCESSIBILITY_DENIED",
            "kAXErrorAPIDisabled",
            "Enable macOS Accessibility permission via System Settings or `bifrost remote setup --install-helper --launch-helper --open`.",
            false,
        ),
        _ => (
            "AX_ACTION_FAILED",
            "kAXErrorFailure",
            "Accessibility call failed; refresh state or fall back to coordinate action.",
            true,
        ),
    }
}

/// Strips duplicated legacy prefixes (`not found: element not actionable (not found): ...`).
fn clean_message(raw: &str) -> String {
    let mut s = raw.trim();
    loop {
        let stripped = s
            .strip_prefix("Config error: ")
            .or_else(|| s.strip_prefix("Configuration error: "))
            .or_else(|| s.strip_prefix("not found: "))
            .or_else(|| s.strip_prefix("browser cdp error: "))
            .or_else(|| s.strip_prefix("computer use execution error: "))
            .or_else(|| s.strip_prefix("invalid argument: "))
            .or_else(|| s.strip_prefix("permission denied: "))
            .or_else(|| s.strip_prefix("policy denied: "))
            .or_else(|| s.strip_prefix("automation aborted: "))
            .or_else(|| s.strip_prefix("unsupported on this platform: "));
        match stripped {
            Some(next) if next != s => s = next.trim(),
            _ => break,
        }
    }
    if let Some(rest) = s.strip_prefix("element not actionable (not found):") {
        return rest.trim().to_string();
    }
    s.to_string()
}

/// Classifies any `AutomationError` into a stable `StructuredAutomationError`.
pub fn classify_automation_error(err: &AutomationError) -> StructuredAutomationError {
    if let AutomationError::Structured(boxed) = err {
        return (**boxed).clone();
    }

    let raw_msg = match err {
        AutomationError::Io(e) => e.to_string(),
        AutomationError::Json(e) => e.to_string(),
        AutomationError::PermissionDenied(m)
        | AutomationError::PolicyDenied(m)
        | AutomationError::Aborted(m)
        | AutomationError::Unsupported(m)
        | AutomationError::InvalidArgument(m)
        | AutomationError::BrowserCdp(m)
        | AutomationError::ComputerUse(m)
        | AutomationError::NotFound(m) => m.clone(),
        AutomationError::Structured(_) => unreachable!(),
    };
    let msg = clean_message(&raw_msg);
    let lower = msg.to_ascii_lowercase();

    match err {
        AutomationError::Aborted(_) => StructuredAutomationError::new(
            "ABORTED",
            "aborted",
            false,
            msg,
            Some(
                "Reset the emergency kill-switch via `computer abort --reset` before retrying."
                    .to_string(),
            ),
            None,
        ),
        AutomationError::Unsupported(_) => {
            let code = if lower.contains("bridge") || lower.contains("extension") {
                "UNSUPPORTED_IN_BRIDGE_MODE"
            } else {
                "UNSUPPORTED_PLATFORM"
            };
            StructuredAutomationError::new(
                code,
                "unsupported",
                false,
                msg,
                Some(
                    "Use Browser Use via CDP on non-macOS platforms, or switch to Direct CDP (`bifrost browser launch --isolated-profile`)."
                        .to_string(),
                ),
                None,
            )
        }
        AutomationError::PermissionDenied(_) => {
            let (code, kind, retryable, hint) = if lower.contains("screen is locked") {
                (
                    "SCREEN_LOCKED",
                    "screen_locked",
                    true,
                    "Unlock the macOS screen before running interactive Computer Use actions (read-only observe commands work while locked).",
                )
            } else if lower.contains("computer use.app is not running")
                || lower.contains("helper is not running")
            {
                (
                    "HELPER_NOT_RUNNING",
                    "helper_not_running",
                    true,
                    "Run `bifrost remote setup --launch-helper --open` (or check `bifrost remote doctor`) to launch Bifrost Computer Use.app.",
                )
            } else if lower.contains("screen recording") {
                (
                    "SCREEN_RECORDING_DENIED",
                    "permission_denied",
                    false,
                    "Grant Screen Recording permission in System Settings or run `bifrost remote setup --install-helper --launch-helper --open`.",
                )
            } else if lower.contains("accessibility") {
                (
                    "ACCESSIBILITY_DENIED",
                    "permission_denied",
                    false,
                    "Grant Accessibility permission in System Settings or run `bifrost remote setup --install-helper --launch-helper --open`.",
                )
            } else {
                (
                    "PERMISSION_DENIED",
                    "permission_denied",
                    false,
                    "Check local OS permissions via `bifrost computer status` or `bifrost remote doctor`.",
                )
            };
            StructuredAutomationError::new(code, kind, retryable, msg, Some(hint.to_string()), None)
        }
        AutomationError::PolicyDenied(_) => {
            let (code, retryable, hint) = if lower.contains("per-app approval") {
                (
                    "APP_APPROVAL_REQUIRED",
                    true,
                    "Approve the app via `computer approve-app \"<app>\" --mode session` or WebUI Pending Approvals.",
                )
            } else if lower.contains("high-risk shortcut") {
                (
                    "HIGH_RISK_SHORTCUT_BLOCKED",
                    false,
                    "Shortcut is blocked by computer_use.block_high_risk_shortcuts; use a safer action or disable that policy locally.",
                )
            } else if lower.contains("rate limit") {
                (
                    "RATE_LIMITED",
                    true,
                    if lower.contains("browser_use") {
                        "Wait briefly or batch actions to stay within browser_use.max_actions_per_minute."
                    } else {
                        "Wait briefly or batch actions to stay within computer_use.max_actions_per_minute."
                    },
                )
            } else if lower.contains("origin") {
                (
                    "POLICY_DENIED",
                    false,
                    "Origin/capability is restricted by local browser_use policy; check `bifrost remote doctor` or WebUI Settings.",
                )
            } else {
                (
                    "POLICY_DENIED",
                    false,
                    "Operation denied by local automation policy or remote scope; verify scope/policy settings.",
                )
            };
            StructuredAutomationError::new(
                code,
                "policy_denied",
                retryable,
                msg,
                Some(hint.to_string()),
                None,
            )
        }
        AutomationError::InvalidArgument(_) => {
            let (code, hint) = if lower.contains("no cached ax state") {
                (
                    "STALE_ELEMENT_REF",
                    "Call `state` first to capture an AX snapshot and obtain valid `element_index` values.",
                )
            } else if lower.contains("coordinate_space 'image' requires") {
                (
                    "INVALID_ARGUMENT",
                    "Capture a screenshot first or pass `coordinate_space: \"logical\"`.",
                )
            } else if lower.contains("drag_move requires an active drag_start") {
                (
                    "INVALID_ARGUMENT",
                    "Call `drag_start` before `drag_move`, or use single-call `drag`.",
                )
            } else {
                (
                    "INVALID_ARGUMENT",
                    "Fix the invalid/missing parameter and retry.",
                )
            };
            StructuredAutomationError::new(
                code,
                "invalid_argument",
                false,
                msg,
                Some(hint.to_string()),
                None,
            )
        }
        AutomationError::NotFound(_) => {
            if lower.contains("computer use.app is not running")
                || lower.contains("helper is not running")
            {
                return StructuredAutomationError::new(
                    "HELPER_NOT_RUNNING",
                    "not_found",
                    true,
                    msg,
                    Some(
                        "Run `bifrost remote setup --launch-helper --open` (or check `bifrost remote doctor`) to launch Bifrost Computer Use.app."
                            .to_string(),
                    ),
                    None,
                );
            }
            let (code, hint) = if lower.contains("element is disconnected")
                || lower.contains("element_index")
            {
                (
                    "STALE_ELEMENT_REF",
                    "Element is stale or absent from the latest AX snapshot; call `state` to refresh `element_index`.",
                )
            } else if lower.contains("tab '")
                || lower.contains("no open page tabs")
                || lower.contains("no tab matching")
            {
                (
                    "TAB_NOT_FOUND",
                    "Call `browser tabs` to list open tabs or `browser open-tab` to open one.",
                )
            } else if lower.contains("window") {
                (
                    "WINDOW_NOT_FOUND",
                    "Call `computer windows` to list visible windows and their current `window_id`.",
                )
            } else if lower.contains("app") || lower.contains("application") {
                (
                    "APP_NOT_FOUND",
                    "Call `computer apps --include-installed` to verify the application name or bundle ID.",
                )
            } else if lower.contains("selector") || lower.contains("element") {
                (
                    "ELEMENT_NOT_FOUND",
                    "Call `browser state` or `browser wait-for` to verify the element is rendered and check its selector/index.",
                )
            } else {
                (
                    "NOT_FOUND",
                    "Refresh state (`tabs`, `windows`, or `state`) to verify the target still exists.",
                )
            };
            StructuredAutomationError::new(
                code,
                "not_found",
                true,
                msg,
                Some(hint.to_string()),
                None,
            )
        }
        AutomationError::BrowserCdp(_) => classify_browser_cdp_message(msg, &lower),
        AutomationError::ComputerUse(_) => classify_computer_use_message(msg, &lower),
        AutomationError::Io(_) => {
            let is_timeout = lower.contains("timed out") || lower.contains("timeout");
            StructuredAutomationError::new(
                if is_timeout {
                    "CDP_TIMEOUT"
                } else {
                    "IO_ERROR"
                },
                if is_timeout { "timeout" } else { "io" },
                true,
                msg,
                Some(if is_timeout {
                    "Increase timeout_ms or verify the local automation host / browser is responsive."
                } else {
                    "Verify the file path, permissions, and local bridge/host availability."
                }
                .to_string()),
                None,
            )
        }
        AutomationError::Json(_) => StructuredAutomationError::new(
            "JSON_ERROR",
            "json",
            false,
            msg,
            Some("Check JSON payload syntax and field types.".to_string()),
            None,
        ),
        AutomationError::Structured(_) => unreachable!(),
    }
}

fn classify_browser_cdp_message(msg: String, lower: &str) -> StructuredAutomationError {
    if lower.contains("ownership_conflict") || lower.contains("ownership conflict") {
        return StructuredAutomationError::new(
            "OWNERSHIP_CONFLICT",
            "conflict",
            false,
            msg,
            Some(
                "Tab is already claimed by another session; call `browser release-tab` in the owning session or open a new tab."
                    .to_string(),
            ),
            None,
        );
    }
    if lower.contains("target crashed")
        || lower.contains("target_crashed")
        || lower.contains("tab crashed")
        || lower.contains("renderer crashed")
        || lower.contains("inspector.targetcrashed")
    {
        return StructuredAutomationError::new(
            "TARGET_CRASHED",
            "browser_cdp",
            false,
            msg,
            Some(
                "The browser tab renderer crashed. Reload the tab (`browser reload`), navigate to another URL, or close and open a new tab."
                    .to_string(),
            ),
            None,
        );
    }
    if lower.contains("occluded") {
        return StructuredAutomationError::new(
            "ELEMENT_OCCLUDED",
            "browser_cdp",
            true,
            msg,
            Some("Dismiss the covering overlay/modal or retry with `force: true`.".to_string()),
            None,
        );
    }
    if lower.contains("element is disabled") || lower.contains("readonly") {
        return StructuredAutomationError::new(
            "ELEMENT_DISABLED",
            "browser_cdp",
            false,
            msg,
            Some(
                "Wait until the control becomes enabled or inspect form prerequisites via `browser state`."
                    .to_string(),
            ),
            None,
        );
    }
    if lower.contains("could not find node")
        || lower.contains("no node with given id")
        || lower.contains("element is disconnected")
    {
        return StructuredAutomationError::new(
            "STALE_ELEMENT_REF",
            "not_found",
            true,
            msg,
            Some(
                "DOM changed since last snapshot; call `browser state` to refresh `element_index`."
                    .to_string(),
            ),
            None,
        );
    }
    if lower.contains("dialog")
        || lower.contains("beforeunload")
        || lower.contains("browser prompt")
    {
        return StructuredAutomationError::new(
            "DIALOG_BLOCKED",
            "browser_cdp",
            true,
            msg,
            Some(
                "Handle the active JS alert/confirm/prompt via `browser handle-dialog` first."
                    .to_string(),
            ),
            None,
        );
    }
    if lower.contains("wait_for_response timed out") {
        return StructuredAutomationError::new(
            "RESPONSE_TIMEOUT",
            "timeout",
            true,
            msg,
            Some(
                "Check recent observed URLs/statuses in details, adjust `url_pattern`/`status`, or trigger the request after starting the wait."
                    .to_string(),
            ),
            None,
        );
    }
    if lower.contains("wait_for timed out") {
        return StructuredAutomationError::new(
            "WAIT_TIMEOUT",
            "timeout",
            true,
            msg,
            Some(
                "Inspect `browser state` or `details` to check whether the selector is hidden, missing, or blocked by a dialog, or raise `timeout_ms`."
                    .to_string(),
            ),
            None,
        );
    }
    if lower.contains("javascript exception") || lower.contains("invalid selector") {
        return StructuredAutomationError::new(
            "JS_EVAL_ERROR",
            "browser_cdp",
            false,
            msg,
            Some("Fix the JavaScript expression or CSS selector and retry.".to_string()),
            None,
        );
    }
    if lower.contains("cdpcommandtimeouterror")
        || lower.contains("chrome_cdp_command_timeout")
        || lower.contains("timed out")
        || lower.contains("timeout")
    {
        let hint = if lower.contains("extension bridge")
            || lower.contains("cdpcommandtimeouterror")
            || lower.contains("chrome_cdp_command_timeout")
        {
            "Single CDP command timed out (the Codex browser extension enforces a ~10s per-command limit). Split large `browser.eval`/fetch calls or narrow DOM queries and retry; check `browser.status()` only if subsequent calls also fail."
        } else {
            "Verify no modal JS dialog is blocking the tab, then retry or increase `timeout_ms`."
        };
        return StructuredAutomationError::new(
            "CDP_TIMEOUT",
            "timeout",
            true,
            msg,
            Some(hint.to_string()),
            None,
        );
    }
    if lower.contains("detached while handling command")
        || lower.contains("target closed")
        || lower.contains("session closed")
    {
        return StructuredAutomationError::new(
            "CDP_EXECUTION_ERROR",
            "browser_cdp",
            true,
            msg,
            Some(
                "The target tab detached during the CDP command (the bridge itself may still be connected). Re-check `browser.tabs()` and retry on an active tab."
                    .to_string(),
            ),
            None,
        );
    }
    if lower.contains("extension bridge")
        || lower.contains("cdp connect")
        || lower.contains("cdp version probe")
        || lower.contains("cdp tab list")
        || lower.contains("websocket")
        || lower.contains("stream ended")
    {
        return StructuredAutomationError::new(
            "BRIDGE_DISCONNECTED",
            "browser_cdp",
            true,
            msg,
            Some(
                "Run `bifrost browser status` to auto-recover or inspect recovery steps: install Bifrost extension (`bifrost remote setup --install-extension` + load unpacked in chrome://extensions or edge://extensions), install ChatGPT/Codex extension (`codex_compat`), or fall back to `bifrost browser launch` / `--remote-debugging-port=9222`."
                    .to_string(),
            ),
            None,
        );
    }
    StructuredAutomationError::new(
        "CDP_EXECUTION_ERROR",
        "browser_cdp",
        true,
        msg,
        Some(
            "Inspect `browser state` or `browser console` for page errors before retrying."
                .to_string(),
        ),
        None,
    )
}

fn classify_computer_use_message(msg: String, lower: &str) -> StructuredAutomationError {
    if lower.contains("repl execution timed out") || lower.contains("repl browser call timed out") {
        return StructuredAutomationError::new(
            "REPL_TIMEOUT",
            "timeout",
            true,
            msg,
            Some("Reduce loop/wait work or pass a larger `timeout_ms` (up to 120000).".to_string()),
            None,
        );
    }
    if lower.contains("syntaxerror:") {
        let hint = if lower.contains("return not in a function") {
            "Top-level `return` is invalid in QuickJS REPL; return a value via the final expression (for example `({ ok: true });`) or wrap in an IIFE."
        } else {
            "Fix the JavaScript syntax error and retry."
        };
        return StructuredAutomationError::new(
            "REPL_SYNTAX_ERROR",
            "invalid_argument",
            false,
            msg,
            Some(hint.to_string()),
            None,
        );
    }
    if lower.contains("failed to activate application") {
        return StructuredAutomationError::new(
            "APP_NOT_FOUND",
            "not_found",
            false,
            msg,
            Some(
                "Call `computer apps --include-installed` to check exact app name or bundle ID."
                    .to_string(),
            ),
            None,
        );
    }
    if lower.contains("ax action") || lower.contains("select text") {
        return StructuredAutomationError::new(
            "AX_ACTION_FAILED",
            "computer_use",
            true,
            msg,
            Some(
                "Call `computer state` to refresh `element_index` or fall back to coordinate `click`."
                    .to_string(),
            ),
            None,
        );
    }
    StructuredAutomationError::new(
        "COMPUTER_USE_ERROR",
        "computer_use",
        true,
        msg,
        Some("Check `computer status` and `computer state` before retrying.".to_string()),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_all_key_error_categories_with_codes_hints_and_http_exit_codes() {
        let cases = [
            (
                AutomationError::PermissionDenied("macOS screen is locked".into()),
                "SCREEN_LOCKED",
                3,
                403,
            ),
            (
                AutomationError::PermissionDenied("Accessibility permission is required".into()),
                "ACCESSIBILITY_DENIED",
                3,
                403,
            ),
            (
                AutomationError::PermissionDenied("Screen Recording permission is required".into()),
                "SCREEN_RECORDING_DENIED",
                3,
                403,
            ),
            (
                AutomationError::PolicyDenied("target app requires per-app approval".into()),
                "APP_APPROVAL_REQUIRED",
                3,
                403,
            ),
            (
                AutomationError::PolicyDenied("high-risk shortcut 'q' is blocked".into()),
                "HIGH_RISK_SHORTCUT_BLOCKED",
                3,
                403,
            ),
            (
                AutomationError::PolicyDenied("computer_use rate limit exceeded".into()),
                "RATE_LIMITED",
                3,
                429,
            ),
            (
                AutomationError::Aborted("physical Escape".into()),
                "ABORTED",
                6,
                409,
            ),
            (
                AutomationError::Unsupported("only macOS".into()),
                "UNSUPPORTED_PLATFORM",
                1,
                501,
            ),
            (
                AutomationError::InvalidArgument("no cached AX state; call 'state'".into()),
                "STALE_ELEMENT_REF",
                4,
                409,
            ),
            (
                AutomationError::NotFound("tab '99' not found".into()),
                "TAB_NOT_FOUND",
                4,
                404,
            ),
            (
                AutomationError::NotFound(
                    "element not actionable (not found): element is disconnected".into(),
                ),
                "STALE_ELEMENT_REF",
                4,
                409,
            ),
            (
                AutomationError::BrowserCdp("element is occluded by another element".into()),
                "ELEMENT_OCCLUDED",
                1,
                422,
            ),
            (
                AutomationError::BrowserCdp("element is disabled".into()),
                "ELEMENT_DISABLED",
                1,
                422,
            ),
            (
                AutomationError::BrowserCdp("wait_for timed out after 500ms".into()),
                "WAIT_TIMEOUT",
                5,
                408,
            ),
            (
                AutomationError::BrowserCdp("wait_for_response timed out after 500ms".into()),
                "RESPONSE_TIMEOUT",
                5,
                408,
            ),
            (
                AutomationError::BrowserCdp("extension bridge is not running".into()),
                "BRIDGE_DISCONNECTED",
                1,
                502,
            ),
            (
                AutomationError::ComputerUse("repl execution timed out after 200ms".into()),
                "REPL_TIMEOUT",
                5,
                408,
            ),
            (
                AutomationError::ComputerUse("SyntaxError: unexpected token".into()),
                "REPL_SYNTAX_ERROR",
                2,
                400,
            ),
        ];

        for (err, expected_code, expected_exit, expected_http) in cases {
            let s = err.to_structured();
            assert_eq!(s.error_code, expected_code, "for {err:?}");
            assert_eq!(
                s.exit_code(),
                expected_exit,
                "exit_code for {expected_code}"
            );
            assert_eq!(
                s.http_status_code(),
                expected_http,
                "http_status for {expected_code}"
            );
            assert!(s.hint.as_deref().is_some_and(|h| !h.is_empty()));
            let raw = s.to_compact_json();
            let parsed = StructuredAutomationError::from_json_str(&raw).expect("roundtrip");
            assert_eq!(parsed, s);
        }
    }

    #[test]
    fn clean_message_strips_nested_legacy_prefixes() {
        let err = AutomationError::NotFound(
            "Config error: not found: element not actionable (not found): element is disconnected"
                .into(),
        );
        let s = err.to_structured();
        assert_eq!(s.message, "element is disconnected");
        assert_eq!(s.error_code, "STALE_ELEMENT_REF");
    }

    #[test]
    fn classify_macos_ax_errors_covers_standard_codes() {
        assert_eq!(classify_macos_ax_error(-25202).0, "STALE_ELEMENT_REF");
        assert_eq!(classify_macos_ax_error(-25204).0, "AX_ACTION_FAILED");
        assert_eq!(
            classify_macos_ax_error(-25205).0,
            "AX_ATTRIBUTE_UNSUPPORTED"
        );
        assert_eq!(classify_macos_ax_error(-25206).0, "AX_ACTION_UNSUPPORTED");
        assert_eq!(classify_macos_ax_error(-25208).0, "AX_NOT_IMPLEMENTED");
        assert_eq!(classify_macos_ax_error(-25211).0, "ACCESSIBILITY_DENIED");
        assert_eq!(classify_macos_ax_error(-99999).0, "AX_ACTION_FAILED");
    }

    #[test]
    fn structured_variant_roundtrips_with_details() {
        let err = AutomationError::coded(
            "ELEMENT_OCCLUDED",
            "browser_cdp",
            "element #btn is occluded by div#modal",
            "Dismiss div#modal or retry with force=true.",
            true,
            Some(json!({ "occluded_by": "div#modal" })),
        );
        assert_eq!(err.error_code(), "ELEMENT_OCCLUDED");
        assert_eq!(err.to_string(), "element #btn is occluded by div#modal");
        let s = err.to_structured();
        assert_eq!(s.details.as_ref().unwrap()["occluded_by"], "div#modal");
        assert_eq!(StructuredAutomationError::from_json_str("not json"), None);
        assert_eq!(StructuredAutomationError::from_json_str("{}"), None);
    }

    #[test]
    fn screen_locked_and_helper_not_running_have_distinct_semantic_codes_and_guidance() {
        let locked = AutomationError::PermissionDenied(
            "macOS screen is locked; unlock device before Computer Use".into(),
        )
        .to_structured();
        assert_eq!(locked.error_code, "SCREEN_LOCKED");
        assert_eq!(locked.kind, "screen_locked");
        assert!(locked.retryable);
        assert_eq!(locked.exit_code(), 3);
        assert_eq!(locked.http_status_code(), 403);

        let cases = [
            (
                AutomationError::PermissionDenied(
                    "Bifrost Computer Use.app is not running. Run `bifrost remote setup --launch-helper --open`."
                        .into(),
                ),
                "helper_not_running",
                503,
            ),
            (
                AutomationError::NotFound(
                    "Bifrost Computer Use.app helper is not running. Run `bifrost remote setup --launch-helper --open`."
                        .into(),
                ),
                "not_found",
                404,
            ),
        ];
        for (raw, expected_kind, expected_http) in cases {
            let s = raw.to_structured();
            assert_eq!(s.error_code, "HELPER_NOT_RUNNING");
            assert_eq!(s.kind, expected_kind);
            assert!(s.retryable);
            assert_eq!(s.exit_code(), 3);
            assert_eq!(s.http_status_code(), expected_http);
            assert!(s
                .hint
                .as_deref()
                .is_some_and(|h| h.contains("bifrost remote setup --launch-helper --open")));
        }
    }

    #[test]
    fn classifies_extension_cdp_timeout_and_detach_without_false_bridge_disconnect() {
        let cdp_timeout = AutomationError::BrowserCdp(
            r#"extension bridge 'executeCdp' error: {"code":1,"data":{"browser_error":{"message":"Timed out after 10000ms waiting for CDP command Runtime.evaluate.","name":"CdpCommandTimeoutError"},"browser_failure":{"reason":"chrome_cdp_command_timeout"}}}"#.into(),
        )
        .to_structured();
        assert_eq!(cdp_timeout.error_code, "CDP_TIMEOUT");
        assert_eq!(cdp_timeout.kind, "timeout");
        assert!(cdp_timeout.retryable);
        assert_eq!(cdp_timeout.exit_code(), 5);
        assert_eq!(cdp_timeout.http_status_code(), 408);
        assert!(cdp_timeout
            .hint
            .as_deref()
            .is_some_and(|h| h.contains("10s")));

        let list_tabs_timeout = AutomationError::BrowserCdp(
            r#"extension bridge 'listTabs' error: "extension timed out handling 'listTabs'""#
                .into(),
        )
        .to_structured();
        assert_eq!(list_tabs_timeout.error_code, "CDP_TIMEOUT");

        let detached = AutomationError::BrowserCdp(
            r#"extension bridge 'executeCdp' error: {"code":1,"message":"Detached while handling command."}"#.into(),
        )
        .to_structured();
        assert_eq!(detached.error_code, "CDP_EXECUTION_ERROR");
        assert!(detached.retryable);
        assert!(detached
            .hint
            .as_deref()
            .is_some_and(|h| h.contains("browser.tabs()")));

        let real_disconnect = AutomationError::BrowserCdp(
            r#"extension bridge 'executeCdp' error: "automation config io error: Broken pipe (os error 32)""#.into(),
        )
        .to_structured();
        assert_eq!(real_disconnect.error_code, "BRIDGE_DISCONNECTED");

        let top_level_return =
            AutomationError::ComputerUse("SyntaxError: return not in a function".into())
                .to_structured();
        assert_eq!(top_level_return.error_code, "REPL_SYNTAX_ERROR");
        assert!(top_level_return
            .hint
            .as_deref()
            .is_some_and(|h| h.contains("final expression")));
    }
}
