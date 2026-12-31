use std::path::Path;
use std::time::Instant;

use serde_json::{json, Value};

use crate::browser::cdp::{is_extension_session_broken_error, CdpSession};
use crate::browser::cdp_actions::ResolvedTabIndices;
use crate::browser::cdp_extra::ResolvedElementRef;
use crate::browser::discovery::CdpTargetInfo;
use crate::browser::extension::{
    annotate_codex_dialog_error, is_codex_close_race_error, is_codex_dialog_cleanup_error,
    is_codex_not_attached_error, normalize_extension_tabs, BridgeProtocolMode,
    ExtensionBridgeClient,
};
use crate::config::{AutomationError, Result};

use super::{
    BrowserService, CachedBrowserScreenshot, PooledSession, EXTENSION_ENDPOINT_PREFIX,
    MAX_CACHED_SCREENSHOTS_PER_TAB,
};

impl BrowserService {
    pub(super) async fn list_tabs_any(
        &self,
        endpoint: &str,
        data_dir: &Path,
    ) -> Result<Vec<CdpTargetInfo>> {
        if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
                AutomationError::BrowserCdp(
                    "extension bridge is not running. Run `bifrost browser status` to inspect connectivity, `bifrost remote setup --install-extension` to set up the extension bridge, or `bifrost browser launch --isolated-profile` to start an isolated browser."
                        .to_string(),
                )
            })?;
            let val = client.call("listTabs", json!({})).await?;
            let mut tabs = normalize_extension_tabs(&val);
            for t in &mut tabs {
                t.ws_debugger_url = Some(endpoint.to_string());
            }
            self.tab_targets_cache.write().insert(
                endpoint.to_string(),
                (tabs.clone(), std::time::Instant::now()),
            );
            Ok(tabs)
        } else if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
            let mut session = CdpSession::connect(endpoint).await?;
            let tabs = session.list_page_targets(endpoint).await?;
            self.tab_targets_cache.write().insert(
                endpoint.to_string(),
                (tabs.clone(), std::time::Instant::now()),
            );
            Ok(tabs)
        } else {
            let tabs = self.http.list_tabs(endpoint).await?;
            self.tab_targets_cache.write().insert(
                endpoint.to_string(),
                (tabs.clone(), std::time::Instant::now()),
            );
            Ok(tabs)
        }
    }

    pub(crate) async fn open_tab_any_with_active(
        &self,
        endpoint: &str,
        data_dir: &Path,
        url: &str,
        active: Option<bool>,
        caller_session_id: Option<&str>,
        claim: bool,
    ) -> Result<CdpTargetInfo> {
        if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
                AutomationError::BrowserCdp(
                    "extension bridge is not running. Run `bifrost browser status` to inspect connectivity, `bifrost remote setup --install-extension` to set up the extension bridge, or `bifrost browser launch --isolated-profile` to start an isolated browser."
                        .to_string(),
                )
            })?;
            let mut create_params = json!({ "url": url, "claim": claim });
            if let Some(csid) = caller_session_id {
                create_params["callerSessionId"] = json!(csid);
            }
            if let Some(flag) = active {
                create_params["active"] = json!(flag);
            }
            let val = client.call("createTab", create_params).await?;
            let id = val
                .get("id")
                .or_else(|| val.get("tabId"))
                .and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| v.as_i64().map(|n| n.to_string()))
                })
                .unwrap_or_default();
            let mut resolved_url = val
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or(url)
                .to_string();
            // OpenAI Codex extension's `createTab` always creates `about:blank` and ignores `url`.
            // Attach and navigate the new tab via CDP when a concrete non-blank URL was requested,
            // and cache the attached session so subsequent commands avoid redundant `attach` calls.
            if client.mode == BridgeProtocolMode::CodexCompat && !id.is_empty() {
                if let Ok(numeric_id) = id.parse::<i64>() {
                    if !url.is_empty() && url != "about:blank" {
                        client.ensure_codex_attached(numeric_id).await?;
                        let nav_params = json!({
                            "tabId": numeric_id,
                            "method": "Page.navigate",
                            "params": { "url": url },
                        });
                        let nav = match client.call("executeCdp", nav_params.clone()).await {
                            Ok(v) => v,
                            Err(err) if is_extension_session_broken_error(&err) => {
                                client.ensure_codex_attached(numeric_id).await?;
                                client.call("executeCdp", nav_params).await?
                            }
                            Err(err) => return Err(err),
                        };
                        if let Some(err_text) = nav
                            .get("errorText")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                        {
                            return Err(AutomationError::BrowserCdp(format!(
                                "Page.navigate failed for '{url}': {err_text}"
                            )));
                        }
                        resolved_url = url.to_string();
                        let key = Self::session_pool_key(endpoint, &id);
                        self.sessions.lock().await.insert(
                            key,
                            PooledSession {
                                session: CdpSession::from_extension_bridge(client, numeric_id),
                                last_used: Instant::now(),
                            },
                        );
                    }
                } else if !url.is_empty() && url != "about:blank" {
                    return Err(AutomationError::InvalidArgument(format!(
                        "invalid extension tab_id '{id}'"
                    )));
                }
            }
            Ok(CdpTargetInfo {
                id,
                target_type: "page".to_string(),
                title: val
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                url: resolved_url,
                ws_debugger_url: Some(endpoint.to_string()),
            })
        } else if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
            let mut session = CdpSession::connect(endpoint).await?;
            let target_id = session.create_page_target(url).await?;
            Ok(CdpTargetInfo {
                id: target_id,
                target_type: "page".to_string(),
                title: String::new(),
                url: url.to_string(),
                ws_debugger_url: Some(endpoint.to_string()),
            })
        } else {
            self.http.open_tab(endpoint, url).await
        }
    }

    pub(crate) async fn close_tab_any(
        &self,
        endpoint: &str,
        data_dir: &Path,
        tab_id: &str,
    ) -> Result<Value> {
        if endpoint.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
                AutomationError::BrowserCdp(
                    "extension bridge is not running. Run `bifrost browser status` to inspect connectivity, `bifrost remote setup --install-extension` to set up the extension bridge, or `bifrost browser launch --isolated-profile` to start an isolated browser."
                        .to_string(),
                )
            })?;
            let numeric_id: i64 = tab_id.parse().map_err(|_| {
                AutomationError::InvalidArgument(format!("invalid extension tab_id '{tab_id}'"))
            })?;
            if client.mode == BridgeProtocolMode::CodexCompat {
                return Self::close_codex_tab(&client, tab_id, numeric_id).await;
            }
            client
                .call("closeTab", json!({ "tabId": numeric_id }))
                .await
        } else if endpoint.starts_with("ws://") || endpoint.starts_with("wss://") {
            let mut session = CdpSession::connect(endpoint).await?;
            session.close_page_target(tab_id).await?;
            Ok(json!({ "closed": tab_id }))
        } else {
            self.http.close_tab(endpoint, tab_id).await
        }
    }

    async fn is_codex_tab_absent(client: &ExtensionBridgeClient, tab_id: &str) -> bool {
        if let Ok(tabs_val) = client.call("listTabs", json!({})).await {
            return !normalize_extension_tabs(&tabs_val)
                .iter()
                .any(|t| t.id == tab_id);
        }
        false
    }

    async fn close_codex_tab(
        client: &ExtensionBridgeClient,
        tab_id: &str,
        numeric_id: i64,
    ) -> Result<Value> {
        let normalize_ok = |val: Value| -> Value {
            if val.is_null() || val == json!({}) {
                json!({ "closed": tab_id })
            } else {
                val
            }
        };

        // 1. Try direct `Page.close` first without calling `attach` (avoids re-entering
        //    Codex extension `executeScript` cleanup on already-attached or dialog-blocked tabs).
        let first_err = match client
            .call("closeTab", json!({ "tabId": numeric_id }))
            .await
        {
            Ok(val) => return Ok(normalize_ok(val)),
            Err(err) => err,
        };

        if is_codex_close_race_error(&first_err) && Self::is_codex_tab_absent(client, tab_id).await
        {
            return Ok(json!({ "closed": tab_id }));
        }

        // 2. If the tab simply wasn't attached/owned yet, attach once and retry `closeTab`.
        let second_err = if is_codex_not_attached_error(&first_err) {
            client
                .ensure_codex_attached(numeric_id)
                .await
                .map_err(|e| annotate_codex_dialog_error("close_tab", e))?;
            match client
                .call("closeTab", json!({ "tabId": numeric_id }))
                .await
            {
                Ok(val) => return Ok(normalize_ok(val)),
                Err(err) => {
                    if is_codex_close_race_error(&err)
                        && Self::is_codex_tab_absent(client, tab_id).await
                    {
                        return Ok(json!({ "closed": tab_id }));
                    }
                    err
                }
            }
        } else {
            first_err
        };

        // 3. If `Page.close` failed because a modal JS dialog / beforeunload blocked the page,
        //    attempt a direct `Page.handleJavaScriptDialog(accept: false)` (without `attach`) and
        //    retry `Page.close` once.
        let lower = second_err.to_string().to_ascii_lowercase();
        let may_be_dialog_blocked = !lower.contains("permission denied")
            && !is_codex_dialog_cleanup_error(&second_err)
            && (lower.contains("dialog")
                || lower.contains("beforeunload")
                || lower.contains("timed out")
                || lower.contains("prompt"));
        if may_be_dialog_blocked {
            let dismiss_res = client
                .call(
                    "executeCdp",
                    json!({
                        "tabId": numeric_id,
                        "method": "Page.handleJavaScriptDialog",
                        "params": { "accept": false },
                    }),
                )
                .await;
            if dismiss_res.is_ok() {
                match client
                    .call("closeTab", json!({ "tabId": numeric_id }))
                    .await
                {
                    Ok(val) => return Ok(normalize_ok(val)),
                    Err(err)
                        if is_codex_close_race_error(&err)
                            && Self::is_codex_tab_absent(client, tab_id).await =>
                    {
                        return Ok(json!({ "closed": tab_id }));
                    }
                    Err(err) => return Err(annotate_codex_dialog_error("close_tab", err)),
                }
            }
        }

        Err(annotate_codex_dialog_error("close_tab", second_err))
    }

    pub(super) async fn select_tab_with_cache(
        &self,
        endpoint: &str,
        data_dir: &Path,
        args: &Value,
        allow_cache: bool,
    ) -> Result<CdpTargetInfo> {
        const TAB_TARGETS_CACHE_TTL: std::time::Duration = std::time::Duration::from_millis(500);
        if allow_cache {
            if let Some(tab_id) = args.get("tab_id").and_then(Value::as_str) {
                if let Some((cached_tabs, at)) =
                    self.tab_targets_cache.read().get(endpoint).cloned()
                {
                    if at.elapsed() < TAB_TARGETS_CACHE_TTL {
                        if let Some(found) = cached_tabs.into_iter().find(|t| t.id == tab_id) {
                            return Ok(found);
                        }
                    }
                }
            }
        }
        let tabs = self.list_tabs_any(endpoint, data_dir).await?;
        if tabs.is_empty() {
            return Err(AutomationError::NotFound(format!(
                "no open page tabs found at CDP endpoint {endpoint}"
            )));
        }
        if let Some(tab_id) = args.get("tab_id").and_then(Value::as_str) {
            return tabs
                .into_iter()
                .find(|t| t.id == tab_id)
                .ok_or_else(|| AutomationError::NotFound(format!("tab '{tab_id}' not found")));
        }
        if let Some(url_match) = args.get("tab_url").and_then(Value::as_str) {
            return tabs
                .into_iter()
                .find(|t| t.url == url_match || t.url.contains(url_match))
                .ok_or_else(|| {
                    AutomationError::NotFound(format!("no tab matching url '{url_match}'"))
                });
        }
        Ok(tabs.into_iter().next().unwrap())
    }

    #[cfg(test)]
    pub(super) async fn connect_tab(
        &self,
        target: &CdpTargetInfo,
        data_dir: &Path,
    ) -> Result<CdpSession> {
        Ok(self
            .connect_tab_with_options(target, data_dir, false, false, false)
            .await?
            .0)
    }

    pub(super) async fn connect_tab_with_options(
        &self,
        target: &CdpTargetInfo,
        data_dir: &Path,
        skip_codex_attach: bool,
        force_attach: bool,
        allow_crashed_recovery: bool,
    ) -> Result<(CdpSession, bool)> {
        let ws_url = target.ws_debugger_url.as_deref().ok_or_else(|| {
            AutomationError::BrowserCdp(format!("tab '{}' has no webSocketDebuggerUrl", target.id))
        })?;
        if ws_url.starts_with(EXTENSION_ENDPOINT_PREFIX) {
            let client = ExtensionBridgeClient::load_from(data_dir).ok_or_else(|| {
                AutomationError::BrowserCdp("extension bridge is not running".to_string())
            })?;
            let numeric_id: i64 = target.id.parse().map_err(|_| {
                AutomationError::InvalidArgument(format!(
                    "invalid extension tab_id '{}'",
                    target.id
                ))
            })?;
            let mut did_attach = false;
            if client.mode == BridgeProtocolMode::CodexCompat {
                let need_attach = if force_attach {
                    true
                } else if skip_codex_attach {
                    false
                } else {
                    !client.is_tab_attached(numeric_id).await
                };
                if need_attach {
                    client.ensure_codex_attached(numeric_id).await?;
                    did_attach = true;
                }
            }
            return Ok((
                CdpSession::from_extension_bridge(client, numeric_id),
                did_attach,
            ));
        }
        let mut session = CdpSession::connect(ws_url).await?;
        if ws_url.contains("/devtools/browser/") {
            session.attach_to_target(&target.id).await?;
        }
        if !allow_crashed_recovery {
            session.enable_default_domains().await?;
        }
        Ok((session, false))
    }

    fn resolve_backend_node_ref(
        &self,
        tab_id: &str,
        element_index: usize,
    ) -> Result<ResolvedElementRef> {
        let cache = self.tab_snapshots.read();
        let snap = cache.get(tab_id).ok_or_else(|| {
            AutomationError::InvalidArgument(
                "no cached AX state for this tab; call 'state' before targeting element_index"
                    .to_string(),
            )
        })?;
        let el = snap.find_by_index(element_index).ok_or_else(|| {
            AutomationError::NotFound(format!(
                "element_index {element_index} not found in tab '{tab_id}' AX snapshot"
            ))
        })?;
        let raw_id = el.backend_id.as_deref().ok_or_else(|| {
            AutomationError::InvalidArgument(format!(
                "element_index {element_index} does not have a backendDOMNodeId"
            ))
        })?;
        let backend_node_id = raw_id.parse::<i64>().map_err(|_| {
            AutomationError::InvalidArgument(format!("invalid backendDOMNodeId '{raw_id}'"))
        })?;
        Ok(ResolvedElementRef {
            backend_node_id,
            frame_id: el.frame_id.clone(),
        })
    }

    pub(crate) fn next_snapshot_id(&self) -> String {
        let seq = self
            .snapshot_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        format!("bs_snap_{seq}")
    }

    pub(crate) fn next_screenshot_id(&self) -> String {
        let seq = self
            .screenshot_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        format!("bs_{seq}")
    }

    pub(crate) fn record_tab_screenshot(&self, tab_id: &str, shot_val: &mut Value) {
        let sid = self.next_screenshot_id();
        if let Some(cached) = CachedBrowserScreenshot::from_value(sid.clone(), shot_val) {
            let mut map = self.tab_screenshots.write();
            let list = map.entry(tab_id.to_string()).or_default();
            list.push(cached);
            if list.len() > MAX_CACHED_SCREENSHOTS_PER_TAB {
                let overflow = list.len() - MAX_CACHED_SCREENSHOTS_PER_TAB;
                list.drain(0..overflow);
            }
        }
        if let Some(obj) = shot_val.as_object_mut() {
            obj.insert("screenshot_id".to_string(), json!(sid));
        }
    }

    pub(crate) fn validate_tab_snapshot_id(&self, tab_id: &str, args: &Value) -> Result<()> {
        let Some(expected) = args
            .get("snapshot_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(());
        };
        let current = self.tab_snapshot_ids.read().get(tab_id).cloned();
        if current.as_deref() != Some(expected) {
            return Err(AutomationError::coded(
                "STALE_SNAPSHOT",
                "conflict",
                format!(
                    "stale snapshot_id '{expected}' for tab '{tab_id}' (current: '{}'); AX element indices may have shifted",
                    current.as_deref().unwrap_or("none")
                ),
                "Call `browser state` to refresh the accessibility tree and retry with the new snapshot_id and element_index.",
                true,
                Some(json!({
                    "tab_id": tab_id,
                    "expected_snapshot_id": expected,
                    "current_snapshot_id": current,
                })),
            ));
        }
        Ok(())
    }

    pub(super) fn resolve_tab_indices(
        &self,
        tab_id: &str,
        args: &Value,
    ) -> Result<ResolvedTabIndices> {
        let uses_index = args.get("element_index").and_then(Value::as_u64).is_some()
            || args
                .get("from_element_index")
                .and_then(Value::as_u64)
                .is_some()
            || args
                .get("to_element_index")
                .and_then(Value::as_u64)
                .is_some();
        if uses_index {
            self.validate_tab_snapshot_id(tab_id, args)?;
        }
        let element = match args.get("element_index").and_then(Value::as_u64) {
            Some(idx) => Some(self.resolve_backend_node_ref(tab_id, idx as usize)?),
            None => None,
        };
        let from_element = match args.get("from_element_index").and_then(Value::as_u64) {
            Some(idx) => Some(self.resolve_backend_node_ref(tab_id, idx as usize)?),
            None => None,
        };
        let to_element = match args.get("to_element_index").and_then(Value::as_u64) {
            Some(idx) => Some(self.resolve_backend_node_ref(tab_id, idx as usize)?),
            None => None,
        };
        Ok(ResolvedTabIndices {
            element,
            from_element,
            to_element,
        })
    }
}
