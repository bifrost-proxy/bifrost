//! Keep the host and the native input owner in sync without sharing approvals
//! between concurrent RPCs or writing session approvals to disk.
use super::*;
use crate::policy::AbortStatus;

#[cfg(any(target_os = "macos", test))]
pub(super) type BackgroundCursors = std::collections::HashMap<(i32, u64), (f64, f64)>;

#[cfg(any(target_os = "macos", test))]
const BROWSER_ABORT_POLL_TTL: std::time::Duration = std::time::Duration::from_millis(200);

#[cfg(any(target_os = "macos", test))]
static BROWSER_ABORT_POLL_CACHE: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<std::path::PathBuf, std::time::Instant>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

impl ComputerService {
    #[cfg(any(target_os = "macos", test))]
    pub(super) fn for_request(&self, decisions: crate::policy::AppApprovalsSnapshot) -> Self {
        let approvals = AppApprovalStore::new();
        for app in decisions.session {
            approvals.approve(&app);
        }
        for app in decisions.always {
            approvals.approve_always(&app);
        }
        for app in decisions.denied {
            approvals.deny(&app);
        }
        Self {
            #[cfg(target_os = "macos")]
            approval_stream: None,
            backend: self.backend.clone(),
            abort_switch: self.abort_switch.clone(),
            last_snapshot: self.last_snapshot.clone(),
            last_snapshot_id: self.last_snapshot_id.clone(),
            scoped_snapshots: self.scoped_snapshots.clone(),
            scoped_snapshot_ids: self.scoped_snapshot_ids.clone(),
            snapshot_baselines: self.snapshot_baselines.clone(),
            snapshot_seq: self.snapshot_seq.clone(),
            last_screenshot_frame: self.last_screenshot_frame.clone(),
            rate_limiter: self.rate_limiter.clone(),
            desktop_mutation_lock: self.desktop_mutation_lock.clone(),
            cursors: self.cursors.clone(),
            approvals,
            helper_owner: Default::default(),
            data_dir: None,
            rate_limit_dir: self.rate_limit_dir.clone(),
        }
    }

    // The helper itself has no host data_dir, so it never calls itself.
    fn input_owner(&self) -> Option<CuaHelperClient> {
        if cfg!(any(target_os = "macos", test)) {
            self.data_dir.as_deref().and_then(CuaHelperClient::connect)
        } else {
            None
        }
    }

    pub(crate) fn abort_status(&self) -> AbortStatus {
        Self::poll_abort(&self.abort_switch, self.input_owner())
    }

    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn clear_browser_abort_poll_cache() {
        BROWSER_ABORT_POLL_CACHE.lock().clear();
    }

    #[cfg(any(target_os = "macos", test))]
    pub(crate) async fn check_browser_abort(
        switch: &AbortSwitch,
        dir: &std::path::Path,
    ) -> Result<()> {
        switch.check()?;
        let cache_key = dir.to_path_buf();
        if let Some(last_ok) = BROWSER_ABORT_POLL_CACHE.lock().get(&cache_key).copied() {
            if last_ok.elapsed() < BROWSER_ABORT_POLL_TTL {
                return Ok(());
            }
        }
        let shared = switch.clone();
        let dir_owned = cache_key.clone();
        let status = tokio::task::spawn_blocking(move || {
            Self::poll_abort(&shared, CuaHelperClient::connect(&dir_owned))
        })
        .await
        .map_err(|e| AutomationError::ComputerUse(e.to_string()))?;
        if status.aborted {
            BROWSER_ABORT_POLL_CACHE.lock().remove(&cache_key);
        } else {
            BROWSER_ABORT_POLL_CACHE
                .lock()
                .insert(cache_key, std::time::Instant::now());
        }
        switch.check()
    }

    fn poll_abort(switch: &AbortSwitch, client: Option<CuaHelperClient>) -> AbortStatus {
        let reply = client.and_then(|client| client.call_overlay("abort.poll", json!({})).ok());
        let mut status = switch.status();
        if let Some(reply) = reply {
            if let Some(remote) = reply
                .get("status")
                .and_then(|v| serde_json::from_value::<AbortStatus>(v.clone()).ok())
            {
                status.escape_listener_active |= remote.escape_listener_active;
                status.takeover_active |= remote.takeover_active;
                if remote.aborted && !status.aborted {
                    status.reason = remote.reason;
                }
                status.aborted |= remote.aborted;
            } else {
                status.aborted |= reply["aborted"] == true;
            }
            // A physical Escape must also stop browser and REPL commands.
            // Latch it across Helper restarts until the host explicitly resets.
            if status.aborted && !switch.is_aborted() {
                switch.trigger(status.reason.as_deref().unwrap_or("Escape"));
            }
        }
        if status.aborted {
            status.takeover_active = false;
        }
        status
    }

    pub(crate) fn trigger_abort(&self, reason: &str) {
        #[cfg(any(target_os = "macos", test))]
        Self::clear_browser_abort_poll_cache();
        self.abort_switch.trigger(reason);
        self.on_abort();
        if let Some(client) = self.input_owner() {
            // Older helpers also implement the native abort command.
            if let Err(err) = client.call_overlay(
                "cua.execute",
                json!({"op":"abort","args":{"reason":reason}}),
            ) {
                tracing::warn!(%err,"Helper did not acknowledge abort");
            }
        }
    }

    pub(crate) fn reset_abort(&self) {
        #[cfg(any(target_os = "macos", test))]
        Self::clear_browser_abort_poll_cache();
        if let Some(client) = self.input_owner() {
            if !matches!(client.reset_abort(),Ok(reply) if reply["aborted"]==false) {
                self.abort_switch
                    .trigger("Helper did not acknowledge reset. Retry when it is running.");
                return;
            }
        }
        if self.abort_switch.is_aborted() {
            self.on_abort();
        }
        self.abort_switch.reset();
    }

    pub(super) fn release_inputs(&self) -> Result<()> {
        if let Some(client) = self.input_owner() {
            let response = client.call_overlay("inputs.release", json!({}))?;
            if response["released"] != true {
                return Err(AutomationError::ComputerUse(
                    "Helper did not confirm input cleanup".into(),
                ));
            }
        } else if cfg!(all(target_os = "macos", not(test))) && self.data_dir.is_some() {
            return Err(AutomationError::ComputerUse(
                "Helper unavailable during input cleanup".into(),
            ));
        } else {
            self.on_abort();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::AppApprovalsSnapshot;

    #[test]
    fn snapshots_are_per_request_and_deny_wins_without_resetting_input_state() {
        let service = ComputerService::with_default_backend(AbortSwitch::new());
        let cfg = ComputerUseConfig {
            require_app_approval: true,
            ..Default::default()
        };
        service.approvals.deny("Editor");
        let permitted = service.for_request(AppApprovalsSnapshot {
            session: vec!["editor".into()],
            always: vec!["notes".into()],
            ..Default::default()
        });
        let denied = service.for_request(AppApprovalsSnapshot {
            session: vec!["editor".into()],
            denied: vec!["editor".into()],
            ..Default::default()
        });
        for app in ["editor", "notes"] {
            permitted
                .enforce_app_and_approval(&cfg, Some(app), None, 0)
                .unwrap();
            assert!(denied
                .enforce_app_and_approval(&cfg, Some(app), None, 0)
                .is_err());
            assert!(service
                .enforce_app_and_approval(&cfg, Some(app), None, 0)
                .is_err());
        }
        assert!(Arc::ptr_eq(
            &service.last_snapshot,
            &permitted.last_snapshot
        ));
        assert!(Arc::ptr_eq(
            &service.last_screenshot_frame,
            &permitted.last_screenshot_frame
        ));
        assert!(Arc::ptr_eq(&service.rate_limiter, &permitted.rate_limiter));
        service.abort_switch.trigger("Esc");
        assert!(permitted.abort_status().aborted);
    }
}
