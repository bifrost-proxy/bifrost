use super::*;

impl RemoteInvokeWorker {
    pub(super) async fn run_loop(&self) {
        let mut reconnect_delay = INITIAL_RECONNECT_DELAY_MS;
        let mut missing_session_token_logged = false;

        loop {
            if self.shutdown.load(Ordering::SeqCst) {
                info!("remote invoke worker shutting down");
                *self.state.write() = WorkerState::Disconnected;
                return;
            }

            if self.registration_session_token().is_none() {
                *self.state.write() = WorkerState::Disconnected;
                if !missing_session_token_logged {
                    info!("remote invoke relay registration waiting for sync session token");
                    missing_session_token_logged = true;
                }
                self.sleep_with_shutdown_check(reconnect_delay).await;
                reconnect_delay = (reconnect_delay * 2).min(MAX_RECONNECT_DELAY_MS);
                continue;
            }

            missing_session_token_logged = false;
            *self.state.write() = WorkerState::Registering;

            match self.register_with_relay().await {
                Ok(_) => {
                    info!("registered with relay server");
                    reconnect_delay = INITIAL_RECONNECT_DELAY_MS;
                }
                Err(e) => {
                    error!(error = %e, "failed to register with relay");
                    *self.state.write() = WorkerState::Disconnected;
                    self.sleep_with_shutdown_check(reconnect_delay).await;
                    reconnect_delay = (reconnect_delay * 2).min(MAX_RECONNECT_DELAY_MS);
                    continue;
                }
            }

            *self.state.write() = WorkerState::Connecting;

            match self.run_sse_session().await {
                Ok(_) => {
                    info!("SSE session ended normally");
                    reconnect_delay = INITIAL_RECONNECT_DELAY_MS;
                }
                Err(e) => {
                    warn!(error = %e, "SSE session ended with error");
                }
            }

            if self.shutdown.load(Ordering::SeqCst) {
                return;
            }

            *self.state.write() = WorkerState::Reconnecting;
            info!(delay_ms = reconnect_delay, "reconnecting to relay");
            self.sleep_with_shutdown_check(reconnect_delay).await;
            reconnect_delay = (reconnect_delay * 2).min(MAX_RECONNECT_DELAY_MS);
        }
    }

    pub(super) fn registration_session_token(&self) -> Option<String> {
        normalize_registration_session_token(
            self.sync_manager
                .as_ref()
                .and_then(|manager| manager.session_token_for_remote(&self.relay_client.base_url()))
                .or_else(|| std::env::var("BIFROST_REMOTE_SESSION_TOKEN").ok()),
        )
    }

    pub(super) async fn register_with_relay(&self) -> Result<()> {
        let now = now_millis() / 1000;
        let user_auth_token = self.registration_session_token();
        let Some(user_auth_token) = user_auth_token else {
            return Err(BifrostError::Config(
                "remote invoke client registration requires a sync session token".to_string(),
            ));
        };
        let challenge = self
            .relay_client
            .request_registration_challenge(
                &ClientRegistrationChallengeRequest {
                    client_instance_id: self.identity.instance_id.clone(),
                },
                Some(user_auth_token.as_str()),
            )
            .await?;
        let payload = build_registration_signature_payload(
            &challenge.challenge_id,
            &challenge.challenge,
            &self.identity.instance_id,
            &self.identity.device_name,
            &self.identity.platform,
            env!("CARGO_PKG_VERSION"),
            &self.identity.long_term_pubkey,
            now,
        );
        let signature = self
            .identity
            .sign_registration_payload(payload.as_bytes())?;

        let req = ClientRegistrationRequest {
            challenge_id: challenge.challenge_id,
            client_instance_id: self.identity.instance_id.clone(),
            client_long_term_pubkey: self.identity.long_term_pubkey.clone(),
            device_name: self.identity.device_name.clone(),
            platform: self.identity.platform.clone(),
            bifrost_version: env!("CARGO_PKG_VERSION").to_string(),
            signature,
            timestamp: now,
            ssh_device_route: self.ssh_key_store.active_route().ok(),
        };

        let resp = self
            .relay_client
            .register(&req, Some(user_auth_token.as_str()))
            .await?;
        self.relay_client.set_auth_token(resp.client_auth_token);
        info!("relay auth token acquired, expires_at={}", resp.expires_at);
        Ok(())
    }

    pub(super) async fn run_sse_session(&self) -> Result<()> {
        self.relay_client.ensure_secure_base_url()?;
        let idle_timeout = Duration::from_millis(
            self.config
                .sse_keepalive_ms
                .saturating_mul(SSE_IDLE_TIMEOUT_MULTIPLIER),
        );
        let stream_id = uuid::Uuid::new_v4().to_string();
        *self.current_stream_id.write() = Some(stream_id.clone());

        info!(stream_id = %stream_id, "connecting SSE stream");

        let response = self
            .relay_client
            .build_sse_request(&stream_id)
            .send()
            .await
            .map_err(|e| BifrostError::Network(format!("SSE connect failed: {}", e)))?;

        if !response.status().is_success() {
            return Err(BifrostError::Network(format!(
                "SSE connect returned status {}",
                response.status()
            )));
        }

        // A relay/TLB may close long-lived SSE streams periodically. Reconnect
        // must not reject active pairing offers that are still waiting for
        // local user approval; only prune entries that are already expired.
        self.cleanup_expired_pairings();

        match self.relay_client.fetch_active_grants().await {
            Ok(grants_data) => {
                let now = now_millis();
                let mut count = 0u32;
                let synced_transport = self.grant_crypto.read().clone();
                let synced_policy = self.grant_policy.read().clone();
                let mut relay_active_ids = HashSet::new();
                for item in &grants_data {
                    if let Some(gi) =
                        build_grant_info_from_grant_created(item, &self.identity.instance_id, now)
                    {
                        let gid = gi.grant_id.clone();
                        relay_active_ids.insert(gid.clone());
                        let mut gi = apply_stored_grant_policy(gi, synced_policy.get(&gid));
                        // F-09: Target local grant state is the single source of truth.
                        // Relay reconciliation may only narrow/revoke; it must never
                        // fabricate an unapproved grant, extend expires_at, or escalate
                        // grant_mode/scope/policies.
                        let existing_local = self.local_grants.read().get(&gid).cloned();
                        if let Some(existing) = existing_local.as_ref() {
                            preserve_existing_grant_runtime_state(&mut gi, existing);
                        } else if !synced_policy.contains_key(&gid) {
                            warn!(
                                grant_id = %gid,
                                "SECURITY: ignoring relay active grant missing local authorization record"
                            );
                            continue;
                        }
                        if !has_usable_grant_crypto(&synced_transport, &gi) {
                            if gi.auth_method == AuthMethod::SshPublickey {
                                warn!(
                                    grant_id = %gid,
                                    "active SSH relay grant is missing local encrypted transport context during SSE sync; keeping relay grant for ssh_connect reconciliation"
                                );
                                continue;
                            }
                            warn!(
                                grant_id = %gid,
                                "active relay grant is missing usable encrypted transport context locally; keeping relay grant"
                            );
                            continue;
                        }
                        self.persist_grant_info(&gid, &gi);
                        self.local_grants.write().insert(gid, gi);
                        count += 1;
                    }
                }

                let local_orphans: Vec<String> = {
                    let grants = self.local_grants.read();
                    grants
                        .iter()
                        .filter(|(id, info)| {
                            !relay_active_ids.contains(id.as_str())
                                && should_purge_relay_orphan_grant(info, now)
                        })
                        .map(|(id, _)| id.clone())
                        .collect()
                };
                if !local_orphans.is_empty() {
                    info!(
                        count = local_orphans.len(),
                        "purging local grants not present in relay active set (SSE reconciliation)"
                    );
                    for orphan_id in &local_orphans {
                        self.local_grants.write().remove(orphan_id);
                        self.remove_grant_crypto(orphan_id);
                        self.remove_grant_policy(orphan_id);
                        self.remove_grant_info(orphan_id);
                    }
                }

                if let Err(error) = self
                    .grant_info_store
                    .retain_only(&self.relay_client.base_url(), &relay_active_ids)
                {
                    warn!(error = %error, "retain_only grant info store failed during SSE reconciliation");
                }

                if count > 0 {
                    info!(
                        count = count,
                        "synced active grants from relay on SSE connect"
                    );
                }
            }
            Err(e) => {
                debug!(error = %e, "fetch_active_grants on SSE connect (non-fatal, relay may not support this endpoint)");
            }
        }

        *self.state.write() = WorkerState::Connected;
        info!(stream_id = %stream_id, "SSE stream connected");

        let heartbeat_interval = Duration::from_secs(HEARTBEAT_INTERVAL_SECS);
        let mut heartbeat_ticker = tokio::time::interval(heartbeat_interval);
        heartbeat_ticker.tick().await;

        let pair_code_check_interval = Duration::from_secs(PAIR_CODE_REFRESH_CHECK_SECS);
        let mut pair_code_ticker = tokio::time::interval(pair_code_check_interval);
        pair_code_ticker.tick().await;

        let grant_cleanup_interval = Duration::from_secs(GRANT_CLEANUP_INTERVAL_SECS);
        let mut grant_cleanup_ticker = tokio::time::interval(grant_cleanup_interval);
        grant_cleanup_ticker.tick().await;

        let pending_poll_interval = Duration::from_secs(PENDING_PAIRING_POLL_SECS);
        let mut pending_poll_ticker = tokio::time::interval(pending_poll_interval);
        pending_poll_ticker.tick().await;

        let active_call_reconcile_interval =
            Duration::from_millis(ACTIVE_CALL_RECONCILE_INTERVAL_MS);
        let mut active_call_reconcile_ticker =
            tokio::time::interval(active_call_reconcile_interval);
        active_call_reconcile_ticker.tick().await;

        let mut event_name = String::new();
        let mut data_buf = String::new();

        let mut stream = response.bytes_stream();
        use futures_util::StreamExt;

        let mut partial_line = String::new();
        let idle_deadline = tokio::time::sleep(idle_timeout);
        tokio::pin!(idle_deadline);

        loop {
            tokio::select! {
                _ = &mut idle_deadline => {
                    return Err(BifrostError::Network(format!(
                        "SSE stream idle timeout after {} ms; reconnecting (stream_id={stream_id})",
                        idle_timeout.as_millis()
                    )));
                }
                _ = heartbeat_ticker.tick() => {
                    if self.shutdown.load(Ordering::SeqCst) {
                        return Ok(());
                    }
                    if let Err(e) = self.send_heartbeat(&stream_id).await {
                        if is_relay_unauthorized(&e) {
                            warn!(error = %e, "heartbeat auth rejected, triggering reconnect");
                            return Err(e);
                        }
                        warn!(error = %e, "heartbeat failed");
                    }
                }
                _ = pair_code_ticker.tick() => {
                    self.maybe_refresh_pair_code().await;
                }
                _ = grant_cleanup_ticker.tick() => {
                    self.periodic_grant_cleanup();
                }
                _ = pending_poll_ticker.tick() => {
                    self.poll_pending_pairings_from_relay().await;
                }
                _ = active_call_reconcile_ticker.tick() => {
                    self.reconcile_active_calls_with_relay().await;
                }
                _ = self.reconnect_notify.notified() => {
                    info!("reconnect signal received during SSE session, disconnecting");
                    return Ok(());
                }
                chunk = stream.next() => {
                    match chunk {
                        Some(Ok(bytes)) => {
                            idle_deadline
                                .as_mut()
                                .reset(tokio::time::Instant::now() + idle_timeout);
                            let text = String::from_utf8_lossy(&bytes);
                            debug!(
                                bytes_len = bytes.len(),
                                "SSE chunk received"
                            );
                            partial_line.push_str(&text);

                            while let Some(newline_pos) = partial_line.find('\n') {
                                let line = partial_line[..newline_pos].trim_end_matches('\r').to_string();
                                partial_line = partial_line[newline_pos + 1..].to_string();

                                if line.is_empty() {
                                    if !event_name.is_empty() && !data_buf.is_empty() {
                                        self.dispatch_sse_event(&event_name, &data_buf).await;
                                    }
                                    event_name.clear();
                                    data_buf.clear();
                                } else if let Some(ev) = line.strip_prefix("event:") {
                                    event_name = ev.trim().to_string();
                                } else if let Some(d) = line.strip_prefix("data:") {
                                    if !data_buf.is_empty() {
                                        data_buf.push('\n');
                                    }
                                    data_buf.push_str(d.trim());
                                } else if line.starts_with(':') {
                                    debug!(comment = %line, "SSE comment");
                                }
                            }
                        }
                        Some(Err(e)) => {
                            return Err(BifrostError::Network(format!("SSE read error: {}", e)));
                        }
                        None => {
                            info!("SSE stream closed by server");
                            return Ok(());
                        }
                    }
                }
            }
        }
    }

    pub(super) async fn send_heartbeat(&self, stream_id: &str) -> Result<()> {
        let active_ids = self.active_call_ids();
        // This is intentionally three-state: omitted means the local key store
        // could not be read, null means no active SSH key and the relay should
        // clear the route, and an object publishes the active key route.
        let ssh_device_route = match self.ssh_key_store.active_route() {
            Ok(route) => Some(route),
            Err(e) => {
                warn!(error = %e, "failed to read ssh active_route for heartbeat, omitting field");
                None
            }
        };
        let req = ClientHeartbeatRequest {
            client_instance_id: self.identity.instance_id.clone(),
            stream_id: stream_id.to_string(),
            active_call_ids: active_ids,
            ssh_device_route,
        };
        self.relay_client.heartbeat(&req).await?;
        debug!("heartbeat sent");
        Ok(())
    }

    pub(super) fn cleanup_expired_pairings(&self) {
        let ttl_ms = self.config.pair_code_ttl_secs * 1000;
        let now = now_millis();
        let mut pairings = self.pending_pairings.write();
        let before = pairings.len();
        pairings.retain(|id, tp| {
            let alive = pairing_request_is_alive(tp, now, ttl_ms);
            if !alive {
                info!(
                    pairing_id = %id,
                    age_secs = (now - tp.received_at) / 1000,
                    expires_at = tp.request.expires_at,
                    "removing expired pairing request"
                );
            }
            alive
        });
        let removed = before - pairings.len();
        if removed > 0 {
            debug!(
                removed = removed,
                remaining = pairings.len(),
                "expired pairings cleanup done"
            );
        }
    }

    pub async fn poll_pending_pairings_from_relay(&self) {
        if self.discovery_session.read().is_none() {
            return;
        }

        let pairings = match self.relay_client.poll_pending_pairings().await {
            Ok(p) => p,
            Err(e) => {
                debug!(error = %e, "poll_pending_pairings_from_relay failed (non-fatal)");
                return;
            }
        };

        if pairings.is_empty() {
            return;
        }

        let now = now_millis();
        let mut added = 0u32;
        for p in pairings {
            let pairing_id = match p.get("pairing_id").and_then(|v| v.as_str()) {
                Some(id) => id.to_string(),
                None => continue,
            };

            if self.pending_pairings.read().contains_key(&pairing_id) {
                continue;
            }

            let caller_info = CallerInfo {
                fingerprint: p
                    .get("caller_fingerprint")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                caller_pubkey: p
                    .get("caller_pubkey")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                display_name: p
                    .get("caller_display_name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                user_agent: p
                    .get("user_agent")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                source_ip: p
                    .get("source_ip")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                platform: p
                    .get("platform")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                hostname: p
                    .get("hostname")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                username: p
                    .get("username")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                label: p
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                os_version: p
                    .get("os_version")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                arch: p
                    .get("arch")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                caller_ephemeral_sig: p
                    .get("caller_ephemeral_sig")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                ssh_auth_proof: None,
            };
            let caller_pubkey = p
                .get("caller_pubkey")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let caller_ephemeral_pub = p
                .get("caller_ephemeral_pub")
                .and_then(|v| v.as_str())
                .map(|value| value.to_string());
            let client_ephemeral_pub = p
                .get("client_ephemeral_pub")
                .and_then(|v| v.as_str())
                .map(|value| value.to_string());

            let request = PairingRequest {
                pairing_id: pairing_id.clone(),
                caller_info,
                command_summary: Default::default(),
                command: Default::default(),
                caller_pubkey,
                expires_at: p.get("expires_at").and_then(parse_relay_timestamp_millis),
                client_ephemeral_pub,
                caller_ephemeral_pub,
            };

            info!(
                pairing_id = %pairing_id,
                "discovered pending pairing via relay polling (SSE push may have been missed)"
            );

            let pair_code_snapshot = self
                .discovery_session
                .read()
                .as_ref()
                .map(|ds| ds.pair_code.clone());
            let timestamped = TimestampedPairing {
                request,
                received_at: now,
                caller_ephemeral_sig: p
                    .get("caller_ephemeral_sig")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                pair_code_snapshot,
            };
            self.pending_pairings
                .write()
                .insert(pairing_id, timestamped);
            added += 1;
        }

        if added > 0 {
            info!(
                added = added,
                "added pending pairings from relay poll fallback"
            );
        }
    }

    pub(super) async fn reconcile_active_calls_with_relay(&self) {
        let call_ids: Vec<String> = self.active_calls.read().keys().cloned().collect();
        if call_ids.is_empty() {
            return;
        }

        for call_id in call_ids {
            let call = match self.relay_client.fetch_client_call(&call_id).await {
                Ok(call) => call,
                Err(error) => {
                    debug!(
                        error = %error,
                        call_id = %call_id,
                        "fetch_client_call failed during active call reconcile"
                    );
                    continue;
                }
            };

            let Some(status) = parse_call_status_from_relay(&call) else {
                debug!(
                    call_id = %call_id,
                    "fetch_client_call returned payload without status"
                );
                continue;
            };

            if status != CallStatus::Cancelled {
                continue;
            }

            info!(
                call_id = %call_id,
                "relay already marked active call cancelled, reconciling local state"
            );
            self.apply_cancelled_call(&call_id);
        }
    }

    pub fn list_grants_and_cleanup(&self) -> Vec<serde_json::Value> {
        self.restore_persisted_grants_for_current_relay();
        let now = now_millis();
        let mut grants = self.local_grants.write();
        let mut dead_ids = Vec::new();
        let mut live = Vec::new();
        let active_grant_ids: HashSet<String> = self
            .active_calls
            .read()
            .values()
            .map(|active| active.grant_id.clone())
            .collect();

        for (id, info) in grants.iter() {
            let can_remove = !active_grant_ids.contains(id);
            if can_remove && (is_grant_info_dead(info, now) || is_grant_info_stale(info, now)) {
                dead_ids.push(id.clone());
            } else if let Ok(mut val) = serde_json::to_value(info) {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert(
                        "first_connected_at".to_string(),
                        json!(info.first_authorized_at),
                    );
                    obj.insert("created_at".to_string(), json!(info.first_authorized_at));
                }
                live.push(val);
            }
        }

        if !dead_ids.is_empty() {
            let count = dead_ids.len();
            for id in &dead_ids {
                grants.remove(id);
            }
            drop(grants);
            for id in &dead_ids {
                self.remove_grant_crypto(id);
                self.remove_grant_policy(id);
                self.remove_grant_info(id);
            }
            debug!(
                removed = count,
                remaining = self.local_grants.read().len(),
                "cleaned up expired/dead/stale grants from local_grants"
            );
        }

        live
    }

    pub(super) fn restore_persisted_grants_for_current_relay(&self) {
        let relay_url = self.relay_client.base_url();
        let restored_crypto = match self.grant_crypto_store.load_for_relay(&relay_url) {
            Ok(restored) => restored,
            Err(error) => {
                warn!(error = %error, "reload persisted grant crypto failed before grant list");
                return;
            }
        };
        let mut usable_grant_ids = HashSet::new();
        {
            let mut local_crypto = self.grant_crypto.write();
            for (grant_id, material) in restored_crypto {
                usable_grant_ids.insert(grant_id.clone());
                local_crypto
                    .entry(grant_id)
                    .or_insert_with(|| GrantCryptoMaterial {
                        shared_secret: material.shared_secret,
                        caller_ephemeral_pub: material.caller_ephemeral_pub,
                        client_ephemeral_pub: material.client_ephemeral_pub,
                        caller_long_term_fp: material.caller_long_term_fp,
                        peer_binding_fp: material.peer_binding_fp,
                    });
            }
        }

        let restored_info = match self.grant_info_store.load_for_relay(&relay_url) {
            Ok(restored) => restored,
            Err(error) => {
                warn!(error = %error, "reload persisted grant info failed before grant list");
                return;
            }
        };
        if restored_info.is_empty() {
            return;
        }

        let stored_policy = self.grant_policy.read().clone();
        let mut restored_count = 0u32;
        let mut grants = self.local_grants.write();
        for (grant_id, mut info) in restored_info {
            if grants.contains_key(&grant_id) || !usable_grant_ids.contains(&grant_id) {
                continue;
            }
            info = apply_stored_grant_policy(info, stored_policy.get(&grant_id));
            grants.insert(grant_id, info);
            restored_count += 1;
        }
        if restored_count > 0 {
            debug!(
                count = restored_count,
                "restored missing local grants from persisted store before grant list"
            );
        }
    }

    pub(super) fn periodic_grant_cleanup(&self) {
        let live = self.list_grants_and_cleanup();
        debug!(
            active_grants = live.len(),
            "periodic grant cleanup check done"
        );
    }

    pub async fn delete_grant(&self, grant_id: &str) -> Result<()> {
        let relay_result = self.relay_client.delete_grant(grant_id).await;
        self.local_grants.write().remove(grant_id);
        self.remove_grant_crypto(grant_id);
        self.remove_grant_policy(grant_id);
        self.remove_grant_info(grant_id);
        match relay_result {
            Ok(_) => {
                info!(grant_id = %grant_id, "grant deleted from local and relay");
            }
            Err(e) => {
                warn!(grant_id = %grant_id, error = %e, "grant deleted locally but failed to delete from relay");
            }
        }
        Ok(())
    }

    pub async fn update_grant(
        &self,
        grant_id: &str,
        requested_grant_scope: Option<GrantScope>,
        requested_file_access: Option<FileAccessScope>,
        requested_policy_binding: Option<Value>,
        requested_interactive_allowed: Option<bool>,
        requested_stdin_allowed: Option<bool>,
    ) -> Result<Value> {
        self.update_grant_with_automation(
            grant_id,
            requested_grant_scope,
            requested_file_access,
            None,
            None,
            requested_policy_binding,
            requested_interactive_allowed,
            requested_stdin_allowed,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn update_grant_with_automation(
        &self,
        grant_id: &str,
        requested_grant_scope: Option<GrantScope>,
        requested_file_access: Option<FileAccessScope>,
        requested_computer_use: Option<AutomationScope>,
        requested_browser_use: Option<AutomationScope>,
        requested_policy_binding: Option<Value>,
        requested_interactive_allowed: Option<bool>,
        requested_stdin_allowed: Option<bool>,
    ) -> Result<Value> {
        let existing = self
            .local_grants
            .read()
            .get(grant_id)
            .cloned()
            .ok_or_else(|| BifrostError::NotFound(format!("grant '{}' not found", grant_id)))?;

        if shell_policy_binding_uses_default_ssh_key_policy(requested_policy_binding.as_ref()) {
            ensure_default_ssh_key_shell_policy()?;
        }

        let updated_shell_grant = updated_shell_grant_provision(
            &existing,
            requested_grant_scope,
            requested_file_access,
            requested_policy_binding,
            requested_interactive_allowed,
            requested_stdin_allowed,
        )?;
        let computer_use = requested_computer_use.unwrap_or(existing.computer_use);
        let browser_use = requested_browser_use.unwrap_or(existing.browser_use);

        let req = UpdateGrantRequest {
            client_instance_id: self.identity.instance_id.clone(),
            grant_scope: Some(updated_shell_grant.grant_scope),
            file_access: Some(updated_shell_grant.file_access),
            computer_use: Some(computer_use),
            browser_use: Some(browser_use),
        };

        let result = self.relay_client.update_grant(grant_id, &req).await?;
        let mut updated_info = build_grant_info_from_grant_created(
            &result,
            &existing.client_instance_id,
            existing.first_authorized_at,
        )
        .unwrap_or_else(|| GrantInfo {
            grant_id: existing.grant_id.clone(),
            client_instance_id: existing.client_instance_id.clone(),
            caller_fingerprint: existing.caller_fingerprint.clone(),
            caller_display_name: existing.caller_display_name.clone(),
            label: existing.label.clone(),
            grant_mode: existing.grant_mode,
            grant_scope: updated_shell_grant.grant_scope,
            file_access: updated_shell_grant.file_access,
            computer_use,
            browser_use,
            auth_method: existing.auth_method,
            status: existing.status,
            first_authorized_at: existing.first_authorized_at,
            last_command_at: existing.last_command_at,
            expires_at: existing.expires_at,
            last_used_at: existing.last_used_at,
            max_calls: existing.max_calls,
            remaining_calls: existing.remaining_calls,
            use_count: existing.use_count,
            ssh_key_id: existing.ssh_key_id.clone(),
            ssh_key_fingerprint: existing.ssh_key_fingerprint.clone(),
            caller_ephemeral_pub: existing.caller_ephemeral_pub.clone(),
            client_ephemeral_pub: existing.client_ephemeral_pub.clone(),
            policy_binding: updated_shell_grant.policy_binding.clone(),
            shell_policy_set_version_snapshot: updated_shell_grant
                .shell_policy_set_version_snapshot,
            interactive_allowed: updated_shell_grant.interactive_allowed,
            stdin_allowed: updated_shell_grant.stdin_allowed,
            os_version: existing.os_version.clone(),
            arch: existing.arch.clone(),
        });
        // Preserve authoritative local runtime/expiration/mode state first,
        // then apply the explicitly user-requested local policy updates.
        preserve_existing_grant_runtime_state(&mut updated_info, &existing);
        updated_info.grant_scope = updated_shell_grant.grant_scope;
        updated_info.policy_binding = updated_shell_grant.policy_binding.clone();
        updated_info.file_access = updated_shell_grant.file_access;
        updated_info.computer_use = computer_use;
        updated_info.browser_use = browser_use;
        updated_info.shell_policy_set_version_snapshot =
            updated_shell_grant.shell_policy_set_version_snapshot;
        updated_info.interactive_allowed = updated_shell_grant.interactive_allowed;
        updated_info.stdin_allowed = updated_shell_grant.stdin_allowed;

        self.local_grants
            .write()
            .insert(grant_id.to_string(), updated_info.clone());
        // The isolated Remote Execution broker runs in the main process and
        // reloads GrantInfo from the shared store for every authorization.
        // Keep that authoritative view in sync with the worker's live grant;
        // persisting only StoredGrantPolicy leaves file_access/scope stale.
        self.persist_grant_info(grant_id, &updated_info);
        self.persist_grant_policy(
            grant_id,
            &StoredGrantPolicy {
                grant_scope: updated_shell_grant.grant_scope,
                file_access: updated_shell_grant.file_access,
                computer_use,
                browser_use,
                policy_binding: updated_shell_grant.policy_binding.clone(),
                shell_policy_set_version_snapshot: updated_shell_grant
                    .shell_policy_set_version_snapshot,
                interactive_allowed: updated_shell_grant.interactive_allowed,
                stdin_allowed: updated_shell_grant.stdin_allowed,
            },
        );
        info!(grant_id = %grant_id, "grant updated locally and on relay");
        serde_json::to_value(updated_info).map_err(|error| {
            BifrostError::Config(format!("serialize grant update result: {error}"))
        })
    }

    pub(super) fn persist_grant_crypto(&self, grant_id: &str, material: &GrantCryptoMaterial) {
        let stored = StoredGrantCryptoMaterial {
            shared_secret: material.shared_secret.clone(),
            caller_ephemeral_pub: material.caller_ephemeral_pub.clone(),
            client_ephemeral_pub: material.client_ephemeral_pub.clone(),
            caller_long_term_fp: material.caller_long_term_fp.clone(),
            peer_binding_fp: material.peer_binding_fp.clone(),
        };
        if let Err(error) =
            self.grant_crypto_store
                .upsert(&self.relay_client.base_url(), grant_id, &stored)
        {
            warn!(error = %error, grant_id = %grant_id, "persist grant crypto failed");
        }
    }

    pub(super) fn get_grant_crypto(&self, grant_id: &str) -> Option<GrantCryptoMaterial> {
        if let Some(material) = self.grant_crypto.read().get(grant_id).cloned() {
            return Some(material);
        }

        let restored = match self
            .grant_crypto_store
            .load_for_relay(&self.relay_client.base_url())
        {
            Ok(restored) => restored,
            Err(error) => {
                warn!(error = %error, grant_id = %grant_id, "reload grant crypto store failed");
                return None;
            }
        };
        let stored = restored.get(grant_id)?;
        let material = GrantCryptoMaterial {
            shared_secret: stored.shared_secret.clone(),
            caller_ephemeral_pub: stored.caller_ephemeral_pub.clone(),
            client_ephemeral_pub: stored.client_ephemeral_pub.clone(),
            caller_long_term_fp: stored.caller_long_term_fp.clone(),
            peer_binding_fp: stored.peer_binding_fp.clone(),
        };
        self.grant_crypto
            .write()
            .insert(grant_id.to_string(), material.clone());
        Some(material)
    }

    pub(super) fn persist_grant_policy(&self, grant_id: &str, policy: &StoredGrantPolicy) {
        self.grant_policy
            .write()
            .insert(grant_id.to_string(), policy.clone());
        if let Err(error) =
            self.grant_policy_store
                .upsert(&self.relay_client.base_url(), grant_id, policy)
        {
            warn!(error = %error, grant_id = %grant_id, "persist grant policy failed");
        }
    }

    pub(super) fn remove_grant_crypto(&self, grant_id: &str) {
        self.grant_crypto.write().remove(grant_id);
        if let Err(error) = self.grant_crypto_store.remove(grant_id) {
            warn!(error = %error, grant_id = %grant_id, "remove persisted grant crypto failed");
        }
    }

    pub(super) fn remove_grant_policy(&self, grant_id: &str) {
        self.grant_policy.write().remove(grant_id);
        if let Err(error) = self.grant_policy_store.remove(grant_id) {
            warn!(error = %error, grant_id = %grant_id, "remove persisted grant policy failed");
        }
        match file_policy_remove_grant_id_grant(grant_id) {
            Ok(true) => {
                info!(grant_id = %grant_id, "removed per-grant file access policy");
            }
            Ok(false) => {}
            Err(error) => {
                warn!(error = %error, grant_id = %grant_id, "remove per-grant file access policy failed");
            }
        }
    }

    pub(super) fn persist_grant_info(&self, grant_id: &str, info: &GrantInfo) {
        if let Err(error) =
            self.grant_info_store
                .upsert(&self.relay_client.base_url(), grant_id, info)
        {
            warn!(error = %error, grant_id = %grant_id, "persist grant info failed");
        }
    }

    pub(super) fn remove_grant_info(&self, grant_id: &str) {
        if let Err(error) = self.grant_info_store.remove(grant_id) {
            warn!(error = %error, grant_id = %grant_id, "remove persisted grant info failed");
        }
    }

    pub(super) async fn maybe_refresh_pair_code(&self) {
        self.cleanup_expired_pairings();

        let needs_refresh = {
            let session = self.discovery_session.read();
            match session.as_ref() {
                Some(ds) => ds.expires_at <= now_millis(),
                None => false,
            }
        };

        if needs_refresh {
            match self.refresh_pair_code().await {
                Ok(Some(new_session)) => {
                    info!(
                        pair_code = %new_session.pair_code,
                        expires_at = new_session.expires_at,
                        "auto-refreshed expired pair code"
                    );
                }
                Ok(None) => {}
                Err(e) => {
                    warn!(error = %e, "failed to auto-refresh pair code");
                }
            }
        }
    }

    pub(super) async fn dispatch_sse_event(&self, event_name: &str, data: &str) {
        if event_name == "ping" {
            debug!(
                event = %event_name,
                data_len = data.len(),
                "dispatching SSE event"
            );
        } else {
            info!(
                event = %event_name,
                data_len = data.len(),
                "dispatching SSE event"
            );
        }

        match event_name {
            "client_hello_ack" => {
                info!("received client_hello_ack from relay");
            }
            "pairing_request" => match serde_json::from_str::<Value>(data) {
                Ok(v) => self.handle_pairing_request(v).await,
                Err(e) => warn!(error = %e, "failed to parse pairing_request"),
            },
            "grant_created" => match serde_json::from_str::<Value>(data) {
                Ok(v) => self.handle_grant_created(v).await,
                Err(e) => warn!(error = %e, "failed to parse grant_created"),
            },
            "call_open" => match serde_json::from_str::<Value>(data) {
                Ok(v) => self.handle_call_open(v).await,
                Err(e) => warn!(error = %e, "failed to parse call_open"),
            },
            "call_frame" => match serde_json::from_str::<Value>(data) {
                Ok(v) => self.handle_call_frame(v).await,
                Err(e) => warn!(error = %e, "failed to parse call_frame"),
            },
            "call_cancel" => match serde_json::from_str::<Value>(data) {
                Ok(v) => {
                    if let Some(call_id) = v.get("call_id").and_then(|c| c.as_str()) {
                        info!(call_id = %call_id, "call cancelled by caller");
                        self.apply_cancelled_call(call_id);
                    }
                }
                Err(e) => warn!(error = %e, "failed to parse call_cancel"),
            },
            "grant_revoked" => match serde_json::from_str::<Value>(data) {
                Ok(v) => {
                    if let Some(grant_id) = v.get("grant_id").and_then(|g| g.as_str()) {
                        info!(grant_id = %grant_id, "grant revoked, sending ack");
                        self.local_grants.write().remove(grant_id);
                        self.remove_grant_crypto(grant_id);
                        self.remove_grant_policy(grant_id);
                        self.remove_grant_info(grant_id);
                        let rc = Arc::clone(&self.relay_client);
                        let gid = grant_id.to_string();
                        tokio::spawn(async move {
                            if let Err(e) = rc.revoke_ack(&gid).await {
                                warn!(error = %e, grant_id = %gid, "revoke_ack failed");
                            }
                        });
                    }
                }
                Err(e) => warn!(error = %e, "failed to parse grant_revoked"),
            },
            "ssh_connect" => match serde_json::from_str::<SshConnectEvent>(data) {
                Ok(event) => self.handle_ssh_connect(event).await,
                Err(e) => warn!(error = %e, "failed to parse ssh_connect"),
            },
            "ping" => {
                debug!("ping from relay");
            }
            "replaced" => {
                info!("SSE stream replaced by newer connection");
                *self.state.write() = WorkerState::Disconnected;
            }
            _ => {
                debug!(event = %event_name, "unknown SSE event");
            }
        }
    }

    pub(super) fn trigger_ssh_route_refresh(&self) {
        *self.state.write() = WorkerState::Reconnecting;
        self.reconnect_notify.notify_waiters();
    }

    pub(super) fn revoke_local_ssh_grants(&self, ssh_key_id: Option<&str>) {
        let mut revoked_grant_ids = Vec::new();
        self.local_grants.write().retain(|grant_id, grant| {
            if grant.auth_method != AuthMethod::SshPublickey {
                return true;
            }

            let keep = match ssh_key_id {
                Some(id) => grant.ssh_key_id.as_deref() != Some(id),
                None => false,
            };
            if !keep {
                revoked_grant_ids.push(grant_id.clone());
            }
            keep
        });
        for grant_id in revoked_grant_ids {
            self.remove_grant_crypto(&grant_id);
            self.remove_grant_policy(&grant_id);
            self.remove_grant_info(&grant_id);
        }
    }

    pub(super) async fn handle_grant_created(&self, data: Value) {
        let grant_info = match build_grant_info_from_grant_created(
            &data,
            &self.identity.instance_id,
            now_millis(),
        ) {
            Some(grant_info) => grant_info,
            None => {
                warn!("grant_created missing grant_id");
                return;
            }
        };
        let grant_id = grant_info.grant_id.clone();
        let mut grant_info = {
            let stored = self.grant_policy.read();
            apply_stored_grant_policy(grant_info, stored.get(&grant_id))
        };
        if grant_info.auth_method == AuthMethod::SshPublickey && grant_info.ssh_key_id.is_none() {
            if let Ok(Some(active_key)) = self.get_active_ssh_key() {
                if grant_info.ssh_key_fingerprint.as_deref()
                    == Some(active_key.ssh_key_fingerprint.as_str())
                {
                    grant_info.ssh_key_id = Some(active_key.id);
                }
            }
        }
        if let Some(existing) = self.local_grants.read().get(&grant_id) {
            preserve_existing_grant_runtime_state(&mut grant_info, existing);
        }
        if !has_usable_grant_crypto(&self.grant_crypto.read(), &grant_info) {
            // Race condition: the relay may send grant_created before
            // submit_grant_decision returns and approve_pairing stores local crypto.
            for _ in 0..10 {
                tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                if let Some(existing) = self.local_grants.read().get(&grant_id) {
                    preserve_existing_grant_runtime_state(&mut grant_info, existing);
                }
                {
                    let stored = self.grant_policy.read();
                    grant_info = apply_stored_grant_policy(grant_info, stored.get(&grant_id));
                }
                if has_usable_grant_crypto(&self.grant_crypto.read(), &grant_info) {
                    info!(grant_id = %grant_id, "grant crypto arrived after bounded wait; accepting grant");
                    let merged = {
                        let mut grants = self.local_grants.write();
                        if let Some(existing) = grants.get(&grant_id) {
                            preserve_existing_grant_runtime_state(&mut grant_info, existing);
                        }
                        grants.insert(grant_id.clone(), grant_info.clone());
                        grant_info
                    };
                    self.persist_grant_info(&grant_id, &merged);
                    return;
                }
            }
            if grant_info.auth_method == AuthMethod::SshPublickey {
                warn!(
                    grant_id = %grant_id,
                    "SSH grant_created is missing local encrypted transport context; keeping relay grant for ssh_connect reconciliation"
                );
                return;
            }
            warn!(
                grant_id = %grant_id,
                "grant_created is missing usable encrypted transport context locally; keeping relay grant"
            );
            return;
        }
        let merged = {
            let mut grants = self.local_grants.write();
            if let Some(existing) = grants.get(&grant_id) {
                preserve_existing_grant_runtime_state(&mut grant_info, existing);
            }
            grants.insert(grant_id.clone(), grant_info.clone());
            grant_info
        };
        self.persist_grant_info(&grant_id, &merged);
        info!(grant_id = %grant_id, "synchronized approved grant from relay");
    }
}
