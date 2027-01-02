use super::*;

impl RemoteInvokeWorker {
    pub(super) async fn handle_call_open(&self, data: Value) {
        debug!(
            call_id = data.get("call_id").and_then(|v| v.as_str()).unwrap_or(""),
            grant_id = data.get("grant_id").and_then(|v| v.as_str()).unwrap_or(""),
            command_kind = data
                .get("command_kind")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
            "handle_call_open received"
        );
        let call_id = match data.get("call_id").and_then(|v| v.as_str()) {
            Some(id) => id.to_string(),
            None => {
                warn!("call_open missing call_id");
                return;
            }
        };
        let grant_id = data
            .get("grant_id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if grant_id.is_empty() {
            warn!(
                call_id = %call_id,
                "SECURITY: call_open rejected — empty grant_id"
            );
            self.send_call_exit(
                &call_id,
                -2,
                Some("empty grant_id".to_string()),
                None,
                None,
                0,
            )
            .await;
            return;
        }

        let command_kind = data
            .get("command_kind")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default();

        // F-01 / F-07: Reject duplicate or in-flight outer call_id before
        // touching grant state so a malicious relay cannot force nonce reuse.
        let now_open = now_millis();
        if self.active_calls.read().contains_key(&call_id)
            || self
                .seen_open_calls
                .lock()
                .contains_fresh(&format!("cid:{call_id}"), now_open)
        {
            warn!(
                call_id = %call_id,
                grant_id = %grant_id,
                "SECURITY: rejecting replayed or duplicate call_id in call_open"
            );
            self.send_call_exit(
                &call_id,
                -2,
                Some("replayed call_id rejected".to_string()),
                None,
                None,
                0,
            )
            .await;
            return;
        }

        // F-09: Target local grant store is the ONLY source of truth. Never
        // recover or synthesize a grant from relay-supplied call_open fields.
        if !self.local_grants.read().contains_key(&grant_id) {
            self.restore_persisted_grants_for_current_relay();
        }
        if !self.local_grants.read().contains_key(&grant_id) {
            warn!(
                call_id = %call_id,
                grant_id = %grant_id,
                "SECURITY: call_open rejected — grant_id not present in local authoritative store"
            );
            self.send_call_exit(
                &call_id,
                -2,
                Some(format!(
                    "grant {} not found locally; re-authorization required",
                    grant_id
                )),
                None,
                None,
                0,
            )
            .await;
            return;
        }

        let grant_reject_reason: Option<String> = {
            let now = now_millis();
            let mut grants = self.local_grants.write();
            let result = validate_grant_for_call(&mut grants, &grant_id, now);
            // In isolated mode the main-process broker performs and persists
            // the authoritative consume transaction. Keep the local mutation
            // so this worker rejects a second one-shot call, but do not publish
            // Consumed before the in-flight call reaches the broker.
            if result.is_none() && !self.broker_client_configured() {
                if let Some(grant) = grants.get(&grant_id) {
                    self.persist_grant_info(&grant_id, grant);
                }
            }
            result
        };

        if let Some(reason) = grant_reject_reason {
            warn!(
                call_id = %call_id,
                grant_id = %grant_id,
                reason = %reason,
                "SECURITY: call_open rejected — {}", reason
            );
            self.send_call_exit(&call_id, -2, Some(reason), None, None, 0)
                .await;
            return;
        }

        info!(
            call_id = %call_id,
            grant_id = %grant_id,
            "grant validated for call_open"
        );

        let active_ssh_key_for_repair = self.get_active_ssh_key().ok().flatten();
        let mut repaired_grant_info: Option<GrantInfo> = None;
        let (grant_scope, file_access, computer_use, browser_use, caller_fp, ssh_fp) = {
            let mut grants = self.local_grants.write();
            grants
                .get_mut(&grant_id)
                .map(|grant| {
                    if repair_legacy_ssh_grant_identity(grant, active_ssh_key_for_repair.as_ref()) {
                        repaired_grant_info = Some(grant.clone());
                    }
                    (
                        grant.grant_scope,
                        grant.file_access,
                        grant.computer_use,
                        grant.browser_use,
                        Some(grant.caller_fingerprint.clone()),
                        grant.ssh_key_fingerprint.clone(),
                    )
                })
                .unwrap_or_default()
        };
        if let Some(repaired) = repaired_grant_info {
            if let Err(error) = self.ensure_active_ssh_file_access_policy() {
                warn!(
                    error = %error,
                    grant_id = %grant_id,
                    "repaired legacy SSH grant identity but failed to restore default file policy"
                );
            }
            self.persist_grant_info(&grant_id, &repaired);
        }

        if data.get("command").is_some() {
            warn!(
                call_id = %call_id,
                grant_id = %grant_id,
                "legacy plaintext command payload is no longer accepted"
            );
            self.send_call_exit(
                &call_id,
                -2,
                Some("plaintext command payload is no longer supported".to_string()),
                None,
                None,
                0,
            )
            .await;
            return;
        }

        if data.get("command_encrypted").is_none() {
            warn!(call_id = %call_id, "call_open missing command_encrypted field");
            self.send_call_exit(
                &call_id,
                -1,
                Some("missing command_encrypted field in call_open".to_string()),
                None,
                None,
                0,
            )
            .await;
            return;
        }

        if !scope_allows_command_with_automation(
            grant_scope,
            file_access,
            computer_use,
            browser_use,
            command_kind,
        ) {
            let reason = format!(
                "grant scope {:?} / file_access {:?} / computer_use {:?} / browser_use {:?} does not allow command kind {:?}",
                grant_scope, file_access, computer_use, browser_use, command_kind
            );
            warn!(
                call_id = %call_id,
                grant_id = %grant_id,
                %reason,
                "SECURITY: call_open rejected due to grant scope mismatch"
            );
            self.send_call_exit(&call_id, -2, Some(reason), None, None, 0)
                .await;
            return;
        }

        let encrypted_payload: EncryptedPayload = match data
            .get("command_encrypted")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
        {
            Some(payload) => payload,
            None => {
                self.send_call_exit(
                    &call_id,
                    -1,
                    Some("invalid command_encrypted payload in call_open".to_string()),
                    None,
                    None,
                    0,
                )
                .await;
                return;
            }
        };

        let decrypted_open = match self.decrypt_call_command(
            &grant_id,
            &call_id,
            command_kind,
            &encrypted_payload,
        ) {
            Ok(decrypted) => decrypted,
            Err(error) => {
                worker_undecodable(&call_id, &grant_id, command_kind);
                self.send_call_exit(&call_id, -2, Some(error.to_string()), None, None, 0)
                    .await;
                return;
            }
        };
        let mut command = decrypted_open.command;
        let caller_call_nonce = decrypted_open.caller_call_nonce;

        let grant_crypto = match self.get_grant_crypto(&grant_id) {
            Some(crypto) => crypto,
            None => {
                self.send_call_exit(
                    &call_id,
                    -2,
                    Some(
                        "missing grant shared secret for encrypted remote command stream; reconnect is required"
                            .to_string(),
                    ),
                    None,
                    None,
                    0,
                )
                .await;
                return;
            }
        };

        if command.kind != command_kind {
            let reason = format!(
                "decrypted command kind {:?} does not match transport kind {:?}",
                command.kind, command_kind
            );
            warn!(call_id = %call_id, grant_id = %grant_id, %reason, "SECURITY: command kind mismatch");
            self.send_encrypted_call_exit(
                &grant_crypto,
                &call_id,
                &caller_call_nonce,
                -2,
                Some(reason),
                0,
            )
            .await;
            return;
        }
        command.grant_id = Some(grant_id.clone());
        command.caller_fingerprint = caller_fp.clone();
        command.ssh_fingerprint = ssh_fp.clone();
        command.file_access = file_access;
        command.computer_use = computer_use;
        command.browser_use = browser_use;

        if let Some(query) = &command.query {
            if command_kind == CommandKind::QueryReadonly
                && query.capability() == bifrost_command::CommandCapability::Mutating
            {
                let reason = format!(
                    "query '{}' requires a mutating transport kind, but caller declared query.readonly",
                    query.command_id()
                );
                warn!(call_id = %call_id, grant_id = %grant_id, %reason, "SECURITY: mutating query kind mismatch");
                self.send_encrypted_call_exit(
                    &grant_crypto,
                    &call_id,
                    &caller_call_nonce,
                    -2,
                    Some(reason),
                    0,
                )
                .await;
                return;
            }
        }

        if !query_scope_allows(&command, grant_scope, file_access) {
            worker_policy_denied(&call_id, &grant_id, command_kind);
            self.send_encrypted_call_exit(
                &grant_crypto,
                &call_id,
                &caller_call_nonce,
                -2,
                Some("operation requires separate local authorization".into()),
                0,
            )
            .await;
            return;
        }
        if let Some(reason) = resolve_shell_command_policy_for_grant(
            &mut command,
            &self.local_grants,
            &grant_id,
            &self.executor,
        ) {
            worker_policy_denied(&call_id, &grant_id, command_kind);
            self.send_encrypted_call_exit(
                &grant_crypto,
                &call_id,
                &caller_call_nonce,
                -2,
                Some(reason),
                0,
            )
            .await;
            return;
        }

        let command_summary_for_call =
            build_call_command_summary(data.get("command_summary"), &command, command_kind);

        let (caller_fingerprint, caller_display_name) = {
            let grants = self.local_grants.read();
            grants
                .get(&grant_id)
                .map(|g| (g.caller_fingerprint.clone(), g.caller_display_name.clone()))
                .unwrap_or_default()
        };

        log_call_open_execution(&call_id, &grant_id, &command);

        // P0-2: enforce `max_active_calls`. Each in-flight call spawns a task
        // that holds a 64 MiB session ring plus per-stream buffers and a child
        // process; without a ceiling a misbehaving (or buggy) agent can open an
        // unbounded number of concurrent calls and exhaust the client host's
        // memory. Reject over-limit opens up front with a stable, programmatic
        // signal so callers can back off and retry.
        let max_active = self.config.max_active_calls as usize;
        if max_active > 0 {
            let active_now = self.active_calls.read().len();
            if active_now >= max_active {
                warn!(
                    call_id = %call_id,
                    grant_id = %grant_id,
                    active = active_now,
                    max_active_calls = max_active,
                    "rejecting call_open: max_active_calls exceeded"
                );
                self.send_encrypted_call_exit(
                    &grant_crypto,
                    &call_id,
                    &caller_call_nonce,
                    -2,
                    Some(format!(
                        "[remote.max_active_calls_exceeded] client is at its concurrency limit \
                         ({active_now}/{max_active} active calls); retry after an in-flight call \
                         finishes"
                    )),
                    0,
                )
                .await;
                return;
            }
        }

        let call_started_at = now_millis();
        let active_call = Arc::new(ActiveCallControl::new(
            grant_id.clone(),
            caller_call_nonce.clone(),
            call_started_at,
        ));
        let accepts_stdin = command_accepts_stdin(&command);
        let has_early_stdin = self.early_call_frames.read().contains_key(&call_id);
        if has_early_stdin && !accepts_stdin {
            self.early_call_frames.write().remove(&call_id);
            self.send_encrypted_call_exit(
                &grant_crypto,
                &call_id,
                &caller_call_nonce,
                -2,
                Some(
                    "[remote.stdin_not_allowed] caller sent stdin for a command that does not accept stdin"
                        .to_string(),
                ),
                0,
            )
            .await;
            return;
        }
        let stdin_rx = accepts_stdin.then(|| active_call.prepare_stdin_channel());
        self.active_calls
            .write()
            .insert(call_id.clone(), Arc::clone(&active_call));
        if accepts_stdin {
            if let Err(error) = self.flush_early_call_frames(&call_id, &active_call).await {
                self.active_calls.write().remove(&call_id);
                let message = format!("[remote.stdin_early_buffer_rejected] {error}");
                warn!(call_id = %call_id, error = %error, "rejecting call_open after early stdin buffering failed");
                self.send_encrypted_call_exit(
                    &grant_crypto,
                    &call_id,
                    &caller_call_nonce,
                    -2,
                    Some(message),
                    0,
                )
                .await;
                return;
            }
        }

        let mut call_info = CallInfo {
            call_id: call_id.clone(),
            grant_id: grant_id.clone(),
            pairing_id: None,
            client_instance_id: self.identity.instance_id.clone(),
            caller_fingerprint,
            auth_method: self
                .local_grants
                .read()
                .get(&grant_id)
                .map(|grant| grant.auth_method)
                .unwrap_or(AuthMethod::PairCode),
            command_kind,
            status: CallStatus::Streaming,
            command_summary: command_summary_for_call,
            command: RemoteCommand {
                kind: command.kind,
                command: command.command.clone(),
                args_json: command.args_json.clone(),
                query: command.query.clone(),
                policy_id: command.policy_id.clone(),
                exec_mode: command.exec_mode,
                argv: command.argv.clone(),
                shell: command.shell.clone(),
                command_text: command.command_text.clone(),
                cwd: command.cwd.clone(),
                env: command.env.clone(),
                stdin_mode: command.stdin_mode,
                timeout_ms: command.timeout_ms,
                login: command.login,
                pty: command.pty.clone(),
                output_mode: command.output_mode,
                stream_mode: None,
                grant_id: None,
                caller_fingerprint: None,
                ssh_fingerprint: None,
                file_access: Default::default(),
                computer_use: Default::default(),
                browser_use: Default::default(),
            },
            source_ip: None,
            caller_display_name,
            payload_digest: None,
            stdout_digest: None,
            stderr_digest: None,
            exit_code: None,
            started_at: call_started_at,
            ended_at: None,
            duration_ms: None,
            bytes_in: None,
            bytes_out: None,
            ssh_key_id: self
                .local_grants
                .read()
                .get(&grant_id)
                .and_then(|grant| grant.ssh_key_id.clone()),
            ssh_key_fingerprint: self
                .local_grants
                .read()
                .get(&grant_id)
                .and_then(|grant| grant.ssh_key_fingerprint.clone()),
            policy_id: command.policy_id.clone(),
            exec_mode: command.exec_mode,
            output_mode: command.output_mode,
            pty_enabled: command.pty.as_ref().map(|pty| pty.enabled),
        };
        sanitize_call_for_history(&mut call_info);
        active_call.set_call_info(call_info.clone());
        self.persist_call_history_entry(&call_info);

        let executor = Arc::clone(&self.executor);
        let relay_client = Arc::clone(&self.relay_client);
        let instance_id = self.identity.instance_id.clone();
        let active_calls = Arc::clone(&self.active_calls);
        let active_call_for_task = Arc::clone(&active_call);
        let call_history_store = Arc::clone(&self.call_history_store);
        let call_history_relay_url = self.relay_client.base_url();
        let call_history_client_instance_id = self.identity.instance_id.clone();
        let call_history_max_records = self.config.max_records as usize;
        let call_history_retention_days = self.config.retention_days;
        let cid = call_id.clone();
        let command_kind_for_stream = command.kind;
        let call_nonce_for_task = caller_call_nonce.clone();

        let task = tokio::spawn(async move {
            if active_call_for_task.is_cancelled() {
                info!(call_id = %cid, "skip execution because call was cancelled before start");
                active_calls.write().remove(&cid);
                return;
            }

            let start = std::time::Instant::now();
            let delivery_mode = command.stream_mode.unwrap_or(FrameDeliveryMode::Dual);
            let emit_legacy_frame = matches!(
                delivery_mode,
                FrameDeliveryMode::Dual | FrameDeliveryMode::FrameOnly
            );
            let emit_stream_frame = matches!(
                delivery_mode,
                FrameDeliveryMode::Dual | FrameDeliveryMode::StreamOnly
            );
            let upload_concurrency = frame_upload_concurrency(delivery_mode);
            let upload_semaphore = Arc::new(tokio::sync::Semaphore::new(upload_concurrency));
            let upload_tasks = Arc::new(tokio::sync::Mutex::new(
                tokio::task::JoinSet::<Result<()>>::new(),
            ));

            let mut next_seq = 1u64;
            // PR B: track absolute stdout byte offset so encrypted stream_frame
            // emission carries the real head.
            let mut next_stdout_offset: u64 = 0;
            // F-08: track exact emitted frame count and rolling SHA-256 over the
            // UTF-8 chunks encrypted into `/frame` so caller can verify strict
            // ordering and completeness against `exit_encrypted`.
            let mut emitted_stdout_hasher = ring::digest::Context::new(&SHA256);
            let mut emitted_stream_hasher = ring::digest::Context::new(&SHA256);
            // PR #4c-2: register a session in the global ring so tee/resume can work.
            let _session_registered = session_ring::register_session_str(&cid);

            let exec_result = Box::pin(executor.execute_with_stdout_sink(
                &command,
                stdin_rx,
                |chunk| {
                    let relay_client = Arc::clone(&relay_client);
                    let cid = cid.clone();
                    let call_nonce = call_nonce_for_task.clone();
                    let instance_id = instance_id.clone();
                    let grant_crypto = grant_crypto.clone();
                    let upload_semaphore = Arc::clone(&upload_semaphore);
                    let upload_tasks = Arc::clone(&upload_tasks);
                    let seq = next_seq;
                    next_seq += 1;
                    let offset_for_stream = next_stdout_offset;
                    next_stdout_offset = next_stdout_offset.saturating_add(chunk.len() as u64);
                    // PR #4c-2: mirror stdout bytes into the session ring in arrival order.
                    session_ring::tee_stdout_str(&cid, &chunk);
                    let chunk_utf8 = if emit_legacy_frame {
                        let utf8 = String::from_utf8_lossy(&chunk).into_owned();
                        emitted_stdout_hasher.update(utf8.as_bytes());
                        Some(utf8)
                    } else {
                        None
                    };
                    if emit_stream_frame {
                        emitted_stream_hasher.update(&chunk);
                    }

                    Box::pin(async move {
                        let upload_fut = async move {
                            let emit_ctx = FrameEmitContext {
                                relay_client: &relay_client,
                                grant_crypto: &grant_crypto,
                                call_id: &cid,
                                call_nonce: &call_nonce,
                                instance_id: &instance_id,
                            };
                            match delivery_mode {
                                FrameDeliveryMode::FrameOnly => {
                                    Self::post_encrypted_legacy_frame(
                                        &emit_ctx,
                                        seq,
                                        chunk_utf8.unwrap_or_default(),
                                    )
                                    .await
                                }
                                FrameDeliveryMode::StreamOnly => {
                                    Self::post_encrypted_stream_frame(
                                        &emit_ctx,
                                        seq,
                                        offset_for_stream,
                                        &chunk,
                                    )
                                    .await
                                }
                                FrameDeliveryMode::Dual => {
                                    let legacy_fut = Self::post_encrypted_legacy_frame(
                                        &emit_ctx,
                                        seq,
                                        chunk_utf8.unwrap_or_default(),
                                    );
                                    let stream_fut = Self::post_encrypted_stream_frame(
                                        &emit_ctx,
                                        seq,
                                        offset_for_stream,
                                        &chunk,
                                    );
                                    let (legacy_result, stream_result) =
                                        tokio::join!(legacy_fut, stream_fut);
                                    if let Err(err) = stream_result {
                                        tracing::debug!(
                                            call_id = %cid,
                                            ?err,
                                            "parallel encrypted stream_frame emit failed"
                                        );
                                    }
                                    legacy_result
                                }
                            }
                        };

                        if upload_concurrency <= 1 {
                            return upload_fut.await;
                        }
                        drain_completed_frame_uploads(&upload_tasks).await?;
                        let permit = upload_semaphore.acquire_owned().await.map_err(|_| {
                            BifrostError::Network("frame upload semaphore closed".to_string())
                        })?;
                        upload_tasks.lock().await.spawn(async move {
                            let _permit = permit;
                            upload_fut.await
                        });
                        Ok(())
                    })
                        as std::pin::Pin<Box<dyn std::future::Future<Output = Result<()>> + Send>>
                },
            ))
            .await;

            let result = match exec_result {
                Ok(response) => match finish_frame_uploads(&upload_tasks).await {
                    Ok(()) => Ok(response),
                    Err(err) => Err(err),
                },
                Err(err) => {
                    upload_tasks.lock().await.abort_all();
                    Err(err)
                }
            };
            let duration_ms = start.elapsed().as_millis() as u64;
            let total_frames = if emit_legacy_frame {
                next_seq.saturating_sub(1)
            } else {
                0
            };
            let emitted_stream_sha256: String = emitted_stream_hasher
                .finish()
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let emitted_stdout_sha256: String = if emit_legacy_frame {
                emitted_stdout_hasher
                    .finish()
                    .as_ref()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect()
            } else {
                emitted_stream_sha256.clone()
            };

            match result {
                Ok(response) => {
                    // PR #4c-2: finalize the session ring for successful exit.
                    session_ring::finalize_session_str(
                        &cid,
                        crate::session_ring::SessionStatus::Done {
                            exit_code: response.exit_code,
                        },
                    );
                    if active_call_for_task.is_cancelled() {
                        info!(call_id = %cid, "skip completion update because call was cancelled");
                        active_calls.write().remove(&cid);
                        return;
                    }
                    let stderr_sha256 = response
                        .stderr_sha256_full
                        .clone()
                        .or_else(|| response.stderr.as_deref().map(|s| sha256_hex(s.as_bytes())));
                    let exit_encrypted = match Self::encrypt_call_exit(
                        &grant_crypto,
                        &cid,
                        &call_nonce_for_task,
                        response.exit_code,
                        Some(duration_ms),
                        response.stderr.clone(),
                        total_frames,
                        emitted_stdout_sha256.clone(),
                        stderr_sha256,
                    ) {
                        Ok(payload) => Some(payload),
                        Err(error) => {
                            // PR #4c-2: finalize the session ring for failure.
                            session_ring::finalize_session_str(
                                &cid,
                                crate::session_ring::SessionStatus::Failed {
                                    code: error.to_string(),
                                },
                            );
                            error!(
                                error = %error,
                                call_id = %cid,
                                "failed to encrypt call exit payload"
                            );
                            None
                        }
                    };
                    // F-02: never leak plaintext stderr or stdout/stderr digests on the
                    // outer relay request; all authoritative result fields travel inside
                    // `exit_encrypted`.
                    let exit_req = ClientCallExitRequest {
                        call_id: cid.clone(),
                        client_instance_id: instance_id.clone(),
                        exit_code: response.exit_code,
                        duration_ms: Some(duration_ms),
                        stderr: None,
                        stdout_digest: None,
                        stderr_digest: None,
                        bytes_in: Some(0),
                        bytes_out: Some(next_stdout_offset),
                        exit_encrypted,
                    };

                    let exit_fut = async {
                        if let Err(e) = relay_client.post_call_exit(&cid, &exit_req).await {
                            error!(error = %e, call_id = %cid, "failed to post call exit");
                        }
                    };
                    if emit_stream_frame {
                        let done_frame = stream_emit::build_done_frame(
                            response.exit_code,
                            next_stdout_offset,
                            response.stderr_total_bytes.unwrap_or(0),
                            emitted_stream_sha256,
                            response
                                .stderr_sha256_full
                                .clone()
                                .unwrap_or_else(|| sha256_hex(b"")),
                            duration_ms,
                            None,
                            None,
                        );
                        let done_req = Self::encrypt_call_stream_done(
                            &grant_crypto,
                            &cid,
                            &call_nonce_for_task,
                            &done_frame,
                        )
                        .ok()
                        .and_then(|done_env| serde_json::to_string(&done_env).ok())
                        .map(|frame_json| ClientCallStreamFrameRequest {
                            call_id: cid.clone(),
                            client_instance_id: instance_id.clone(),
                            frame_json,
                        });
                        let done_fut = async {
                            if let Some(stream_req) = done_req {
                                let _ = relay_client
                                    .post_call_stream_frame(&cid, &stream_req)
                                    .await
                                    .inspect_err(|error| {
                                        debug!(
                                            call_id = %cid,
                                            ?error,
                                            "failed to post encrypted terminal stream_frame"
                                        );
                                    });
                            }
                        };
                        done_fut.await;
                        exit_fut.await;
                    } else {
                        exit_fut.await;
                    }

                    info!(
                        call_id = %cid,
                        exit_code = response.exit_code,
                        duration_ms = duration_ms,
                        "remote command execution completed"
                    );
                    if let Some(updated_call) =
                        active_call_for_task.update_call_result(CallResult {
                            status: if response.exit_code == 0 {
                                CallStatus::Completed
                            } else {
                                CallStatus::Failed
                            },
                            exit_code: response.exit_code,
                            duration_ms,
                            bytes_out: Some(next_stdout_offset),
                            stdout_digest: Some(emitted_stdout_sha256),
                            stderr_digest: response.stderr_digest.clone(),
                        })
                    {
                        persist_call_history_entry(
                            &call_history_store,
                            &call_history_relay_url,
                            &call_history_client_instance_id,
                            &updated_call,
                            call_history_max_records,
                            call_history_retention_days,
                        );
                    }
                }
                Err(e) => {
                    if active_call_for_task.is_cancelled() {
                        info!(call_id = %cid, "skip failure update because call was cancelled");
                        active_calls.write().remove(&cid);
                        return;
                    }
                    worker_failed(&cid, command_kind_for_stream, duration_ms);
                    session_ring::finalize_session_str(
                        &cid,
                        crate::session_ring::SessionStatus::Failed {
                            code: e.to_string(),
                        },
                    );
                    let stderr = e.to_string();
                    let stderr_sha = sha256_hex(stderr.as_bytes());
                    let exit_encrypted = match Self::encrypt_call_exit(
                        &grant_crypto,
                        &cid,
                        &call_nonce_for_task,
                        -1,
                        Some(duration_ms),
                        Some(stderr.clone()),
                        total_frames,
                        emitted_stdout_sha256,
                        Some(stderr_sha),
                    ) {
                        Ok(payload) => Some(payload),
                        Err(error) => {
                            error!(
                                error = %error,
                                call_id = %cid,
                                "failed to encrypt error exit payload"
                            );
                            None
                        }
                    };

                    let exit_req = ClientCallExitRequest {
                        call_id: cid.clone(),
                        client_instance_id: instance_id,
                        exit_code: -1,
                        duration_ms: Some(duration_ms),
                        stderr: None,
                        stdout_digest: None,
                        stderr_digest: None,
                        bytes_in: Some(0),
                        bytes_out: Some(next_stdout_offset),
                        exit_encrypted,
                    };

                    if let Err(e2) = relay_client.post_call_exit(&cid, &exit_req).await {
                        error!(error = %e2, call_id = %cid, "failed to post error call exit");
                    }
                    if let Some(updated_call) =
                        active_call_for_task.update_call_result(CallResult {
                            status: CallStatus::Failed,
                            exit_code: -1,
                            duration_ms,
                            bytes_out: None,
                            stdout_digest: None,
                            stderr_digest: None,
                        })
                    {
                        persist_call_history_entry(
                            &call_history_store,
                            &call_history_relay_url,
                            &call_history_client_instance_id,
                            &updated_call,
                            call_history_max_records,
                            call_history_retention_days,
                        );
                    }
                }
            }

            active_calls.write().remove(&cid);
        });
        *active_call.task.lock() = Some(task);
    }
}
