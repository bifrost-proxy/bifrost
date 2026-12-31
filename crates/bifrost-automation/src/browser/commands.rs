use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tracing::debug;

use crate::ax::AxSnapshot;
use crate::browser::cdp_actions::{
    dispatch_tab_command, AxCaptureOptions, DEFAULT_AX_MAX_DEPTH, DEFAULT_AX_MAX_NODES,
};
use crate::browser::cdp_content;
use crate::browser::cdp_extra::DEFAULT_HISTORY_LIMIT;
use crate::browser::cdp_observability;
use crate::browser::discovery::{discover_browser_profiles, parse_history_scope};
use crate::browser::download_state::{
    remove_persisted_tab_download_dir, save_persisted_download_dir,
};
use crate::browser::extension::{
    annotate_codex_dialog_error, BridgeProtocolMode, ExtensionBridgeClient,
};
use crate::config::{AutomationConfig, AutomationError, Result};
use crate::policy::{
    browser_action_tier, enforce_browser_operation_origin_policy, enforce_origin_capability,
    enforce_origin_policy, enforce_scope, ActionTier, AutomationScope,
};

use super::{
    apply_cached_browser_coordinate_space, apply_document_scroll_offset, extract_caller_session_id,
    is_crash_recovery_operation, normalize_browser_args, ownership_conflict_error, BrowserService,
    TabLease, TabOrigin, EXTENSION_ENDPOINT_PREFIX,
};

impl BrowserService {
    pub async fn execute_command(
        &self,
        op: &str,
        args: &Value,
        scope: AutomationScope,
        config: &AutomationConfig,
        data_dir: &Path,
        proxy_port: Option<u16>,
    ) -> Result<Value> {
        Box::pin(self.execute_command_inner(op, args, scope, config, data_dir, proxy_port)).await
    }

    async fn execute_command_inner(
        &self,
        op: &str,
        args: &Value,
        scope: AutomationScope,
        config: &AutomationConfig,
        data_dir: &Path,
        proxy_port: Option<u16>,
    ) -> Result<Value> {
        let normalized_args = normalize_browser_args(op, args);
        let args = &normalized_args;
        let tier = browser_action_tier(op);
        enforce_scope(scope, tier, "browser_use", op)?;

        if op == "status" {
            self.invalidate_endpoint_cache();
            self.invalidate_tab_targets_cache(None);
            let override_ep = args.get("endpoint").and_then(Value::as_str);
            let verbose = args
                .get("verbose")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let report = self
                .status_for_endpoint(config, data_dir, override_ep)
                .await;
            let mut claimed: Vec<String> = self.claims_for(&report.endpoint).into_iter().collect();
            claimed.sort();
            return cdp_observability::build_compact_browser_status(
                &report,
                &claimed,
                config.browser_use.headless,
                verbose,
            );
        }

        if !config.browser_use.enabled {
            return Err(AutomationError::PolicyDenied(
                "browser use is disabled on target device".to_string(),
            ));
        }

        #[cfg(any(target_os = "macos", test))]
        crate::computer::ComputerService::check_browser_abort(&self.abort_switch, data_dir).await?;
        #[cfg(not(any(target_os = "macos", test)))]
        self.abort_switch.check()?;

        if tier == ActionTier::Control && op != "batch" {
            self.rate_limiter.check_and_record_for(
                "browser_use",
                config.browser_use.max_actions_per_minute,
                Some(data_dir),
            )?;
        }
        let caller_sid = extract_caller_session_id(args).to_string();

        match op {
            "profiles" => return Ok(json!({ "profiles": discover_browser_profiles() })),
            "history" if parse_history_scope(args)? == "browser" => {
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize)
                    .filter(|&v| v > 0)
                    .unwrap_or(DEFAULT_HISTORY_LIMIT);
                let query = args.get("query").and_then(Value::as_str);
                let (entries, warnings) =
                    crate::browser::discovery::query_browser_history_with_warnings(query, limit);
                let mut out = json!({
                    "scope": "browser",
                    "browser_history": entries,
                });
                if !warnings.is_empty() {
                    out["warnings"] = json!(warnings);
                }
                return Ok(out);
            }
            "release_tab" => {
                let tab_id = args
                    .get("tab_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AutomationError::InvalidArgument(
                            "release_tab requires non-empty 'tab_id'".to_string(),
                        )
                    })?;
                // A CLI client may release a tab by ID without repeating the
                // endpoint used to claim it. Never guess between two browsers.
                let (was_claimed, released_ep) = {
                    let mut claims = self.claimed_tabs.write();
                    let endpoint = args["endpoint"]
                        .as_str()
                        .map(|s| s.trim().trim_end_matches('/'))
                        .filter(|s| !s.is_empty());
                    let mut matching = claims
                        .keys()
                        .filter(|(ep, id)| id == tab_id && endpoint.is_none_or(|e| e == ep));
                    let key = matching.next().cloned();
                    if matching.next().is_some() {
                        return Err(AutomationError::InvalidArgument(
                            "tab claimed in multiple browsers; specify endpoint".into(),
                        ));
                    }
                    if let Some(ref k) = key {
                        if let Some(lease) = claims.get(k) {
                            if lease.session_id != caller_sid {
                                return Err(ownership_conflict_error(
                                    tab_id,
                                    &lease.session_id,
                                    &caller_sid,
                                ));
                            }
                        }
                    }
                    let ep_owned = key.as_ref().map(|(ep, _)| ep.clone());
                    let removed = key.is_some_and(|k| claims.remove(&k).is_some());
                    (removed, ep_owned)
                };
                if released_ep
                    .as_deref()
                    .is_some_and(|ep| ep.starts_with(EXTENSION_ENDPOINT_PREFIX))
                    || args["endpoint"]
                        .as_str()
                        .is_some_and(|ep| ep.starts_with(EXTENSION_ENDPOINT_PREFIX))
                {
                    if let (Some(client), Ok(numeric_id)) = (
                        ExtensionBridgeClient::load_from(data_dir),
                        tab_id.parse::<i64>(),
                    ) {
                        if let Err(err) = client
                            .call(
                                "releaseTab",
                                json!({ "tabId": numeric_id, "callerSessionId": caller_sid }),
                            )
                            .await
                        {
                            let lower = err.to_string().to_ascii_lowercase();
                            if lower.contains("ownership_conflict")
                                || lower.contains("ownership conflict")
                            {
                                return Err(err);
                            }
                        }
                    }
                }
                return Ok(json!({
                    "tab_id": tab_id,
                    "claimed": false,
                    "was_claimed": was_claimed,
                }));
            }
            "launch" => {
                self.invalidate_endpoint_cache();
                self.invalidate_tab_targets_cache(None);
                let options = crate::browser::proxy_trust::parse_launch_options(args, proxy_port)?;
                return Box::pin(self.launch_browser(config, data_dir, options)).await;
            }
            "batch" => {
                return Box::pin(self.exec_batch(args, scope, config, data_dir, proxy_port)).await;
            }
            "claim_tab" | "tabs" | "open_tab" | "close_tab" | "finalize_tabs" | "state"
            | "navigate" | "back" | "forward" | "reload" | "activate_tab" | "screenshot"
            | "extract_content" | "click" | "hover" | "drag" | "type_text" | "select_text"
            | "set_value" | "select_option" | "upload_file" | "press_key" | "scroll"
            | "handle_dialog" | "wait_for" | "wait_for_response" | "console" | "downloads"
            | "cookies" | "storage" | "set_viewport" | "print_pdf" | "history" | "eval" | "cdp"
            | "network" | "network_detail" | "inspect_style" | "diagnose" | "perf" | "emulate" => {}
            other => {
                return Err(AutomationError::InvalidArgument(format!(
                    "unknown browser_use command '{other}'"
                )));
            }
        }

        let endpoint = Box::pin(self.resolve_endpoint(args, config, data_dir)).await?;
        debug!(op = %op, endpoint = %endpoint, "executing browser use operation");

        match op {
            "claim_tab" => {
                let tab_id = args
                    .get("tab_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        AutomationError::InvalidArgument(
                            "claim_tab requires non-empty 'tab_id'".to_string(),
                        )
                    })?;
                let tabs = self.list_tabs_any(&endpoint, data_dir).await?;
                let matched_tab = tabs.into_iter().find(|t| t.id == tab_id).ok_or_else(|| {
                    AutomationError::NotFound(format!("tab '{tab_id}' not found"))
                })?;
                if let Some(existing) = self
                    .claimed_tabs
                    .read()
                    .get(&(endpoint.clone(), tab_id.into()))
                {
                    if existing.session_id != caller_sid {
                        return Err(ownership_conflict_error(
                            tab_id,
                            &existing.session_id,
                            &caller_sid,
                        ));
                    }
                }
                if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
                    if let Some(client) = ExtensionBridgeClient::load_from(data_dir) {
                        if client.ping().await {
                            let numeric_id_opt = match (client.mode, tab_id.parse::<i64>()) {
                                (_, Ok(n)) => Some(n),
                                (BridgeProtocolMode::CodexCompat, Err(_)) => {
                                    return Err(AutomationError::InvalidArgument(format!(
                                        "invalid extension tab_id '{tab_id}'"
                                    )));
                                }
                                (BridgeProtocolMode::Bifrost, Err(_)) => None,
                            };
                            if let Some(numeric_id) = numeric_id_opt {
                                let host_op = if client.mode == BridgeProtocolMode::CodexCompat {
                                    "claimUserTab"
                                } else {
                                    "claimTab"
                                };
                                if let Err(err) = client
                                    .call(
                                        host_op,
                                        json!({ "tabId": numeric_id, "callerSessionId": caller_sid }),
                                    )
                                    .await
                                {
                                    let lower = err.to_string().to_ascii_lowercase();
                                    let legacy_unknown = client.mode != BridgeProtocolMode::CodexCompat
                                        && (lower.contains("unknown")
                                            || lower.contains("unsupported")
                                            || lower.contains("not implemented"));
                                    if !legacy_unknown {
                                        return Err(err);
                                    }
                                }
                            }
                        }
                    }
                }
                self.claimed_tabs
                    .write()
                    .entry((endpoint, tab_id.into()))
                    .or_insert_with(|| TabLease {
                        origin: TabOrigin::User,
                        session_id: caller_sid.clone(),
                    });
                Ok(json!({
                    "tab_id": tab_id,
                    "url": matched_tab.url,
                    "title": matched_tab.title,
                    "claimed": true,
                }))
            }
            "tabs" => {
                let claimed_only = args
                    .get("claimed_only")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let tabs = self.list_tabs_any(&endpoint, data_dir).await?;
                let claimed_set = self.claims_for(&endpoint);
                let annotated: Vec<Value> = tabs
                    .into_iter()
                    .filter(|t| !claimed_only || claimed_set.contains(&t.id))
                    .map(|t| {
                        let is_claimed = claimed_set.contains(&t.id);
                        let mut val = serde_json::to_value(&t).unwrap_or_else(|_| json!({}));
                        if let Some(obj) = val.as_object_mut() {
                            obj.insert("tab_id".to_string(), json!(t.id));
                            obj.insert("claimed".to_string(), json!(is_claimed));
                        }
                        val
                    })
                    .collect();
                Ok(json!({ "endpoint": endpoint, "tabs": annotated }))
            }
            "open_tab" => {
                let url = args
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("about:blank");
                let claim = args.get("claim").and_then(Value::as_bool).unwrap_or(true);
                let active = args.get("active").and_then(Value::as_bool);
                enforce_origin_policy(&config.browser_use, url)?;
                let tab = self
                    .open_tab_any_with_active(
                        &endpoint,
                        data_dir,
                        url,
                        active,
                        Some(&caller_sid),
                        claim,
                    )
                    .await?;
                self.invalidate_tab_targets_cache(Some(&endpoint));
                if claim && !tab.id.is_empty() {
                    self.claimed_tabs.write().insert(
                        (endpoint, tab.id.clone()),
                        TabLease {
                            origin: TabOrigin::Temporary,
                            session_id: caller_sid.clone(),
                        },
                    );
                }
                let tab_id = tab.id.clone();
                let mut val = serde_json::to_value(tab)?;
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("tab_id".to_string(), json!(tab_id));
                    obj.insert("claimed".to_string(), json!(claim));
                }
                Ok(val)
            }
            "close_tab" => {
                let tab_id = args.get("tab_id").and_then(Value::as_str).ok_or_else(|| {
                    AutomationError::InvalidArgument("close_tab requires 'tab_id'".to_string())
                })?;
                let closed = self.close_tab_any(&endpoint, data_dir, tab_id).await?;
                self.invalidate_tab_targets_cache(Some(&endpoint));
                self.claimed_tabs
                    .write()
                    .remove(&(endpoint.clone(), tab_id.into()));
                self.tab_snapshots.write().remove(tab_id);
                self.tab_snapshot_ids.write().remove(tab_id);
                self.tab_screenshots.write().remove(tab_id);
                remove_persisted_tab_download_dir(data_dir, tab_id);
                self.remove_tab_sessions(&endpoint, tab_id).await;
                Ok(closed)
            }
            "finalize_tabs" => {
                self.invalidate_tab_targets_cache(Some(&endpoint));
                Box::pin(self.exec_finalize_tabs(&endpoint, data_dir, &caller_sid)).await
            }
            "state" => Box::pin(self.exec_state(&endpoint, data_dir, args, config)).await,
            "navigate" | "back" | "forward" | "reload" | "activate_tab" | "screenshot"
            | "extract_content" | "click" | "hover" | "drag" | "type_text" | "select_text"
            | "set_value" | "select_option" | "upload_file" | "press_key" | "scroll"
            | "handle_dialog" | "wait_for" | "wait_for_response" | "console" | "downloads"
            | "cookies" | "storage" | "set_viewport" | "print_pdf" | "history" | "eval" | "cdp"
            | "network" | "network_detail" | "inspect_style" | "diagnose" | "perf" | "emulate" => {
                if op == "navigate" {
                    let url = args.get("url").and_then(Value::as_str).ok_or_else(|| {
                        AutomationError::InvalidArgument("navigate requires 'url'".to_string())
                    })?;
                    enforce_origin_policy(&config.browser_use, url)?;
                    enforce_origin_capability(&config.browser_use, url, op)?;
                }
                let has_origin_restrictions = !config.browser_use.allowed_origins.is_empty()
                    || !config.browser_use.origin_policies.is_empty();
                let target = self
                    .select_tab_with_cache(&endpoint, data_dir, args, !has_origin_restrictions)
                    .await?;
                if op != "navigate" {
                    enforce_browser_operation_origin_policy(
                        &config.browser_use,
                        &target.url,
                        op,
                        args,
                    )?;
                }
                if op == "wait_for_response" {
                    return Box::pin(
                        self.exec_wait_for_response(&endpoint, &target, data_dir, args),
                    )
                    .await;
                }
                let indices = self.resolve_tab_indices(&target.id, args)?;
                let op_owned = op.to_string();
                let tab_id = target.id.clone();
                let mut args_owned = args.clone();
                let cached_tab_shots = self
                    .tab_screenshots
                    .read()
                    .get(&tab_id)
                    .cloned()
                    .unwrap_or_default();
                let needs_live_doc_scroll = apply_cached_browser_coordinate_space(
                    &op_owned,
                    &mut args_owned,
                    &cached_tab_shots,
                )?;
                let mut replay_download_dir: Option<String> = None;
                if op == "downloads" {
                    let explicit_dir = args_owned
                        .get("download_dir")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(cdp_content::normalize_download_dir_path);
                    if let Some(dir_str) = explicit_dir {
                        self.configured_download_dirs
                            .write()
                            .insert(tab_id.clone(), dir_str.clone());
                        save_persisted_download_dir(data_dir, &tab_id, &dir_str);
                        if let Some(obj) = args_owned.as_object_mut() {
                            obj.insert("download_dir".to_string(), json!(dir_str));
                        }
                    } else {
                        let cached = self
                            .resolve_persisted_download_dir(data_dir, &tab_id)
                            .or_else(|| {
                                config
                                    .browser_use
                                    .download_dir
                                    .as_deref()
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(cdp_content::normalize_download_dir_path)
                            });
                        if let Some(fallback_dir) = cached {
                            if let Some(obj) = args_owned.as_object_mut() {
                                obj.insert(
                                    "_fallback_download_dir".to_string(),
                                    json!(fallback_dir),
                                );
                            }
                        }
                    }
                } else {
                    replay_download_dir = self.resolve_persisted_download_dir(data_dir, &tab_id);
                }
                // For `handle_dialog` in CodexCompat mode, dispatch directly without redundant
                // `attach`/`claimUserTab` probes that trigger `executeScript` cleanup deadlocks.
                let skip_codex_attach = op == "handle_dialog";
                let allow_crashed_recovery = is_crash_recovery_operation(&op_owned, &args_owned);
                let op_timeout = cdp_observability::tab_op_timeout_for(&op_owned, &args_owned);
                let res = Box::pin(self.with_tab_session_recovery_opts(
                    &endpoint,
                    &target,
                    data_dir,
                    skip_codex_attach,
                    allow_crashed_recovery,
                    op_timeout,
                    |session| {
                        let op_s = op_owned.clone();
                        let tid = tab_id.clone();
                        let a = args_owned.clone();
                        let idx = indices.clone();
                        let replay_dir = replay_download_dir.clone();
                        Box::pin(async move {
                            if session.pending_dialog().is_some() && !matches!(
                                op_s.as_str(),
                                "handle_dialog" | "cdp" | "console" | "network" | "network_detail" | "diagnose" | "activate_tab" | "downloads" | "wait_for_response"
                            ) {
                                // The user may have dismissed it from the browser UI.
                                session.drain_events(Duration::from_millis(10)).await?;
                                if session.pending_dialog().is_some() {
                                    return Err(AutomationError::BrowserCdp(
                                        "JavaScript dialog pending; use handle_dialog first".into(),
                                    ));
                                }
                            }
                            if !allow_crashed_recovery {
                                if let Some(ref dir_str) = replay_dir {
                                    if session.configured_download_dir.as_deref()
                                        != Some(dir_str.as_str())
                                    {
                                        if let Err(err) =
                                            session.apply_download_behavior(dir_str).await
                                        {
                                            if session.is_broken() {
                                                return Err(err);
                                            }
                                            tracing::warn!(
                                                download_dir = %dir_str,
                                                error = %err,
                                                "failed to replay persisted browser download_dir before command"
                                            );
                                        }
                                    }
                                }
                            }
                            let mut dispatch_args = a;
                            if needs_live_doc_scroll {
                                let viewport = session.read_viewport_metrics_full().await;
                                let (sx, sy) = viewport
                                    .map(|v| (v.scroll_x, v.scroll_y))
                                    .unwrap_or((0.0, 0.0));
                                apply_document_scroll_offset(&op_s, &mut dispatch_args, sx, sy);
                            }
                            let cmd_res =
                                dispatch_tab_command(session, &op_s, &tid, &dispatch_args, &idx).await?;
                            if allow_crashed_recovery {
                                if let Some(ref dir_str) = replay_dir {
                                    if !session.is_broken()
                                        && session.configured_download_dir.as_deref()
                                            != Some(dir_str.as_str())
                                    {
                                        let _ = session.apply_download_behavior(dir_str).await;
                                    }
                                }
                            }
                            Ok(cmd_res)
                        })
                    },
                ))
                .await;
                let mut res = res;
                if res.is_err() {
                    self.invalidate_endpoint_cache();
                    self.invalidate_tab_targets_cache(Some(&endpoint));
                } else if matches!(op, "navigate" | "back" | "forward" | "reload") {
                    self.invalidate_tab_targets_cache(Some(&endpoint));
                }
                if op == "screenshot" {
                    if let Ok(ref mut val) = res {
                        self.record_tab_screenshot(&target.id, val);
                    }
                }
                if op == "navigate" {
                    if let Ok(ref val) = res {
                        if let Some(final_url) = val.get("url").and_then(Value::as_str) {
                            let requested_url =
                                args.get("url").and_then(Value::as_str).unwrap_or("");
                            if enforce_origin_policy(&config.browser_use, final_url).is_err() {
                                let msg = if final_url != requested_url {
                                    "navigation redirected to a disallowed origin not permitted by browser_use.allowed_origins".to_string()
                                } else {
                                    "navigation target origin is not permitted by browser_use.allowed_origins".to_string()
                                };
                                return Err(AutomationError::PolicyDenied(msg));
                            }
                            enforce_origin_capability(&config.browser_use, final_url, op)?;
                        }
                    }
                }
                if op == "handle_dialog" {
                    res.map_err(|err| annotate_codex_dialog_error("handle_dialog", err))
                } else {
                    res
                }
            }
            other => {
                unreachable!("unknown browser_use command '{other}' should be rejected earlier")
            }
        }
    }

    async fn exec_state(
        &self,
        endpoint: &str,
        data_dir: &Path,
        args: &Value,
        config: &AutomationConfig,
    ) -> Result<Value> {
        let has_origin_restrictions = !config.browser_use.allowed_origins.is_empty()
            || !config.browser_use.origin_policies.is_empty();
        let target = self
            .select_tab_with_cache(endpoint, data_dir, args, !has_origin_restrictions)
            .await?;
        enforce_origin_policy(&config.browser_use, &target.url)?;
        enforce_origin_capability(&config.browser_use, &target.url, "state")?;
        let disable_diff = args
            .get("disable_diff")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let include_screenshot = args
            .get("include_screenshot")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let interactive_only = args
            .get("interactive_only")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let opts = AxCaptureOptions {
            max_depth: args
                .get("max_depth")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(DEFAULT_AX_MAX_DEPTH),
            max_nodes: args
                .get("max_nodes")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or(DEFAULT_AX_MAX_NODES),
            include_bounds: args
                .get("include_bounds")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            interactive_only,
        };
        let title = target.title.clone();
        let url = target.url.clone();

        let state_timeout = cdp_observability::tab_op_timeout_for("state", args);
        let (snapshot, screenshot, pending_dialog, console_error_count) = self
            .with_tab_session_opts(
                endpoint,
                &target,
                data_dir,
                false,
                state_timeout,
                |session| {
                    let t = title.clone();
                    let u = url.clone();
                    let o = opts.clone();
                    Box::pin(async move {
                        let _ = session.drain_events(Duration::from_millis(15)).await;
                        // A modal blocks the renderer, including AX and screenshots.
                        if let Some(dialog) = session.pending_dialog().cloned() {
                            return Ok((
                                AxSnapshot::default(),
                                None,
                                Some(dialog),
                                session.console_error_count(),
                            ));
                        }
                        let snap = session
                            .capture_ax_snapshot_with_options(Some(t), Some(u), &o)
                            .await?;
                        let shot = if include_screenshot {
                            Some(session.capture_screenshot(false).await?)
                        } else {
                            None
                        };
                        let dlg = session.pending_dialog().cloned();
                        let err_cnt = session.console_error_count();
                        Ok((snap, shot, dlg, err_cnt))
                    })
                },
            )
            .await?;

        let (view_snapshot, total_element_count, snapshot_id, ax_text, is_diff) = {
            let mut cache = self.tab_snapshots.write();
            let mut id_cache = self.tab_snapshot_ids.write();
            let prev = cache.get(&target.id).cloned();
            // A modal prevents fresh AX capture. Keep the same page's tree
            // visible so incremental clients retain the correct diff baseline.
            let (snapshot, sid) = if pending_dialog.is_some() {
                let existing = prev
                    .as_ref()
                    .filter(|s| s.url.as_deref() == Some(&target.url))
                    .cloned()
                    .unwrap_or(snapshot);
                let existing_id = id_cache
                    .get(&target.id)
                    .cloned()
                    .unwrap_or_else(|| self.next_snapshot_id());
                (existing, existing_id)
            } else {
                let next_id = self.next_snapshot_id();
                cache.insert(target.id.clone(), snapshot.clone());
                id_cache.insert(target.id.clone(), next_id.clone());
                (snapshot, next_id)
            };
            let total_count = snapshot.elements.len();
            let base_view = if interactive_only {
                snapshot.filter_interactive()
            } else {
                snapshot.clone()
            };
            if let Some(q) = query.as_deref() {
                let filtered = base_view.filter_query(q);
                let text = filtered.render_full();
                (filtered, total_count, sid, text, false)
            } else if interactive_only {
                let text = base_view.render_full();
                (base_view, total_count, sid, text, false)
            } else {
                let (text, diffed) = if disable_diff || pending_dialog.is_some() {
                    (snapshot.render_full(), false)
                } else {
                    snapshot.render_diff(prev.as_ref())
                };
                (snapshot, total_count, sid, text, diffed)
            }
        };

        let include_snapshot = args.get("include_snapshot").and_then(Value::as_bool);
        let emit_snapshot = include_snapshot.unwrap_or(false);
        let mut payload = json!({
            "tab_id": target.id,
            "snapshot_id": snapshot_id,
            "title": target.title,
            "url": target.url,
            "ax_text": ax_text,
            "is_diff": is_diff,
            "interactive_only": interactive_only,
            "element_count": view_snapshot.elements.len(),
            "total_element_count": total_element_count,
            "focused_element": view_snapshot.focused_element,
            "pending_dialog": pending_dialog,
            "console_error_count": console_error_count,
        });
        if let Some(shot) = screenshot {
            let mut shot_val = serde_json::to_value(shot)?;
            self.record_tab_screenshot(&target.id, &mut shot_val);
            payload["screenshot"] = shot_val;
        }
        if view_snapshot.truncated {
            payload["truncated"] = json!(true);
            if let Some(ref reason) = view_snapshot.truncated_reason {
                payload["truncated_reason"] = json!(reason);
            }
            if let Some(omitted) = view_snapshot.omitted_nodes {
                payload["omitted_nodes"] = json!(omitted);
            }
            payload["hint"] = json!(
                "AX tree was truncated; pass --query, --max-depth, or --max-nodes to narrow scope."
            );
        }
        if let Some(bo) = view_snapshot.bounds_omitted {
            payload["bounds_omitted"] = json!(bo);
        }
        if !view_snapshot.skipped_frames.is_empty() {
            payload["skipped_frames"] = json!(view_snapshot.skipped_frames);
        }
        if emit_snapshot {
            payload["snapshot"] = serde_json::to_value(view_snapshot)?;
        }
        Ok(payload)
    }
}
