use std::collections::HashSet;

use serde_json::{json, Value};

use crate::ax::{truncate_inline, AxElement};
use crate::computer::macos_capture::{opt_bool, opt_str, AppSummary, WindowSummary};
use crate::computer::{helper_protocol, ComputerService, Target};
use crate::config::{AutomationConfig, AutomationError, ComputerUseConfig, Result};
use crate::permissions::{PermissionState, PermissionsReport};
use crate::policy::{ApprovalDecision, AutomationScope};

pub(crate) fn compact_element_summary(el: &AxElement) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("index".to_string(), json!(el.index));
    obj.insert("role".to_string(), json!(el.role));
    if let Some(name) = el.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("name".to_string(), json!(truncate_inline(name, 60)));
    }
    Value::Object(obj)
}

pub(crate) fn compact_app_summary(app: &AppSummary) -> Value {
    json!({
        "name": app.name,
        "id": app.id,
        "pid": app.pid,
    })
}

pub(crate) fn build_compact_permissions(report: &PermissionsReport, verbose: bool) -> Value {
    if verbose {
        return serde_json::to_value(report).unwrap_or_else(|_| json!({}));
    }
    let items: Vec<Value> = report
        .items
        .iter()
        .map(|item| {
            let mut obj = serde_json::Map::new();
            obj.insert("id".to_string(), json!(item.id));
            obj.insert("state".to_string(), json!(item.state));
            if item.state != PermissionState::Granted && item.state != PermissionState::NotRequired
            {
                obj.insert("guidance".to_string(), json!(item.guidance));
                if let Some(url) = &item.settings_url {
                    obj.insert("settings_url".to_string(), json!(url));
                }
            }
            Value::Object(obj)
        })
        .collect();
    let mut carrier = serde_json::Map::new();
    carrier.insert("kind".to_string(), json!(report.carrier.kind));
    carrier.insert("name".to_string(), json!(report.carrier.display_name));
    if !report.computer_use_ready {
        if let Some(warn) = &report.carrier.warning {
            carrier.insert("warning".to_string(), json!(warn));
        }
    }
    json!({
        "platform": report.platform,
        "carrier": Value::Object(carrier),
        "computer_use_supported": report.computer_use_supported,
        "computer_use_ready": report.computer_use_ready,
        "items": items,
    })
}

impl ComputerService {
    pub(crate) fn exec_status(&self, args: &Value, cfg: &ComputerUseConfig) -> Result<Value> {
        let verbose = opt_bool(args, "verbose").unwrap_or(false);
        let helper = self
            .data_dir
            .as_deref()
            .map(helper_protocol::probe_cua_helper_status);
        let perms = crate::permissions::permissions_for_helper(
            helper.as_ref().filter(|_| cfg!(target_os = "macos")),
        );
        let abort = self.abort_status();
        let screen_locked = self.backend.is_screen_locked();
        let frontmost = helper
            .as_ref()
            .filter(|h| h.running)
            .and_then(|h| h.frontmost_app.clone())
            .or_else(|| self.backend.frontmost_app().ok().flatten());
        let (displays, displays_error) = match self.backend.list_displays() {
            Ok(d) => (d, None),
            Err(e) => (Vec::new(), Some(e.to_string())),
        };
        let approvals = self.approvals.snapshot();

        let mut report = serde_json::Map::new();
        report.insert("enabled".to_string(), json!(cfg.enabled));
        report.insert(
            "ready".to_string(),
            json!(cfg.enabled && perms.computer_use_ready && !screen_locked && !abort.aborted),
        );
        report.insert("screen_locked".to_string(), json!(screen_locked));
        if let Some(fm) = frontmost {
            report.insert("frontmost_app".to_string(), compact_app_summary(&fm));
        }
        report.insert(
            "permissions".to_string(),
            build_compact_permissions(&perms, verbose),
        );
        report.insert("displays".to_string(), json!(displays));
        if let Some(err) = displays_error {
            report.insert("displays_error".to_string(), json!(err));
        }
        if verbose || abort.aborted || abort.takeover_active || abort.escape_listener_active {
            report.insert("abort".to_string(), json!(abort));
        }
        let has_approvals = !approvals.always.is_empty()
            || !approvals.session.is_empty()
            || !approvals.denied.is_empty()
            || !approvals.pending.is_empty();
        if verbose || has_approvals {
            report.insert("approvals".to_string(), json!(approvals));
        }
        if verbose {
            report.insert(
                "approved_apps".to_string(),
                json!(self.approvals.list_approved()),
            );
            report.insert(
                "denied_apps".to_string(),
                json!(self.approvals.list_denied()),
            );
        }
        if let Some(helper) = helper {
            if verbose {
                report.insert("helper".to_string(), json!(helper));
            } else {
                report.insert(
                    "helper".to_string(),
                    json!({
                        "installed": helper.installed,
                        "running": helper.running,
                        "protocol_version": helper.protocol_version,
                        "required_protocol_version": helper.required_protocol_version,
                        "upgrade_required": helper.upgrade_required,
                        "accessibility_trusted": helper.accessibility_trusted,
                        "screen_recording_granted": helper.screen_recording_granted,
                    }),
                );
            }
        }
        Ok(Value::Object(report))
    }

    pub(crate) fn exec_approval(
        &self,
        op: &str,
        args: &Value,
        cfg: &ComputerUseConfig,
        t: Target<'_>,
    ) -> Result<Value> {
        if !cfg.enabled {
            return Err(AutomationError::PolicyDenied(
                "computer use is disabled on target device".into(),
            ));
        }
        let primary = t
            .app
            .or(t.bundle)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                AutomationError::InvalidArgument(format!("{op} requires 'app' or 'bundle_id'"))
            })?;
        let mut resp = json!({});
        match op {
            "approve_app" => {
                let mode_str = opt_str(args, "mode")
                    .unwrap_or("session")
                    .to_ascii_lowercase();
                let decision = match mode_str.as_str() {
                    "always" => ApprovalDecision::Always,
                    "session" => ApprovalDecision::Session,
                    other => {
                        return Err(AutomationError::InvalidArgument(format!(
                            "invalid approve_app mode '{other}' (expected 'always' or 'session')"
                        )))
                    }
                };
                for v in [t.app, t.bundle].into_iter().flatten() {
                    self.approvals.set_decision(v, decision);
                }
                resp["approved"] = json!(primary);
                resp["mode"] = json!(mode_str);
            }
            "deny_app" => {
                for v in [t.app, t.bundle].into_iter().flatten() {
                    self.approvals.deny(v);
                }
                resp["denied"] = json!(primary);
            }
            _ => {
                for v in [t.app, t.bundle].into_iter().flatten() {
                    self.approvals.clear(v);
                }
                resp["cleared"] = json!(primary);
            }
        }
        resp["approvals"] = json!(self.approvals.snapshot());
        Ok(resp)
    }

    pub(crate) fn exec_apps(&self, args: &Value) -> Result<Value> {
        let mut apps = self.backend.list_apps()?;
        let mut warnings = Vec::new();
        if opt_bool(args, "include_installed").unwrap_or(false) {
            let mut seen_ids: HashSet<String> = apps
                .iter()
                .map(|a| a.id.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            let mut seen_names: HashSet<String> = apps
                .iter()
                .map(|a| a.name.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            match self.backend.list_installed_apps() {
                Ok(installed_list) => {
                    for installed in installed_list {
                        let id_key = installed.id.trim().to_ascii_lowercase();
                        let name_key = installed.name.trim().to_ascii_lowercase();
                        let dup_id = !id_key.is_empty() && seen_ids.contains(&id_key);
                        let dup_name = !name_key.is_empty() && seen_names.contains(&name_key);
                        if dup_id || dup_name {
                            continue;
                        }
                        if !id_key.is_empty() {
                            seen_ids.insert(id_key);
                        }
                        if !name_key.is_empty() {
                            seen_names.insert(name_key);
                        }
                        apps.push(AppSummary {
                            id: installed.id,
                            name: installed.name,
                            pid: 0,
                            active: false,
                        });
                    }
                }
                Err(e) => warnings.push(format!("list_installed_apps failed: {e}")),
            }
        }
        let mut out = json!({ "apps": apps });
        if !warnings.is_empty() {
            out["warnings"] = json!(warnings);
        }
        Ok(out)
    }

    pub(crate) fn exec_windows(&self, app_filter: Option<&str>) -> Result<Value> {
        let windows = self.backend.list_windows()?;
        let filtered: Vec<WindowSummary> = match app_filter {
            Some(f) => {
                let n = f.to_ascii_lowercase();
                windows
                    .into_iter()
                    .filter(|w| {
                        w.app.to_ascii_lowercase().contains(&n)
                            || w.bundle_id
                                .as_deref()
                                .is_some_and(|b| b.to_ascii_lowercase().contains(&n))
                    })
                    .collect()
            }
            None => windows,
        };
        Ok(json!({ "windows": filtered }))
    }

    pub(crate) fn exec_batch(
        &self,
        args: &Value,
        scope: AutomationScope,
        config: &AutomationConfig,
    ) -> Result<Value> {
        if !config.computer_use.enabled {
            return Err(AutomationError::PolicyDenied(
                "computer use is disabled on target device".into(),
            ));
        }
        let steps = args.get("steps").and_then(Value::as_array).ok_or_else(|| {
            AutomationError::InvalidArgument("batch requires 'steps' array".into())
        })?;
        if steps.len() > 50 {
            return Err(AutomationError::InvalidArgument(
                "batch supports at most 50 steps".into(),
            ));
        }
        let mut parsed_steps: Vec<(&str, &Value)> = Vec::with_capacity(steps.len());
        for (idx, step) in steps.iter().enumerate() {
            let cmd = step
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AutomationError::InvalidArgument(format!(
                        "batch step {idx} requires non-empty 'command'"
                    ))
                })?;
            if cmd.eq_ignore_ascii_case("batch") {
                return Err(AutomationError::InvalidArgument(
                    "nested 'batch' commands are not allowed".into(),
                ));
            }
            parsed_steps.push((cmd, step));
        }

        let stop_on_error = opt_bool(args, "stop_on_error").unwrap_or(true);
        let batch_session_id = opt_str(args, "_session_id")
            .or_else(|| opt_str(args, "session_id"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let empty_args = json!({});
        let total = parsed_steps.len();
        let mut completed = 0usize;
        let mut all_ok = true;
        let mut stopped_on_error = false;
        let mut failed_index: Option<usize> = None;
        let mut had_held_state_op = false;
        let mut results = Vec::with_capacity(total);
        for (index, (cmd, step)) in parsed_steps.iter().copied().enumerate() {
            let raw_step_args = step.get("args").unwrap_or(&empty_args);
            let owned_step_args;
            let step_args = if let Some(sid) = batch_session_id {
                if opt_str(raw_step_args, "_session_id").is_none()
                    && opt_str(raw_step_args, "session_id").is_none()
                {
                    let mut cloned = raw_step_args.clone();
                    if let Some(obj) = cloned.as_object_mut() {
                        obj.insert("_session_id".to_string(), json!(sid));
                    }
                    owned_step_args = cloned;
                    &owned_step_args
                } else {
                    raw_step_args
                }
            } else {
                raw_step_args
            };
            if matches!(cmd, "key_down" | "drag_start") {
                had_held_state_op = true;
            }
            match self.execute_command(cmd, step_args, scope, config) {
                Ok(val) => {
                    completed += 1;
                    results
                        .push(json!({ "index": index, "command": cmd, "ok": true, "result": val }));
                }
                Err(err) => {
                    all_ok = false;
                    if failed_index.is_none() {
                        failed_index = Some(index);
                    }
                    let is_aborted = err.is_aborted();
                    let structured = err.to_structured();
                    let mut entry = json!({
                        "index": index,
                        "command": cmd,
                        "ok": false,
                        "error_code": structured.error_code,
                        "error": structured.message,
                    });
                    if let Some(hint) = structured.hint {
                        entry["hint"] = json!(hint);
                    }
                    results.push(entry);
                    if stop_on_error || is_aborted {
                        stopped_on_error = true;
                        break;
                    }
                }
            }
        }

        let skipped_indices: Vec<usize> = if results.len() < total {
            (results.len()..total).collect()
        } else {
            Vec::new()
        };

        let mut out = json!({
            "ok": all_ok,
            "total": total,
            "completed": completed,
            "stopped_on_error": stopped_on_error,
            "results": results,
        });
        if let Some(fi) = failed_index {
            out["failed_index"] = json!(fi);
        }
        if !skipped_indices.is_empty() {
            out["skipped_indices"] = json!(skipped_indices);
        }
        if !all_ok && had_held_state_op {
            // Keep the completed step receipts even if cleanup cannot be confirmed.
            let cleanup = self.release_inputs();
            out["cleaned_up_inputs"] = json!(cleanup.is_ok());
            if let Err(err) = cleanup {
                out["cleanup_error"] = json!(err.to_string());
            }
        }
        Ok(out)
    }

    pub(crate) fn frontmost_app_summary(&self) -> Option<Value> {
        self.backend
            .frontmost_app()
            .ok()
            .flatten()
            .map(|a| compact_app_summary(&a))
    }
}
