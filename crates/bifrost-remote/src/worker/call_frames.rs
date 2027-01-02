use super::*;

impl RemoteInvokeWorker {
    pub(super) async fn handle_call_frame(&self, data: Value) {
        let call_id = data
            .get("call_id")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let envelope_json = data
            .get("envelope_json")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if call_id.is_empty() || envelope_json.is_empty() {
            warn!("call_frame missing call_id or envelope_json");
            return;
        }

        let envelope = match serde_json::from_str::<EncryptedEnvelope>(envelope_json) {
            Ok(envelope) => envelope,
            Err(error) => {
                warn!(call_id = %call_id, error = %error, "failed to parse caller input frame envelope");
                return;
            }
        };
        if envelope.direction != FrameDirection::CallerToClient {
            warn!(call_id = %call_id, direction = ?envelope.direction, "rejecting call_frame with invalid direction");
            return;
        }

        let Some(active_call) = self.active_calls.read().get(&call_id).cloned() else {
            self.buffer_early_call_frame(call_id, envelope);
            return;
        };

        self.forward_call_frame_to_active_call(&call_id, &active_call, envelope)
            .await;
    }

    pub(super) fn buffer_early_call_frame(&self, call_id: String, envelope: EncryptedEnvelope) {
        let now = now_millis();
        let buffered_bytes = serde_json::to_vec(&envelope)
            .map(|encoded| encoded.len())
            .unwrap_or(usize::MAX);
        let mut frames_by_call = self.early_call_frames.write();
        for pending in frames_by_call.values_mut() {
            if pending.rejected_reason.is_none()
                && pending.frames.first().is_some_and(|frame| {
                    now.saturating_sub(frame.received_at) > EARLY_CALL_FRAME_TTL_MS
                })
            {
                pending.frames.clear();
                pending.buffered_bytes = 0;
                pending.rejected_reason =
                    Some("early stdin frames expired before call_open registration".to_string());
                pending.last_updated_at = now;
            }
        }
        frames_by_call.retain(|_, pending| {
            now.saturating_sub(pending.last_updated_at) <= EARLY_CALL_FRAME_REJECTION_TTL_MS
        });
        let global_buffered_bytes = frames_by_call
            .values()
            .map(|pending| pending.buffered_bytes)
            .sum::<usize>();
        if self.early_call_frame_saturated_until.load(Ordering::SeqCst) >= now {
            if let Some(pending) = frames_by_call.get_mut(&call_id) {
                pending.frames.clear();
                pending.buffered_bytes = 0;
                pending.rejected_reason =
                    Some("global early stdin buffer was saturated; retry the call".to_string());
                pending.last_updated_at = now;
            }
            warn!(call_id = %call_id, "rejecting early call_frame while global buffer circuit breaker is active");
            return;
        }
        if !frames_by_call.contains_key(&call_id)
            && frames_by_call.len() >= MAX_EARLY_CALL_FRAME_CALLS
        {
            self.early_call_frame_saturated_until.store(
                now.saturating_add(EARLY_CALL_FRAME_REJECTION_TTL_MS),
                Ordering::SeqCst,
            );
            warn!(
                call_id = %call_id,
                "activating early call_frame circuit breaker because pending call map is full"
            );
            return;
        }
        let pending = frames_by_call.entry(call_id.clone()).or_default();
        pending.last_updated_at = now;
        if pending.rejected_reason.is_some() {
            return;
        }
        if pending.frames.len() >= MAX_EARLY_CALL_FRAMES_PER_CALL
            || buffered_bytes > MAX_EARLY_CALL_FRAME_BYTES_PER_CALL
            || pending.buffered_bytes.saturating_add(buffered_bytes)
                > MAX_EARLY_CALL_FRAME_BYTES_PER_CALL
        {
            pending.frames.clear();
            pending.buffered_bytes = 0;
            pending.rejected_reason = Some(format!(
                "early stdin exceeded per-call limit ({MAX_EARLY_CALL_FRAMES_PER_CALL} frames / {MAX_EARLY_CALL_FRAME_BYTES_PER_CALL} bytes)"
            ));
            warn!(
                call_id = %call_id,
                "rejecting early call_frame sequence because per-call byte limit was exceeded"
            );
            return;
        }
        if global_buffered_bytes.saturating_add(buffered_bytes) > MAX_EARLY_CALL_FRAME_BYTES_GLOBAL
        {
            pending.frames.clear();
            pending.buffered_bytes = 0;
            pending.rejected_reason = Some(format!(
                "early stdin exceeded global byte limit ({MAX_EARLY_CALL_FRAME_BYTES_GLOBAL} bytes)"
            ));
            self.early_call_frame_saturated_until.store(
                now.saturating_add(EARLY_CALL_FRAME_REJECTION_TTL_MS),
                Ordering::SeqCst,
            );
            warn!(call_id = %call_id, "activating early call_frame circuit breaker because global byte limit was exceeded");
            return;
        }
        pending.frames.push(PendingCallFrame {
            envelope,
            received_at: now,
        });
        pending.buffered_bytes = pending.buffered_bytes.saturating_add(buffered_bytes);
        debug!(
            call_id = %call_id,
            pending_frames = pending.frames.len(),
            pending_bytes = pending.buffered_bytes,
            "buffered early call_frame until call_open creates active call"
        );
    }

    pub(super) async fn flush_early_call_frames(
        &self,
        call_id: &str,
        active_call: &Arc<ActiveCallControl>,
    ) -> Result<()> {
        let now = now_millis();
        let pending = self.early_call_frames.write().remove(call_id);
        if pending.is_none() && self.early_call_frame_saturated_until.load(Ordering::SeqCst) >= now
        {
            return Err(BifrostError::Config(
                "global early stdin buffer was saturated; retry the call".to_string(),
            ));
        }
        let Some(pending) = pending else {
            return Ok(());
        };
        if let Some(reason) = pending.rejected_reason {
            return Err(BifrostError::Config(reason));
        }
        for frame in pending.frames {
            if now.saturating_sub(frame.received_at) > EARLY_CALL_FRAME_TTL_MS {
                return Err(BifrostError::Config(
                    "early stdin frames expired before call_open registration".to_string(),
                ));
            }
            self.forward_call_frame_to_active_call(call_id, active_call, frame.envelope)
                .await;
        }
        Ok(())
    }

    pub(super) async fn forward_call_frame_to_active_call(
        &self,
        call_id: &str,
        active_call: &Arc<ActiveCallControl>,
        envelope: EncryptedEnvelope,
    ) {
        let Some(grant_crypto) = self.get_grant_crypto(&active_call.grant_id) else {
            warn!(call_id = %call_id, grant_id = %active_call.grant_id, "missing grant crypto for call_frame");
            return;
        };

        let subkey = match derive_call_subkey_v3(
            &grant_crypto.shared_secret,
            call_id,
            &active_call.caller_call_nonce,
            &grant_crypto.caller_ephemeral_pub,
            &grant_crypto.client_ephemeral_pub,
            &grant_crypto.caller_long_term_fp,
            &grant_crypto.peer_binding_fp,
            CallSubkeyPurpose::CallerToClientStdin,
        ) {
            Ok(key) => key,
            Err(error) => {
                warn!(call_id = %call_id, error = %error, "failed to derive v3 call_frame stdin subkey");
                return;
            }
        };
        let payload = EncryptedPayload {
            version: envelope.version,
            nonce: envelope.nonce,
            ciphertext: envelope.ciphertext,
            tag: envelope.tag,
            aad: envelope.aad,
        };
        let expected_aad = build_call_frame_aad_v3(
            call_id,
            envelope.seq,
            FrameDirection::CallerToClient,
            "stdin",
        );
        let frame = match decrypt_call_payload_v3::<CallerInputFramePayload>(
            &payload,
            &subkey,
            &expected_aad,
        ) {
            Ok(frame) => frame,
            Err(error) => {
                warn!(call_id = %call_id, seq = envelope.seq, error = %error, "failed to authenticate/decrypt v3 caller input frame");
                return;
            }
        };
        let bytes = if !frame.data_b64.is_empty() {
            match base64::engine::general_purpose::STANDARD.decode(frame.data_b64.as_bytes()) {
                Ok(bytes) => bytes,
                Err(error) => {
                    warn!(call_id = %call_id, error = %error, "failed to decode caller input frame data_b64");
                    return;
                }
            }
        } else {
            frame.data.unwrap_or_default().into_bytes()
        };
        let ready_chunks = match active_call.push_inbound_stdin(envelope.seq, bytes) {
            Ok(chunks) => chunks,
            Err(error) => {
                warn!(
                    call_id = %call_id,
                    seq = envelope.seq,
                    error = %error,
                    "rejecting replayed or out-of-order caller input frame"
                );
                return;
            }
        };
        for chunk in ready_chunks {
            if chunk.is_empty() {
                continue;
            }
            if let Err(error) = active_call.send_stdin(chunk).await {
                warn!(call_id = %call_id, error = %error, "failed to forward call_frame stdin");
            }
        }
    }

    pub(super) fn decrypt_call_command(
        &self,
        grant_id: &str,
        call_id: &str,
        command_kind: CommandKind,
        payload: &EncryptedPayload,
    ) -> Result<crate::types::DecryptedOpenCallV3> {
        let crypto = self.get_grant_crypto(grant_id).ok_or_else(|| {
            BifrostError::Config(
                "missing grant shared secret for encrypted remote command; reconnect is required"
                    .to_string(),
            )
        })?;

        let now = now_millis();
        // Fast replay pre-check before AEAD open.
        let raw_nonce_key = format!("nonce:{grant_id}:{}", payload.nonce.trim());
        let call_id_key = format!("cid:{call_id}");
        {
            let mut cache = self.seen_open_calls.lock();
            if cache.contains_fresh(&call_id_key, now) || cache.contains_fresh(&raw_nonce_key, now)
            {
                return Err(BifrostError::Config(
                    "replayed encrypted open_call command rejected".to_string(),
                ));
            }
        }

        let mut decrypted = decrypt_open_call_command_v3(
            payload,
            &crypto.shared_secret,
            &crypto.caller_ephemeral_pub,
            &crypto.client_ephemeral_pub,
            &self.identity.instance_id,
            command_kind,
            &crypto.caller_long_term_fp,
            &crypto.peer_binding_fp,
            now,
        )?;
        let canonical_nonce_b64 =
            base64::engine::general_purpose::STANDARD.encode(decrypted.nonce_bytes);
        let canonical_nonce_key = format!("nonce:{grant_id}:{canonical_nonce_b64}");
        let caller_nonce_key = format!("cnonce:{grant_id}:{}", decrypted.caller_call_nonce);
        // Record in replay cache ONLY after AEAD authentication succeeds so
        // unauthenticated packets cannot pollute the cache. Using canonical
        // base64 of the decoded 12-byte nonce blocks non-canonical encoding bypasses.
        self.seen_open_calls
            .lock()
            .record_all(&[call_id_key, canonical_nonce_key, caller_nonce_key], now)?;

        if decrypted.command.command.is_empty() {
            decrypted.command.command = decrypted.command.kind.as_str().to_string();
        }
        Ok(decrypted)
    }

    pub(super) fn encrypt_call_frame(
        crypto: &GrantCryptoMaterial,
        call_id: &str,
        caller_call_nonce: &str,
        seq: u64,
        chunk: String,
    ) -> Result<EncryptedEnvelope> {
        let subkey = derive_call_subkey_v3(
            &crypto.shared_secret,
            call_id,
            caller_call_nonce,
            &crypto.caller_ephemeral_pub,
            &crypto.client_ephemeral_pub,
            &crypto.caller_long_term_fp,
            &crypto.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStdout,
        )?;
        let aad = build_call_frame_aad_v3(call_id, seq, FrameDirection::ClientToCaller, "stdout");
        let payload =
            encrypt_call_payload_v3(&serde_json::json!({ "chunk": chunk }), &subkey, &aad)?;

        Ok(EncryptedEnvelope {
            version: payload.version,
            call_id: call_id.to_string(),
            seq,
            direction: FrameDirection::ClientToCaller,
            nonce: payload.nonce,
            ciphertext: payload.ciphertext,
            tag: payload.tag,
            aad: payload.aad,
        })
    }

    pub(super) async fn post_encrypted_legacy_frame(
        ctx: &FrameEmitContext<'_>,
        seq: u64,
        chunk_utf8: String,
    ) -> Result<()> {
        let envelope = Self::encrypt_call_frame(
            ctx.grant_crypto,
            ctx.call_id,
            ctx.call_nonce,
            seq,
            chunk_utf8,
        )?;
        let envelope_json = serde_json::to_string(&envelope).unwrap_or_default();
        let frame_req = ClientCallFrameRequest {
            call_id: ctx.call_id.to_string(),
            client_instance_id: ctx.instance_id.to_string(),
            envelope_json,
        };
        ctx.relay_client
            .post_call_frame(ctx.call_id, &frame_req)
            .await
    }

    pub(super) async fn post_encrypted_stream_frame(
        ctx: &FrameEmitContext<'_>,
        seq: u64,
        offset: u64,
        chunk: &[u8],
    ) -> Result<()> {
        // F-02: /stream-frame MUST be AEAD-encrypted under the dedicated
        // ClientToCallerStreamFrame v3 subkey — never transmit plaintext stdout.
        let stream_frame = stream_emit::build_stdout_frame(seq, offset, chunk);
        let env = Self::encrypt_call_stream_frame(
            ctx.grant_crypto,
            ctx.call_id,
            ctx.call_nonce,
            seq,
            &stream_frame,
        )?;
        let frame_json = serde_json::to_string(&env)
            .map_err(|e| BifrostError::Config(format!("serialize encrypted stream frame: {e}")))?;
        let stream_req = ClientCallStreamFrameRequest {
            call_id: ctx.call_id.to_string(),
            client_instance_id: ctx.instance_id.to_string(),
            frame_json,
        };
        ctx.relay_client
            .post_call_stream_frame(ctx.call_id, &stream_req)
            .await
    }

    pub(super) fn encrypt_call_stream_frame(
        crypto: &GrantCryptoMaterial,
        call_id: &str,
        caller_call_nonce: &str,
        seq: u64,
        frame: &StreamFrame,
    ) -> Result<EncryptedEnvelope> {
        let subkey = derive_call_subkey_v3(
            &crypto.shared_secret,
            call_id,
            caller_call_nonce,
            &crypto.caller_ephemeral_pub,
            &crypto.client_ephemeral_pub,
            &crypto.caller_long_term_fp,
            &crypto.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStreamFrame,
        )?;
        let aad =
            build_call_frame_aad_v3(call_id, seq, FrameDirection::ClientToCaller, "stream_frame");
        let payload = encrypt_call_payload_v3(frame, &subkey, &aad)?;
        Ok(EncryptedEnvelope {
            version: payload.version,
            call_id: call_id.to_string(),
            seq,
            direction: FrameDirection::ClientToCaller,
            nonce: payload.nonce,
            ciphertext: payload.ciphertext,
            tag: payload.tag,
            aad: payload.aad,
        })
    }

    pub(super) fn encrypt_call_stream_done(
        crypto: &GrantCryptoMaterial,
        call_id: &str,
        caller_call_nonce: &str,
        done_frame: &StreamFrame,
    ) -> Result<EncryptedEnvelope> {
        let subkey = derive_call_subkey_v3(
            &crypto.shared_secret,
            call_id,
            caller_call_nonce,
            &crypto.caller_ephemeral_pub,
            &crypto.client_ephemeral_pub,
            &crypto.caller_long_term_fp,
            &crypto.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerStreamFrame,
        )?;
        let aad =
            build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "stream_done");
        let payload = encrypt_call_payload_v3(done_frame, &subkey, &aad)?;
        Ok(EncryptedEnvelope {
            version: payload.version,
            call_id: call_id.to_string(),
            seq: 0,
            direction: FrameDirection::ClientToCaller,
            nonce: payload.nonce,
            ciphertext: payload.ciphertext,
            tag: payload.tag,
            aad: payload.aad,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn encrypt_call_exit(
        crypto: &GrantCryptoMaterial,
        call_id: &str,
        caller_call_nonce: &str,
        exit_code: i32,
        duration_ms: Option<u64>,
        stderr: Option<String>,
        total_frames: u64,
        stdout_sha256: String,
        stderr_sha256: Option<String>,
    ) -> Result<EncryptedPayload> {
        let subkey = derive_call_subkey_v3(
            &crypto.shared_secret,
            call_id,
            caller_call_nonce,
            &crypto.caller_ephemeral_pub,
            &crypto.client_ephemeral_pub,
            &crypto.caller_long_term_fp,
            &crypto.peer_binding_fp,
            CallSubkeyPurpose::ClientToCallerExit,
        )?;
        let aad = build_call_frame_aad_v3(call_id, 0, FrameDirection::ClientToCaller, "exit");
        encrypt_call_payload_v3(
            &serde_json::json!({
                "exit_code": exit_code,
                "duration_ms": duration_ms,
                "stderr": stderr,
                "total_frames": total_frames,
                "stdout_sha256": stdout_sha256,
                "stderr_sha256": stderr_sha256,
                "stdout_digest": stdout_sha256,
                "stderr_digest": stderr_sha256,
            }),
            &subkey,
            &aad,
        )
    }

    pub(super) async fn send_encrypted_call_exit(
        &self,
        crypto: &GrantCryptoMaterial,
        call_id: &str,
        caller_call_nonce: &str,
        exit_code: i32,
        stderr: Option<String>,
        duration_ms: u64,
    ) {
        let stderr_sha256 = stderr.as_deref().map(|s| sha256_hex(s.as_bytes()));
        let exit_encrypted = Self::encrypt_call_exit(
            crypto,
            call_id,
            caller_call_nonce,
            exit_code,
            Some(duration_ms),
            stderr,
            0,
            sha256_hex(b""),
            stderr_sha256,
        )
        .ok();
        let req = ClientCallExitRequest {
            call_id: call_id.to_string(),
            client_instance_id: self.identity.instance_id.clone(),
            exit_code,
            duration_ms: Some(duration_ms),
            stderr: None,
            stdout_digest: None,
            stderr_digest: None,
            bytes_in: Some(0),
            bytes_out: Some(0),
            exit_encrypted,
        };
        if let Err(e) = self.relay_client.post_call_exit(call_id, &req).await {
            error!(error = %e, call_id = %call_id, "failed to send encrypted call exit");
        }
    }

    pub(super) async fn send_call_exit(
        &self,
        call_id: &str,
        exit_code: i32,
        stderr: Option<String>,
        stdout_digest: Option<String>,
        stderr_digest: Option<String>,
        duration_ms: u64,
    ) {
        let req = ClientCallExitRequest {
            call_id: call_id.to_string(),
            client_instance_id: self.identity.instance_id.clone(),
            exit_code,
            duration_ms: Some(duration_ms),
            stderr,
            stdout_digest,
            stderr_digest,
            bytes_in: Some(0),
            bytes_out: Some(0),
            exit_encrypted: None,
        };

        if let Err(e) = self.relay_client.post_call_exit(call_id, &req).await {
            error!(error = %e, call_id = %call_id, "failed to send call exit");
        }
    }

    pub(super) async fn sleep_with_shutdown_check(&self, delay_ms: u64) {
        let sleep_fut = tokio::time::sleep(Duration::from_millis(delay_ms));
        tokio::pin!(sleep_fut);

        tokio::select! {
            _ = &mut sleep_fut => {}
            _ = self.reconnect_notify.notified() => {
                info!("reconnect signal received, waking up immediately");
            }
        }
    }

    pub(super) fn persist_call_history_entry(&self, call: &CallInfo) {
        persist_call_history_entry(
            &self.call_history_store,
            &self.relay_client.base_url(),
            &self.identity.instance_id,
            call,
            self.config.max_records as usize,
            self.config.retention_days,
        );
    }

    pub(super) fn apply_cancelled_call(&self, call_id: &str) {
        let active_call = self.active_calls.write().remove(call_id);
        if let Some(active_call) = active_call {
            active_call.mark_cancelled();
            active_call.abort_task();
            let duration_ms = now_millis().saturating_sub(active_call.started_at);
            if let Some(updated_call) = active_call.mark_call_cancelled(duration_ms) {
                self.persist_call_history_entry(&updated_call);
            }
            info!(
                call_id = %call_id,
                grant_id = %active_call.grant_id,
                "remote call marked cancelled"
            );
        } else {
            match self.get_call(call_id) {
                Some(mut call) => {
                    call.status = CallStatus::Cancelled;
                    call.exit_code = Some(130);
                    call.duration_ms = Some(now_millis().saturating_sub(call.started_at));
                    call.ended_at = Some(now_millis());
                    self.persist_call_history_entry(&call);
                }
                None => {
                    debug!(call_id = %call_id, "cancel reconcile received before call history existed");
                }
            }
        }
    }
}
