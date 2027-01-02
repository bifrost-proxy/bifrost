use super::*;

impl RemoteInvokeWorker {
    pub fn get_active_ssh_key(&self) -> Result<Option<SshKeyRecord>> {
        Ok(self.ssh_key_store.get_active_key()?.map(|key| key.record))
    }

    pub fn ensure_active_ssh_file_access_policy(&self) -> Result<Option<SshKeyRecord>> {
        let Some(record) = self.get_active_ssh_key()? else {
            return Ok(None);
        };
        if !file_policy_has_ssh_grant(&record.ssh_key_fingerprint) {
            self.seed_ssh_file_access_grant(&record, None);
        } else if let Err(error) =
            file_policy_ensure_ssh_grant_full_ops(&record.ssh_key_fingerprint)
        {
            warn!(
                fingerprint = %record.ssh_key_fingerprint,
                error = %error,
                "failed to migrate SSH key file-access grant to current full-op set"
            );
        }
        Ok(Some(record))
    }

    pub fn ensure_active_ssh_default_policies(&self) -> Result<Option<SshKeyRecord>> {
        let record = self.ensure_active_ssh_file_access_policy()?;
        if record.is_some() {
            ensure_default_ssh_key_shell_policy()?;
        }
        Ok(record)
    }

    pub fn export_active_ssh_key(&self) -> Result<Option<SshKeyMaterial>> {
        self.ssh_key_store.export_active_key_material()
    }

    pub fn create_ssh_key(
        &self,
        label: String,
        grant_mode: GrantMode,
        seed_policy: Option<SshKeySeedPolicy>,
    ) -> Result<SshKeyMaterial> {
        self.revoke_local_ssh_grants(None);
        let result = self
            .ssh_key_store
            .create_or_replace_key(label, grant_mode)?;
        self.seed_ssh_file_access_grant(&result.record, seed_policy);
        ensure_default_ssh_key_shell_policy()?;
        self.trigger_ssh_route_refresh();
        Ok(result)
    }

    pub fn update_ssh_key(
        &self,
        label: Option<String>,
        grant_mode: Option<GrantMode>,
    ) -> Result<Option<SshKeyRecord>> {
        let updated = self.ssh_key_store.update_active_key(label, grant_mode)?;
        if updated.is_some() {
            self.trigger_ssh_route_refresh();
        }
        Ok(updated)
    }

    pub fn reset_ssh_key(&self) -> Result<Option<SshKeyMaterial>> {
        let Some(active_key) = self.get_active_ssh_key()? else {
            return Ok(None);
        };

        self.revoke_local_ssh_grants(Some(&active_key.id));
        let reset = self
            .ssh_key_store
            .create_or_replace_key(active_key.label, GrantMode::Permanent)?;
        // Reuse the operator's previous SSH file policy across rotation.
        // If the old key never had an explicit policy, seed the default.
        let moved = file_policy_rekey_ssh_grant(
            &active_key.ssh_key_fingerprint,
            &reset.record.ssh_key_fingerprint,
            Some(format!("ssh-key:{}", reset.record.label)),
        )
        .unwrap_or_else(|err| {
            warn!(
                error = %err,
                "failed to migrate SSH key file-access policy during reset"
            );
            false
        });
        if !moved {
            self.seed_ssh_file_access_grant(&reset.record, None);
        } else if let Err(error) =
            file_policy_ensure_ssh_grant_full_ops(&reset.record.ssh_key_fingerprint)
        {
            warn!(
                fingerprint = %reset.record.ssh_key_fingerprint,
                error = %error,
                "failed to migrate reset SSH key file-access policy to current full-op set"
            );
        }
        ensure_default_ssh_key_shell_policy()?;
        self.trigger_ssh_route_refresh();
        Ok(Some(reset))
    }

    /// Best-effort: write a `[[grant]]` entry into `file-access.toml` keyed
    /// by the SSH fingerprint so the SSH-key flow is "full permissions by
    /// default" (matches the absence of a pair-code scope dialog). Failure
    /// is logged but non-fatal: the key is still created and can still be
    /// used via the hardcoded read-only cwd fallback.
    pub(super) fn seed_ssh_file_access_grant(
        &self,
        record: &SshKeyRecord,
        policy: Option<SshKeySeedPolicy>,
    ) {
        let policy = policy.unwrap_or_default();
        let roots = policy.resolved_roots();
        let ops = if policy.ops.is_empty() {
            file_policy_full_ops()
        } else {
            policy.ops
        };
        let name = Some(format!("ssh-key:{}", record.label));
        if let Err(err) = file_policy_upsert_ssh_grant(
            &record.ssh_key_fingerprint,
            name,
            roots,
            ops,
            policy.allow_overwrite,
            policy.allow_recursive_delete,
        ) {
            warn!(
                fingerprint = %record.ssh_key_fingerprint,
                error = %err,
                "failed to seed SSH key file-access grant; falling back to manual config"
            );
        } else {
            info!(
                fingerprint = %record.ssh_key_fingerprint,
                "seeded SSH key file-access grant"
            );
        }
    }

    pub fn revoke_ssh_key(&self) -> Result<Option<SshKeyRecord>> {
        let revoked = self.ssh_key_store.revoke_active_key()?;
        if revoked.is_some() {
            self.revoke_local_ssh_grants(revoked.as_ref().map(|record| record.id.as_str()));
            self.trigger_ssh_route_refresh();
        }
        Ok(revoked)
    }

    pub async fn enter_discovery_mode(&self) -> Result<DiscoverySession> {
        let pair_code = generate_pair_code();
        let session_id = uuid::Uuid::new_v4().to_string();
        let now_ms = now_millis();
        let expires_at = now_ms + self.config.pair_code_ttl_secs * 1000;

        let req = PublishPairCodeRequest {
            client_instance_id: self.identity.instance_id.clone(),
            pair_code: pair_code.clone(),
            expires_at,
            ttl: Some(self.config.pair_code_ttl_secs),
            discovery_session_id: Some(session_id.clone()),
        };

        if let Err(e) = self.relay_client.publish_pair_code(&req).await {
            if is_relay_unauthorized(&e) {
                warn!("publish_pair_code unauthorized, re-registering with relay");
                self.register_with_relay().await?;
                self.relay_client.publish_pair_code(&req).await?;
            } else {
                return Err(e);
            }
        }

        let session = DiscoverySession {
            session_id,
            pair_code: pair_code.clone(),
            expires_at,
            created_at: now_ms,
        };

        self.remember_pair_code(&pair_code, now_ms);
        *self.discovery_session.write() = Some(session.clone());
        info!(
            session_id = %session.session_id,
            pair_code = %session.pair_code,
            "entered discovery mode"
        );
        Ok(session)
    }

    pub async fn exit_discovery_mode(&self) -> Result<()> {
        let session = self.discovery_session.read().clone();
        if let Some(s) = session {
            if let Err(e) = self
                .relay_client
                .close_discovery_session(&s.session_id)
                .await
            {
                if is_relay_unauthorized(&e) {
                    warn!("close_discovery_session unauthorized, re-registering with relay");
                    self.register_with_relay().await?;
                    self.relay_client
                        .close_discovery_session(&s.session_id)
                        .await?;
                } else {
                    return Err(e);
                }
            }
            *self.discovery_session.write() = None;
            info!(session_id = %s.session_id, "exited discovery mode");
        }
        Ok(())
    }

    pub async fn refresh_pair_code(&self) -> Result<Option<DiscoverySession>> {
        let current = self.discovery_session.read().clone();
        if current.is_none() {
            return Ok(None);
        }
        let old = current.unwrap();

        let pair_code = generate_pair_code();
        let now_ms = now_millis();
        let expires_at = now_ms + self.config.pair_code_ttl_secs * 1000;

        let req = PublishPairCodeRequest {
            client_instance_id: self.identity.instance_id.clone(),
            pair_code: pair_code.clone(),
            expires_at,
            ttl: Some(self.config.pair_code_ttl_secs),
            discovery_session_id: Some(old.session_id.clone()),
        };

        if let Err(e) = self.relay_client.publish_pair_code(&req).await {
            if is_relay_unauthorized(&e) {
                warn!("refresh publish_pair_code unauthorized, re-registering with relay");
                self.register_with_relay().await?;
                self.relay_client.publish_pair_code(&req).await?;
            } else {
                return Err(e);
            }
        }

        let session = DiscoverySession {
            session_id: old.session_id,
            pair_code: pair_code.clone(),
            expires_at,
            created_at: now_ms,
        };

        self.remember_pair_code(&pair_code, now_ms);
        *self.discovery_session.write() = Some(session.clone());
        info!(pair_code = %session.pair_code, "refreshed pair code");
        Ok(Some(session))
    }

    pub(super) fn pair_code_retention_window_ms(&self) -> u64 {
        EPHEMERAL_SIG_MAX_AGE_MS.max(self.config.pair_code_ttl_secs.saturating_mul(1000))
    }

    pub(super) fn remember_pair_code(&self, pair_code: &str, now_ms: u64) {
        let retention_ms = self.pair_code_retention_window_ms();
        let mut recent = self.recent_pair_codes.write();
        recent.retain(|(code, ts)| code != pair_code && now_ms.saturating_sub(*ts) <= retention_ms);
        recent.push((pair_code.to_string(), now_ms));
        if recent.len() > RECENT_PAIR_CODE_MAX_ENTRIES {
            let excess = recent.len() - RECENT_PAIR_CODE_MAX_ENTRIES;
            recent.drain(0..excess);
        }
    }

    pub(super) fn active_pair_code_binding_contexts(
        &self,
        snapshot: Option<&str>,
        now_ms: u64,
    ) -> Vec<String> {
        let retention_ms = self.pair_code_retention_window_ms();
        let mut seen = HashSet::new();
        let mut contexts = Vec::new();
        let mut push_code = |code: &str| {
            let trimmed = code.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                contexts.push(pair_code_binding_context(trimmed));
            }
        };
        if let Some(code) = snapshot {
            push_code(code);
        }
        if let Some(session) = self.discovery_session.read().as_ref() {
            push_code(&session.pair_code);
        }
        for (code, ts) in self.recent_pair_codes.read().iter() {
            if now_ms.saturating_sub(*ts) <= retention_ms {
                push_code(code);
            }
        }
        contexts
    }

    pub(super) fn sign_target_ephemeral_pub(
        &self,
        caller_long_term_fp: &str,
        caller_ephemeral_pub: &str,
        client_ephemeral_pub: &str,
        timestamp_ms: u64,
    ) -> Result<String> {
        let payload = build_target_ephemeral_signature_payload(
            &self.identity.instance_id,
            caller_long_term_fp,
            caller_ephemeral_pub,
            client_ephemeral_pub,
            timestamp_ms,
        );
        let sig_b64 = self
            .identity
            .sign_registration_payload(payload.as_bytes())?;
        Ok(encode_target_ephemeral_sig(timestamp_ms, &sig_b64))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn approve_pairing(
        &self,
        pairing_id: &str,
        grant_mode: GrantMode,
        requested_grant_scope: Option<GrantScope>,
        requested_file_access: Option<FileAccessScope>,
        requested_policy_binding: Option<Value>,
        requested_interactive_allowed: Option<bool>,
        requested_stdin_allowed: Option<bool>,
    ) -> Result<Value> {
        self.approve_pairing_with_automation(
            pairing_id,
            grant_mode,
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
    pub async fn approve_pairing_with_automation(
        &self,
        pairing_id: &str,
        grant_mode: GrantMode,
        requested_grant_scope: Option<GrantScope>,
        requested_file_access: Option<FileAccessScope>,
        requested_computer_use: Option<AutomationScope>,
        requested_browser_use: Option<AutomationScope>,
        requested_policy_binding: Option<Value>,
        requested_interactive_allowed: Option<bool>,
        requested_stdin_allowed: Option<bool>,
    ) -> Result<Value> {
        let found = {
            let pairings = self.pending_pairings.read();
            pairings.contains_key(pairing_id)
        };

        if !found {
            return Err(BifrostError::Network(format!(
                "pairing {} not found or expired",
                pairing_id
            )));
        }

        let caller_ephemeral_pub = {
            self.pending_pairings
                .read()
                .get(pairing_id)
                .and_then(|tp| tp.request.caller_ephemeral_pub.clone())
        }
        .ok_or_else(|| {
            BifrostError::Config(
                "pairing request is missing caller_ephemeral_pub required for encrypted remote commands"
                    .to_string(),
            )
        })?;
        // F-05 FAIL-CLOSED: pairing approval strictly requires BOTH a valid
        // caller long-term Ed25519 pubkey AND a context-bound v2 ephemeral
        // signature. Never fall back to an unauthenticated/unsigned handshake.
        let (top_caller_pubkey, info_caller_pubkey, caller_ephemeral_sig, pair_code_snapshot) = {
            self.pending_pairings
                .read()
                .get(pairing_id)
                .map(|tp| {
                    (
                        (!tp.request.caller_pubkey.trim().is_empty())
                            .then(|| tp.request.caller_pubkey.trim().to_string()),
                        tp.request
                            .caller_info
                            .caller_pubkey
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_string),
                        tp.caller_ephemeral_sig
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .or_else(|| tp.request.caller_info.caller_ephemeral_sig.clone()),
                        tp.pair_code_snapshot.clone(),
                    )
                })
                .unwrap_or_default()
        };
        if let (Some(top), Some(info)) =
            (top_caller_pubkey.as_deref(), info_caller_pubkey.as_deref())
        {
            if top != info {
                return Err(BifrostError::Config(
                    "pairing request has mismatched top-level and caller_info caller_pubkey; refusing tampered handshake"
                        .to_string(),
                ));
            }
        }
        let caller_long_term_pubkey =
            top_caller_pubkey.or(info_caller_pubkey).ok_or_else(|| {
                BifrostError::Config(
                    "pairing request is missing caller_pubkey; refusing unauthenticated handshake"
                        .to_string(),
                )
            })?;
        let caller_ephemeral_sig = caller_ephemeral_sig
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                BifrostError::Config(
                    "pairing request is missing caller_ephemeral_sig; refusing unauthenticated or downgraded handshake"
                        .to_string(),
                )
            })?;
        let now_auth = now_millis();
        let expected_contexts =
            self.active_pair_code_binding_contexts(pair_code_snapshot.as_deref(), now_auth);
        let verified_caller_fp = verify_caller_ephemeral_sig_v2_with_max_age(
            &caller_long_term_pubkey,
            &caller_ephemeral_pub,
            &caller_ephemeral_sig,
            &expected_contexts,
            now_auth,
            self.pair_code_retention_window_ms(),
        )?;
        let crypto_material = build_grant_crypto_material(
            &caller_ephemeral_pub,
            verified_caller_fp.clone(),
            String::new(),
        )?;
        let client_ephemeral_sig = self.sign_target_ephemeral_pub(
            &verified_caller_fp,
            &caller_ephemeral_pub,
            &crypto_material.client_ephemeral_pub,
            now_auth,
        )?;
        if shell_policy_binding_uses_default_ssh_key_policy(requested_policy_binding.as_ref()) {
            ensure_default_ssh_key_shell_policy()?;
        }
        let shell_grant = shell_grant_provision(
            requested_grant_scope,
            requested_file_access,
            requested_policy_binding,
            requested_interactive_allowed,
            requested_stdin_allowed,
        )
        .unwrap_or_else(|error| {
            warn!(error = %error, "load remote shell grant defaults failed, fallback to remote_query");
            let mut provision = default_query_grant_provision();
            provision.file_access = requested_file_access.unwrap_or_default();
            provision
        });

        let req = GrantDecisionRequest {
            pairing_id: pairing_id.to_string(),
            client_instance_id: self.identity.instance_id.clone(),
            decision: GrantDecision::Approve,
            grant_mode: Some(grant_mode),
            grant_scope: Some(shell_grant.grant_scope),
            file_access: Some(shell_grant.file_access),
            computer_use: requested_computer_use,
            browser_use: requested_browser_use,
            client_ephemeral_pub: Some(crypto_material.client_ephemeral_pub.clone()),
            client_long_term_pubkey: Some(self.identity.long_term_pubkey.clone()),
            client_ephemeral_sig: Some(client_ephemeral_sig),
        };

        let result = match self
            .relay_client
            .submit_grant_decision(pairing_id, &req)
            .await
        {
            Ok(result) => result,
            Err(error) if is_relay_stale_pairing_error(&error) => {
                self.pending_pairings.write().remove(pairing_id);
                return Err(pairing_not_found_or_expired_error(pairing_id));
            }
            Err(error) => return Err(error),
        };

        let (
            caller_fingerprint_from_pairing,
            caller_display_name_from_pairing,
            caller_label_from_pairing,
            caller_os_version_from_pairing,
            caller_arch_from_pairing,
        ) = self
            .pending_pairings
            .read()
            .get(pairing_id)
            .map(|tp| {
                (
                    tp.request.caller_info.fingerprint.clone(),
                    tp.request.caller_info.display_name.clone(),
                    tp.request.caller_info.label.clone(),
                    tp.request.caller_info.os_version.clone(),
                    tp.request.caller_info.arch.clone(),
                )
            })
            .unwrap_or_default();

        self.pending_pairings.write().remove(pairing_id);

        let now = now_millis();
        let grant_id = result
            .get("grant_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !grant_id.is_empty() {
            let caller_fingerprint = caller_pubkey_fingerprint_from_b64(&caller_long_term_pubkey)
                .unwrap_or(caller_fingerprint_from_pairing);
            let client_instance_id = self.identity.instance_id.clone();
            let local_expires_at = grant_mode_ttl_ms(grant_mode).map(|ttl| now.saturating_add(ttl));
            let relay_expires_at = result.get("expires_at").and_then(|v| v.as_u64());
            let expires_at = min_narrower_expires_at(local_expires_at, relay_expires_at);

            let caller_display_name = result
                .get("caller_display_name")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or(caller_display_name_from_pairing);
            let caller_label = result
                .get("caller_info")
                .and_then(|ci| ci.get("label"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or(caller_label_from_pairing);
            let caller_os_version = result
                .get("caller_info")
                .and_then(|ci| ci.get("os_version"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or(caller_os_version_from_pairing);
            let caller_arch = result
                .get("caller_info")
                .and_then(|ci| ci.get("arch"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or(caller_arch_from_pairing);
            let computer_use = requested_computer_use.unwrap_or(AutomationScope::None);
            let browser_use = requested_browser_use.unwrap_or(AutomationScope::None);
            let grant_info = GrantInfo {
                grant_id: grant_id.clone(),
                client_instance_id,
                caller_fingerprint,
                caller_display_name,
                label: caller_label,
                grant_mode,
                grant_scope: shell_grant.grant_scope,
                file_access: shell_grant.file_access,
                computer_use,
                browser_use,
                auth_method: AuthMethod::PairCode,
                status: GrantStatus::Active,
                first_authorized_at: now,
                last_command_at: None,
                expires_at,
                last_used_at: None,
                max_calls: if grant_mode == GrantMode::Once {
                    Some(1)
                } else {
                    None
                },
                remaining_calls: if grant_mode == GrantMode::Once {
                    Some(1)
                } else {
                    None
                },
                use_count: 0,
                ssh_key_id: None,
                ssh_key_fingerprint: None,
                caller_ephemeral_pub: Some(crypto_material.caller_ephemeral_pub.clone()),
                client_ephemeral_pub: Some(crypto_material.client_ephemeral_pub.clone()),
                policy_binding: shell_grant.policy_binding.clone(),
                shell_policy_set_version_snapshot: shell_grant.shell_policy_set_version_snapshot,
                interactive_allowed: shell_grant.interactive_allowed,
                stdin_allowed: shell_grant.stdin_allowed,
                os_version: caller_os_version,
                arch: caller_arch,
            };
            // Persist authoritative local grant info and policy BEFORE exposing
            // grant_crypto so any racing `grant_created` SSE event observes the
            // local source of truth and cannot elevate permissions or TTL.
            self.local_grants
                .write()
                .insert(grant_id.clone(), grant_info.clone());
            self.persist_grant_info(&grant_id, &grant_info);
            self.persist_grant_policy(
                &grant_id,
                &StoredGrantPolicy {
                    grant_scope: shell_grant.grant_scope,
                    file_access: shell_grant.file_access,
                    computer_use,
                    browser_use,
                    policy_binding: shell_grant.policy_binding.clone(),
                    shell_policy_set_version_snapshot: shell_grant
                        .shell_policy_set_version_snapshot,
                    interactive_allowed: shell_grant.interactive_allowed,
                    stdin_allowed: shell_grant.stdin_allowed,
                },
            );
            self.grant_crypto
                .write()
                .insert(grant_id.clone(), crypto_material.clone());
            self.persist_grant_crypto(&grant_id, &crypto_material);
            debug!(grant_id = %grant_id, "inserted grant into local_grants from approve_pairing");
        }

        if let Some(ds) = self.discovery_session.read().as_ref() {
            if ds.expires_at <= now_millis() {
                *self.discovery_session.write() = None;
            }
        }

        info!(pairing_id = %pairing_id, "approved pairing");
        Ok(result)
    }

    pub async fn reject_pairing(&self, pairing_id: &str) -> Result<Value> {
        let found = {
            let pairings = self.pending_pairings.read();
            pairings.contains_key(pairing_id)
        };

        if !found {
            return Err(BifrostError::Network(format!(
                "pairing {} not found or expired",
                pairing_id
            )));
        }

        let req = GrantDecisionRequest {
            pairing_id: pairing_id.to_string(),
            client_instance_id: self.identity.instance_id.clone(),
            decision: GrantDecision::Reject,
            grant_mode: None,
            grant_scope: None,
            file_access: None,
            computer_use: None,
            browser_use: None,
            client_ephemeral_pub: None,
            client_long_term_pubkey: None,
            client_ephemeral_sig: None,
        };

        let result = match self
            .relay_client
            .submit_grant_decision(pairing_id, &req)
            .await
        {
            Ok(result) => result,
            Err(error) if is_relay_stale_pairing_error(&error) => {
                self.pending_pairings.write().remove(pairing_id);
                return Err(pairing_not_found_or_expired_error(pairing_id));
            }
            Err(error) => return Err(error),
        };
        self.pending_pairings.write().remove(pairing_id);
        info!(pairing_id = %pairing_id, "rejected pairing");
        Ok(result)
    }

    pub(super) async fn handle_ssh_connect(&self, event: SshConnectEvent) {
        let result = self.build_ssh_connect_result(&event);
        if let Err(error) = self.relay_client.post_ssh_connect_result(&result).await {
            warn!(
                error = %error,
                connect_id = %event.connect_id,
                "failed to post ssh connect result"
            );
        }
    }

    pub(super) fn build_ssh_connect_rejected(
        connect_id: &str,
        reason: impl Into<String>,
    ) -> SshConnectResultRequest {
        SshConnectResultRequest {
            connect_id: connect_id.to_string(),
            status: SshConnectResultStatus::Rejected,
            grant_id: None,
            expires_at: None,
            reason: Some(reason.into()),
            caller_fingerprint: None,
            ssh_key_fingerprint: None,
            grant_mode: None,
            grant_scope: None,
            file_access: None,
            caller_ephemeral_pub: None,
            client_ephemeral_pub: None,
            client_long_term_pubkey: None,
            client_ephemeral_sig: None,
        }
    }

    pub(super) fn build_ssh_connect_result(
        &self,
        event: &SshConnectEvent,
    ) -> SshConnectResultRequest {
        // F-03: Never authorize based on `event.relay_verified` alone. Keep
        // `!event.relay_verified` as a fast reject, and ALWAYS verify the caller's
        // end-to-end SSH private key signature locally against our own ssh_key_store.
        if !event.relay_verified {
            return Self::build_ssh_connect_rejected(&event.connect_id, "relay_not_verified");
        }

        let active_key = match self.ssh_key_store.get_active_key() {
            Ok(Some(key)) => key,
            Ok(None) => {
                return Self::build_ssh_connect_rejected(&event.connect_id, "ssh_key_not_found");
            }
            Err(error) => {
                warn!(error = %error, "load active ssh key failed");
                return Self::build_ssh_connect_rejected(
                    &event.connect_id,
                    "ssh_key_store_unavailable",
                );
            }
        };

        if active_key.record.device_code != event.device_code {
            return Self::build_ssh_connect_rejected(&event.connect_id, "ssh_key_not_found");
        }

        if active_key.record.ssh_key_fingerprint != event.ssh_key_fingerprint {
            return Self::build_ssh_connect_rejected(
                &event.connect_id,
                "ssh_key_fingerprint_mismatch",
            );
        }

        let Some(caller_ephemeral_pub) = event
            .caller_ephemeral_pub
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        else {
            return Self::build_ssh_connect_rejected(
                &event.connect_id,
                "caller_ephemeral_pub is required for encrypted ssh remote commands",
            );
        };

        let top_caller_pubkey = event
            .caller_pubkey
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let info_caller_pubkey = event
            .caller_info
            .as_ref()
            .and_then(|info| info.caller_pubkey.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let (Some(top), Some(info)) = (top_caller_pubkey, info_caller_pubkey) {
            if top != info {
                warn!(
                    connect_id = %event.connect_id,
                    "SECURITY: rejecting ssh_connect with mismatched top-level and caller_info caller_pubkey"
                );
                return Self::build_ssh_connect_rejected(
                    &event.connect_id,
                    "caller_pubkey_mismatch",
                );
            }
        }
        let Some(caller_pubkey) = top_caller_pubkey.or(info_caller_pubkey) else {
            return Self::build_ssh_connect_rejected(
                &event.connect_id,
                "caller_pubkey_required_for_ssh_e2ee",
            );
        };

        let Some(ssh_auth_proof) = event.ssh_auth_proof.as_ref().or_else(|| {
            event
                .caller_info
                .as_ref()
                .and_then(|info| info.ssh_auth_proof.as_ref())
        }) else {
            warn!(
                connect_id = %event.connect_id,
                "SECURITY: rejecting ssh_connect without end-to-end ssh_auth_proof (relay_verified is not trusted)"
            );
            return Self::build_ssh_connect_rejected(&event.connect_id, "ssh_auth_proof_required");
        };

        let Some(caller_ephemeral_sig) = event
            .caller_ephemeral_sig
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                event
                    .caller_info
                    .as_ref()
                    .and_then(|info| info.caller_ephemeral_sig.as_deref())
                    .filter(|s| !s.trim().is_empty())
            })
        else {
            warn!(
                connect_id = %event.connect_id,
                "SECURITY: rejecting ssh_connect without caller_ephemeral_sig"
            );
            return Self::build_ssh_connect_rejected(
                &event.connect_id,
                "caller_ephemeral_sig_required",
            );
        };

        let now = now_millis();
        let replay_key = format!(
            "ssh:{}:{}",
            ssh_auth_proof.challenge_id, ssh_auth_proof.signature
        );
        if self.seen_ssh_proofs.lock().contains_fresh(&replay_key, now) {
            warn!(
                connect_id = %event.connect_id,
                "SECURITY: rejecting replayed ssh_auth_proof"
            );
            return Self::build_ssh_connect_rejected(&event.connect_id, "ssh_auth_proof_replayed");
        }

        if let Err(error) = verify_ssh_e2e_proof(
            &active_key.record.public_key_pem,
            &active_key.record.device_code,
            &active_key.record.ssh_key_fingerprint,
            caller_ephemeral_pub,
            caller_pubkey,
            ssh_auth_proof,
            now,
        ) {
            warn!(
                connect_id = %event.connect_id,
                error = %error,
                "SECURITY: end-to-end SSH signature verification failed on target"
            );
            return Self::build_ssh_connect_rejected(
                &event.connect_id,
                "ssh_e2e_signature_invalid",
            );
        }

        let ssh_context = ssh_device_binding_context(&active_key.record.device_code);
        let verified_caller_fp = match verify_caller_ephemeral_sig_v2(
            caller_pubkey,
            caller_ephemeral_pub,
            caller_ephemeral_sig,
            &[ssh_context],
            now,
        ) {
            Ok(fp) => fp,
            Err(error) => {
                warn!(
                    connect_id = %event.connect_id,
                    error = %error,
                    "SECURITY: caller_ephemeral_sig verification failed during ssh_connect"
                );
                return Self::build_ssh_connect_rejected(
                    &event.connect_id,
                    "caller_ephemeral_sig_invalid",
                );
            }
        };

        if let Err(error) = self.seen_ssh_proofs.lock().record_all(&[replay_key], now) {
            warn!(
                connect_id = %event.connect_id,
                error = %error,
                "SECURITY: failed to record ssh_auth_proof in replay cache"
            );
            return Self::build_ssh_connect_rejected(&event.connect_id, "ssh_auth_proof_replayed");
        }

        let crypto_material = match build_grant_crypto_material(
            caller_ephemeral_pub,
            verified_caller_fp.clone(),
            active_key.record.ssh_key_fingerprint.clone(),
        ) {
            Ok(material) => material,
            Err(error) => {
                warn!(error = %error, "build ssh connect encrypted transport failed");
                return Self::build_ssh_connect_rejected(
                    &event.connect_id,
                    "invalid_caller_ephemeral_pub",
                );
            }
        };

        let client_ephemeral_sig = match self.sign_target_ephemeral_pub(
            &verified_caller_fp,
            caller_ephemeral_pub,
            &crypto_material.client_ephemeral_pub,
            now,
        ) {
            Ok(sig) => sig,
            Err(error) => {
                warn!(error = %error, "sign target client_ephemeral_pub for ssh_connect failed");
                return Self::build_ssh_connect_rejected(
                    &event.connect_id,
                    "target_identity_sign_failed",
                );
            }
        };

        let grant_id = uuid::Uuid::new_v4().to_string();
        let grant_mode = GrantMode::Permanent;
        let expires_at = None;
        let caller_fingerprint = caller_pubkey_fingerprint_from_b64(caller_pubkey)
            .unwrap_or_else(|| active_key.record.ssh_key_fingerprint.clone());
        if let Err(error) = ensure_default_ssh_key_shell_policy() {
            warn!(error = %error, "seed default SSH-key shell policy failed before ssh connect");
        }
        let shell_grant = shell_grant_provision(
            Some(GrantScope::RemoteShellInteractive),
            Some(FileAccessScope::ReadWrite),
            Some(json!({
                "mode": "selected",
                "policy_ids": [DEFAULT_SSH_KEY_SHELL_POLICY_ID],
            })),
            Some(true),
            Some(true),
        )
        .unwrap_or_else(|error| {
            warn!(error = %error, "load remote shell grant defaults failed for ssh connect, fallback to remote_query");
            default_query_grant_provision()
        });

        let grant_info = GrantInfo {
            grant_id: grant_id.clone(),
            client_instance_id: self.identity.instance_id.clone(),
            caller_fingerprint: caller_fingerprint.clone(),
            caller_display_name: event
                .caller_info
                .as_ref()
                .and_then(|info| info.display_name.clone().or_else(|| info.hostname.clone())),
            label: event
                .caller_info
                .as_ref()
                .and_then(|info| info.label.clone()),
            grant_mode,
            grant_scope: shell_grant.grant_scope,
            file_access: shell_grant.file_access,
            computer_use: AutomationScope::None,
            browser_use: AutomationScope::None,
            auth_method: AuthMethod::SshPublickey,
            status: GrantStatus::Active,
            first_authorized_at: now,
            last_command_at: None,
            expires_at,
            last_used_at: Some(now),
            max_calls: None,
            remaining_calls: None,
            use_count: 0,
            ssh_key_id: Some(active_key.record.id.clone()),
            ssh_key_fingerprint: Some(active_key.record.ssh_key_fingerprint.clone()),
            caller_ephemeral_pub: Some(crypto_material.caller_ephemeral_pub.clone()),
            client_ephemeral_pub: Some(crypto_material.client_ephemeral_pub.clone()),
            policy_binding: shell_grant.policy_binding.clone(),
            shell_policy_set_version_snapshot: shell_grant.shell_policy_set_version_snapshot,
            interactive_allowed: shell_grant.interactive_allowed,
            stdin_allowed: shell_grant.stdin_allowed,
            os_version: event
                .caller_info
                .as_ref()
                .and_then(|info| info.os_version.clone()),
            arch: event
                .caller_info
                .as_ref()
                .and_then(|info| info.arch.clone()),
        };
        self.local_grants
            .write()
            .insert(grant_id.clone(), grant_info);
        if let Some(inserted) = self.local_grants.read().get(&grant_id).cloned() {
            self.persist_grant_info(&grant_id, &inserted);
        }
        self.persist_grant_policy(
            &grant_id,
            &StoredGrantPolicy {
                grant_scope: shell_grant.grant_scope,
                file_access: shell_grant.file_access,
                computer_use: AutomationScope::None,
                browser_use: AutomationScope::None,
                policy_binding: shell_grant.policy_binding.clone(),
                shell_policy_set_version_snapshot: shell_grant.shell_policy_set_version_snapshot,
                interactive_allowed: shell_grant.interactive_allowed,
                stdin_allowed: shell_grant.stdin_allowed,
            },
        );
        self.grant_crypto
            .write()
            .insert(grant_id.clone(), crypto_material.clone());
        self.persist_grant_crypto(&grant_id, &crypto_material);

        let sanitized_caller_info = event.caller_info.as_ref().map(|info| {
            let mut clean = info.clone();
            clean.ssh_auth_proof = None;
            clean.caller_ephemeral_sig = None;
            clean
        });
        if let Err(error) = self
            .ssh_key_store
            .mark_used(&event.device_code, sanitized_caller_info.as_ref())
        {
            warn!(error = %error, "update ssh key usage info failed");
        }

        SshConnectResultRequest {
            connect_id: event.connect_id.clone(),
            status: SshConnectResultStatus::Approved,
            grant_id: Some(grant_id),
            expires_at,
            reason: None,
            caller_fingerprint: Some(caller_fingerprint),
            ssh_key_fingerprint: Some(active_key.record.ssh_key_fingerprint),
            grant_mode: Some(grant_mode),
            grant_scope: Some(shell_grant.grant_scope),
            file_access: Some(shell_grant.file_access),
            caller_ephemeral_pub: Some(crypto_material.caller_ephemeral_pub),
            client_ephemeral_pub: Some(crypto_material.client_ephemeral_pub),
            client_long_term_pubkey: Some(self.identity.long_term_pubkey.clone()),
            client_ephemeral_sig: Some(client_ephemeral_sig),
        }
    }

    pub(super) async fn handle_pairing_request(&self, data: Value) {
        let pairing_id = match data.get("pairing_id").and_then(|v| v.as_str()) {
            Some(id) => id.to_string(),
            None => {
                warn!("pairing_request missing pairing_id");
                return;
            }
        };

        let caller_info = if let Some(ci) = data.get("caller_info") {
            serde_json::from_value(ci.clone()).unwrap_or_default()
        } else {
            CallerInfo {
                fingerprint: data
                    .get("caller_fingerprint")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                caller_pubkey: data
                    .get("caller_pubkey")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                display_name: data
                    .get("caller_display_name")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                user_agent: data
                    .get("user_agent")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                source_ip: data
                    .get("source_ip")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                platform: data
                    .get("platform")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                hostname: data
                    .get("hostname")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                username: data
                    .get("username")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                label: data
                    .get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                os_version: data
                    .get("os_version")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                arch: data
                    .get("arch")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                caller_ephemeral_sig: data
                    .get("caller_ephemeral_sig")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                ssh_auth_proof: None,
            }
        };

        let command_summary_val = data.get("command_summary").cloned().unwrap_or(Value::Null);
        let command_val = data.get("command").cloned().unwrap_or(Value::Null);
        let caller_pubkey = data
            .get("caller_pubkey")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let caller_ephemeral_pub = data
            .get("caller_ephemeral_pub")
            .and_then(|v| v.as_str())
            .map(|value| value.to_string());
        let client_ephemeral_pub = data
            .get("client_ephemeral_pub")
            .and_then(|v| v.as_str())
            .map(|value| value.to_string());

        let command_summary = serde_json::from_value(command_summary_val).unwrap_or_default();
        let command = serde_json::from_value(command_val).unwrap_or_default();

        let request = PairingRequest {
            pairing_id: pairing_id.clone(),
            caller_info,
            command_summary,
            command,
            caller_pubkey,
            expires_at: data
                .get("expires_at")
                .and_then(parse_relay_timestamp_millis),
            client_ephemeral_pub,
            caller_ephemeral_pub,
        };

        info!(
            pairing_id = %pairing_id,
            "received pairing request, awaiting user decision"
        );

        let pair_code_snapshot = self
            .discovery_session
            .read()
            .as_ref()
            .map(|ds| ds.pair_code.clone());
        let timestamped = TimestampedPairing {
            request,
            received_at: now_millis(),
            caller_ephemeral_sig: data
                .get("caller_ephemeral_sig")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            pair_code_snapshot,
        };
        self.pending_pairings
            .write()
            .insert(pairing_id, timestamped);
    }
}
