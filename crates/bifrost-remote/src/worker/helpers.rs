use super::*;

pub(super) fn generate_pair_code() -> String {
    let mut rng = rand::rng();
    let code: u32 = rng.random_range(0..10u32.pow(PAIR_CODE_DIGITS));
    format!("{:0>width$}", code, width = PAIR_CODE_DIGITS as usize)
}

pub(super) fn pairing_request_is_alive(
    pairing: &TimestampedPairing,
    now: u64,
    ttl_ms: u64,
) -> bool {
    match pairing.request.expires_at {
        Some(expires_at) if expires_at > 0 => now < expires_at,
        _ => now.saturating_sub(pairing.received_at) < ttl_ms,
    }
}

pub(super) fn parse_relay_timestamp_millis(value: &Value) -> Option<u64> {
    if let Some(ms) = value.as_u64() {
        return Some(ms);
    }
    let timestamp = value.as_str()?;
    let parsed = DateTime::parse_from_rfc3339(timestamp).ok()?;
    Some(parsed.with_timezone(&Utc).timestamp_millis().max(0) as u64)
}

pub(super) struct CallResult {
    pub(super) status: CallStatus,
    pub(super) exit_code: i32,
    pub(super) duration_ms: u64,
    pub(super) bytes_out: Option<u64>,
    pub(super) stdout_digest: Option<String>,
    pub(super) stderr_digest: Option<String>,
}

#[cfg(test)]
pub(super) fn update_call_in_history(
    history: &RwLock<VecDeque<CallInfo>>,
    call_id: &str,
    result: CallResult,
) -> bool {
    let mut h = history.write();
    if let Some(call) = h.iter_mut().rev().find(|c| c.call_id == call_id) {
        if !should_apply_call_result(call.status, result.status) {
            return false;
        }
        call.status = result.status;
        call.exit_code = Some(result.exit_code);
        call.duration_ms = Some(result.duration_ms);
        call.ended_at = Some(now_millis());
        call.bytes_out = result.bytes_out;
        call.stdout_digest = result.stdout_digest;
        call.stderr_digest = result.stderr_digest;
        return true;
    }
    false
}

pub(super) fn persist_call_history_entry(
    store: &CallHistoryStore,
    relay_url: &str,
    client_instance_id: &str,
    call: &CallInfo,
    max_records: usize,
    retention_days: u32,
) {
    if let Err(error) = store.upsert(
        relay_url,
        client_instance_id,
        call,
        max_records,
        retention_days,
    ) {
        warn!(error = %error, call_id = %call.call_id, "persist remote invoke call history failed");
    }
}

pub(super) fn build_call_command_summary(
    summary_value: Option<&Value>,
    command: &RemoteCommand,
    command_kind: CommandKind,
) -> CommandSummary {
    let mut summary: CommandSummary = summary_value
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default();

    let preview = summary.command_preview.trim();
    let fallback = command.summary_label().trim();
    if preview.is_empty() || (preview == command_kind.as_str() && !fallback.is_empty()) {
        summary.command_preview = if fallback.is_empty() {
            command_kind.as_str().to_string()
        } else {
            fallback.to_string()
        };
    }

    let has_masked_args = summary
        .masked_args_json
        .as_deref()
        .map(str::trim)
        .is_some_and(|value| !value.is_empty());
    if !has_masked_args {
        summary.masked_args_json = command.summary_args_json();
    }

    summary
}

#[cfg(test)]
pub(super) fn find_call_started_at(
    history: &RwLock<VecDeque<CallInfo>>,
    call_id: &str,
) -> Option<u64> {
    history
        .read()
        .iter()
        .rev()
        .find(|c| c.call_id == call_id)
        .map(|c| c.started_at)
}

pub(super) fn parse_call_status_from_relay(call: &Value) -> Option<CallStatus> {
    call.get("status")
        .and_then(|status| status.as_str())
        .and_then(|status| serde_json::from_value(Value::String(status.to_string())).ok())
}

pub(super) fn should_apply_call_result(current: CallStatus, next: CallStatus) -> bool {
    if current == CallStatus::Cancelled && next != CallStatus::Cancelled {
        return false;
    }

    if matches!(
        current,
        CallStatus::Completed | CallStatus::Failed | CallStatus::Timeout
    ) && next == CallStatus::Cancelled
    {
        return false;
    }

    true
}

pub(super) fn is_relay_unauthorized(err: &BifrostError) -> bool {
    matches!(err, BifrostError::Network(msg) if msg.contains("unauthorized"))
}

pub(super) fn is_relay_stale_pairing_error(err: &BifrostError) -> bool {
    matches!(
        err,
        BifrostError::Network(msg)
            if msg.contains("pairing_expired")
                || msg.contains("pairing_not_found")
                || msg.contains("pairing_not_pending")
                || msg.contains("not found or expired")
    )
}

pub(super) fn pairing_not_found_or_expired_error(pairing_id: &str) -> BifrostError {
    BifrostError::Network(format!("pairing {} not found or expired", pairing_id))
}

pub(super) fn is_grant_info_dead(info: &GrantInfo, now_ms: u64) -> bool {
    if matches!(
        info.status,
        GrantStatus::Expired | GrantStatus::Consumed | GrantStatus::Removed | GrantStatus::Revoked
    ) {
        return true;
    }
    if let Some(expires_at) = info.expires_at {
        if expires_at > 0 && expires_at < now_ms {
            return true;
        }
    }
    false
}

pub(super) fn grant_activity_at(info: &GrantInfo) -> u64 {
    [
        Some(info.first_authorized_at),
        info.last_used_at,
        info.last_command_at,
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(info.first_authorized_at)
}

pub(super) fn is_grant_info_stale(info: &GrantInfo, now_ms: u64) -> bool {
    now_ms.saturating_sub(grant_activity_at(info)) > STALE_GRANT_RETENTION_MS
}

pub(super) fn should_purge_relay_orphan_grant(info: &GrantInfo, now_ms: u64) -> bool {
    !(info.auth_method == AuthMethod::SshPublickey
        && info.status == GrantStatus::Active
        && now_ms.saturating_sub(info.first_authorized_at) <= RECENT_SSH_GRANT_RECONCILE_GRACE_MS)
}

pub(super) fn validate_grant_for_call(
    grants: &mut HashMap<String, GrantInfo>,
    grant_id: &str,
    now: u64,
) -> Option<String> {
    match grants.get_mut(grant_id) {
        None => Some("grant not found in local_grants".to_string()),
        Some(grant) => {
            if is_grant_info_dead(grant, now) {
                Some(format!(
                    "grant is dead (status={:?}, expires_at={:?})",
                    grant.status, grant.expires_at
                ))
            } else if grant.status != GrantStatus::Active {
                Some(format!("grant status is {:?}, not Active", grant.status))
            } else if let Some(remaining) = grant.remaining_calls {
                if remaining == 0 {
                    grant.status = GrantStatus::Consumed;
                    Some("grant has no remaining calls".to_string())
                } else {
                    grant.remaining_calls = Some(remaining - 1);
                    if remaining - 1 == 0 {
                        grant.status = GrantStatus::Consumed;
                    }
                    grant.use_count += 1;
                    grant.last_command_at = Some(now);
                    grant.last_used_at = Some(now);
                    None
                }
            } else {
                grant.use_count += 1;
                grant.last_command_at = Some(now);
                grant.last_used_at = Some(now);
                None
            }
        }
    }
}

pub(super) fn has_usable_grant_crypto(
    grant_crypto: &HashMap<String, GrantCryptoMaterial>,
    grant: &GrantInfo,
) -> bool {
    let Some(material) = grant_crypto.get(&grant.grant_id) else {
        return false;
    };

    if let Some(caller_ephemeral_pub) = &grant.caller_ephemeral_pub {
        if !caller_ephemeral_pub.is_empty()
            && material.caller_ephemeral_pub != *caller_ephemeral_pub
        {
            return false;
        }
    }

    if let Some(client_ephemeral_pub) = &grant.client_ephemeral_pub {
        if !client_ephemeral_pub.is_empty()
            && material.client_ephemeral_pub != *client_ephemeral_pub
        {
            return false;
        }
    }

    !material.shared_secret.is_empty()
}

pub(super) fn default_query_grant_provision() -> ShellGrantProvision {
    ShellGrantProvision {
        grant_scope: GrantScope::RemoteQuery,
        file_access: FileAccessScope::None,
        policy_binding: None,
        shell_policy_set_version_snapshot: None,
        interactive_allowed: None,
        stdin_allowed: None,
    }
}

pub(super) fn shell_grant_provision(
    requested_grant_scope: Option<GrantScope>,
    requested_file_access: Option<FileAccessScope>,
    requested_policy_binding: Option<Value>,
    requested_interactive_allowed: Option<bool>,
    requested_stdin_allowed: Option<bool>,
) -> Result<ShellGrantProvision> {
    let grant_scope = requested_grant_scope.unwrap_or(GrantScope::RemoteShellExec);
    // 层级模型：Shell 自动包含 File(read_write) + Query，File 包含 Query
    let file_access = requested_file_access.unwrap_or(match grant_scope {
        GrantScope::RemoteShellExec | GrantScope::RemoteShellInteractive => {
            FileAccessScope::ReadWrite
        }
        GrantScope::RemoteQuery => FileAccessScope::None,
        GrantScope::RemotePowerMgmt => FileAccessScope::None,
        GrantScope::RemoteImGateway => FileAccessScope::None,
    });

    let store = RemoteShellStore::new()?;
    let set = store.load()?;
    let has_enabled_policy = set.policies.iter().any(|policy| policy.enabled);
    if !has_enabled_policy {
        // 无 shell policy 降级为 query，file_access 也应按 query 层级决定
        let mut provision = default_query_grant_provision();
        provision.file_access = requested_file_access.unwrap_or(FileAccessScope::None);
        return Ok(provision);
    }

    if grant_scope == GrantScope::RemoteQuery {
        let mut provision = default_query_grant_provision();
        provision.file_access = file_access;
        return Ok(provision);
    }

    let policy_binding = normalize_shell_policy_binding(&set, requested_policy_binding)?;
    let interactive_allowed = requested_interactive_allowed.unwrap_or(false);
    if interactive_allowed && grant_scope != GrantScope::RemoteShellInteractive {
        return Err(BifrostError::Config(
            "interactive shell access requires grant_scope=remote_shell_interactive".to_string(),
        ));
    }

    Ok(ShellGrantProvision {
        grant_scope,
        file_access,
        policy_binding: Some(policy_binding),
        shell_policy_set_version_snapshot: Some(set.current_version()),
        interactive_allowed: Some(interactive_allowed),
        stdin_allowed: Some(requested_stdin_allowed.unwrap_or(false)),
    })
}

pub(super) fn updated_shell_grant_provision(
    existing: &GrantInfo,
    requested_grant_scope: Option<GrantScope>,
    requested_file_access: Option<FileAccessScope>,
    requested_policy_binding: Option<Value>,
    requested_interactive_allowed: Option<bool>,
    requested_stdin_allowed: Option<bool>,
) -> Result<ShellGrantProvision> {
    let desired_scope = requested_grant_scope.unwrap_or(existing.grant_scope);
    // 层级模型：shell scope 自动包含 file read_write
    let file_access = requested_file_access.unwrap_or(match desired_scope {
        GrantScope::RemoteShellExec | GrantScope::RemoteShellInteractive => {
            FileAccessScope::ReadWrite
        }
        GrantScope::RemoteQuery => existing.file_access,
        GrantScope::RemotePowerMgmt => FileAccessScope::None,
        GrantScope::RemoteImGateway => FileAccessScope::None,
    });
    if desired_scope == GrantScope::RemoteQuery {
        let mut provision = default_query_grant_provision();
        provision.file_access = file_access;
        return Ok(provision);
    }

    let store = RemoteShellStore::new()?;
    let set = store.load()?;
    if !set.policies.iter().any(|policy| policy.enabled) {
        return Err(BifrostError::Config(
            "no enabled shell policy exists on this device".to_string(),
        ));
    }

    let desired_policy_binding =
        requested_policy_binding.or_else(|| existing.policy_binding.clone());
    let policy_binding = normalize_shell_policy_binding(&set, desired_policy_binding)?;
    let interactive_allowed = requested_interactive_allowed
        .or(existing.interactive_allowed)
        .unwrap_or(false);
    if interactive_allowed && desired_scope != GrantScope::RemoteShellInteractive {
        return Err(BifrostError::Config(
            "interactive shell access requires grant_scope=remote_shell_interactive".to_string(),
        ));
    }

    Ok(ShellGrantProvision {
        grant_scope: desired_scope,
        file_access,
        policy_binding: Some(policy_binding),
        shell_policy_set_version_snapshot: Some(set.current_version()),
        interactive_allowed: Some(interactive_allowed),
        stdin_allowed: Some(
            requested_stdin_allowed
                .or(existing.stdin_allowed)
                .unwrap_or(false),
        ),
    })
}

pub(super) fn normalize_shell_policy_binding(
    set: &bifrost_storage::RemoteShellSet,
    binding: Option<Value>,
) -> Result<Value> {
    let enabled_policy_ids = set
        .policies
        .iter()
        .filter(|policy| policy.enabled)
        .map(|policy| policy.id.as_str())
        .collect::<Vec<_>>();

    if enabled_policy_ids.is_empty() {
        return Err(BifrostError::Config(
            "no enabled shell policy exists on this device".to_string(),
        ));
    }

    let Some(binding) = binding else {
        return Ok(json!({ "mode": "all" }));
    };

    let mode = binding
        .get("mode")
        .and_then(|value| value.as_str())
        .unwrap_or("all");
    if mode == "all" {
        return Ok(json!({ "mode": "all" }));
    }

    let Some(policy_ids) = binding.get("policy_ids").and_then(|value| value.as_array()) else {
        return Err(BifrostError::Config(
            "shell policy binding requires a non-empty policy_ids array".to_string(),
        ));
    };

    let normalized_policy_ids = policy_ids
        .iter()
        .filter_map(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect::<Vec<_>>();

    if normalized_policy_ids.is_empty() {
        return Err(BifrostError::Config(
            "shell policy binding requires at least one policy id".to_string(),
        ));
    }

    for policy_id in &normalized_policy_ids {
        if !enabled_policy_ids
            .iter()
            .any(|enabled| enabled == policy_id)
        {
            return Err(BifrostError::Config(format!(
                "shell policy '{}' is not enabled on this device",
                policy_id
            )));
        }
    }

    Ok(json!({
        "mode": "selected",
        "policy_ids": normalized_policy_ids,
    }))
}

pub(super) fn shell_policy_binding_uses_default_ssh_key_policy(binding: Option<&Value>) -> bool {
    let Some(binding) = binding else {
        return false;
    };
    binding
        .get("policy_ids")
        .and_then(Value::as_array)
        .is_some_and(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .any(|policy_id| policy_id == DEFAULT_SSH_KEY_SHELL_POLICY_ID)
        })
}

pub(super) fn command_accepts_stdin(command: &RemoteCommand) -> bool {
    command
        .stdin_mode
        .is_some_and(|mode| mode != crate::types::StdinMode::None)
        || command.pty.as_ref().is_some_and(|pty| pty.enabled)
}

pub(super) fn resolve_shell_command_policy_for_grant(
    command: &mut RemoteCommand,
    grants: &Arc<RwLock<HashMap<String, GrantInfo>>>,
    grant_id: &str,
    executor: &Arc<RemoteInvokeExecutor>,
) -> Option<String> {
    if command.kind != CommandKind::ShellExec {
        return None;
    }

    let grant = grants.read().get(grant_id).cloned()?;
    if grant.grant_scope == GrantScope::RemoteQuery {
        return Some("grant scope does not allow shell.exec".to_string());
    }
    if command
        .policy_id
        .as_deref()
        .is_some_and(|value| !value.trim().is_empty())
    {
        return Some(
            "shell.exec caller must not specify policy_id; the target device selects policy"
                .to_string(),
        );
    }

    // A grant binds policy IDs. Re-evaluate their current rules on every call.
    match executor.select_policy_id_for_command(command, grant.policy_binding.as_ref()) {
        Ok(policy_id) => {
            command.policy_id = Some(policy_id);
            None
        }
        Err(error) => Some(error.to_string()),
    }
}

pub(super) fn build_grant_crypto_material(
    caller_ephemeral_pub: &str,
    caller_long_term_fp: String,
    peer_binding_fp: String,
) -> Result<GrantCryptoMaterial> {
    let engine = base64::engine::general_purpose::STANDARD;
    let caller_public_key = engine.decode(caller_ephemeral_pub).map_err(|e| {
        BifrostError::Config(format!("invalid caller_ephemeral_pub encoding: {}", e))
    })?;
    if caller_public_key.len() != 32 {
        return Err(BifrostError::Config(format!(
            "invalid caller_ephemeral_pub length: {}",
            caller_public_key.len()
        )));
    }

    let rng = SystemRandom::new();
    let my_private = EphemeralPrivateKey::generate(&X25519, &rng)
        .map_err(|_| BifrostError::Config("generate client ephemeral key failed".to_string()))?;
    let my_public = my_private
        .compute_public_key()
        .map_err(|_| BifrostError::Config("compute client ephemeral pubkey failed".to_string()))?;
    let client_ephemeral_pub = engine.encode(my_public.as_ref());

    let peer = UnparsedPublicKey::new(&X25519, caller_public_key);
    let shared_secret = agree_ephemeral(my_private, &peer, |shared_secret| shared_secret.to_vec())
        .map_err(|_| BifrostError::Config("derive grant shared secret failed".to_string()))?;
    Ok(GrantCryptoMaterial {
        shared_secret,
        caller_ephemeral_pub: caller_ephemeral_pub.to_string(),
        client_ephemeral_pub,
        caller_long_term_fp,
        peer_binding_fp,
    })
}

pub(super) fn build_grant_info_from_grant_created(
    data: &Value,
    client_instance_id: &str,
    authorized_at: u64,
) -> Option<GrantInfo> {
    let grant_id = data.get("grant_id").and_then(|v| v.as_str())?.to_string();
    let caller_fingerprint = data
        .get("caller_info")
        .and_then(|ci| ci.get("fingerprint"))
        .and_then(|v| v.as_str())
        .or_else(|| data.get("caller_fingerprint").and_then(|v| v.as_str()))
        .unwrap_or("")
        .to_string();
    let caller_display_name = data
        .get("caller_info")
        .and_then(|ci| ci.get("display_name"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let grant_mode: GrantMode = data
        .get("grant_mode")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(GrantMode::Once);
    let expires_at = data.get("expires_at").and_then(|v| v.as_u64());
    let auth_method = data
        .get("auth_method")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or(AuthMethod::PairCode);
    let ssh_key_id = data
        .get("ssh_key_id")
        .and_then(|v| v.as_str())
        .map(|value| value.to_string());
    let ssh_key_fingerprint = data
        .get("ssh_key_fingerprint")
        .and_then(|v| v.as_str())
        .map(|value| value.to_string());

    let grant_scope: GrantScope = data
        .get("grant_scope")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let file_access: FileAccessScope = data
        .get("file_access")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_else(|| FileAccessScope::default_for(grant_scope));
    let max_calls = data
        .get("max_calls")
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok());
    let remaining_calls = data
        .get("remaining_calls")
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok());

    Some(GrantInfo {
        grant_id,
        client_instance_id: client_instance_id.to_string(),
        caller_fingerprint,
        caller_display_name,
        label: data
            .get("caller_info")
            .and_then(|ci| ci.get("label"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                data.get("label")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            }),
        grant_mode,
        grant_scope,
        file_access,
        computer_use: data
            .get("computer_use")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        browser_use: data
            .get("browser_use")
            .and_then(|v| serde_json::from_value(v.clone()).ok())
            .unwrap_or_default(),
        auth_method,
        status: GrantStatus::Active,
        first_authorized_at: authorized_at,
        last_command_at: data.get("last_command_at").and_then(|v| v.as_u64()),
        expires_at,
        last_used_at: None,
        max_calls: max_calls.or(if grant_mode == GrantMode::Once {
            Some(1)
        } else {
            None
        }),
        remaining_calls: remaining_calls.or(if grant_mode == GrantMode::Once {
            Some(1)
        } else {
            None
        }),
        use_count: data.get("use_count").and_then(|v| v.as_u64()).unwrap_or(0),
        ssh_key_id,
        ssh_key_fingerprint,
        caller_ephemeral_pub: data
            .get("caller_ephemeral_pub")
            .and_then(|v| v.as_str())
            .map(|value| value.to_string()),
        client_ephemeral_pub: data
            .get("client_ephemeral_pub")
            .and_then(|v| v.as_str())
            .map(|value| value.to_string()),
        policy_binding: data.get("policy_binding").cloned(),
        shell_policy_set_version_snapshot: data
            .get("shell_policy_set_version_snapshot")
            .and_then(|v| v.as_u64()),
        interactive_allowed: data.get("interactive_allowed").and_then(|v| v.as_bool()),
        stdin_allowed: data.get("stdin_allowed").and_then(|v| v.as_bool()),
        os_version: data
            .get("caller_info")
            .and_then(|ci| ci.get("os_version"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                data.get("os_version")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            }),
        arch: data
            .get("caller_info")
            .and_then(|ci| ci.get("arch"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                data.get("arch")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            }),
    })
}

pub(super) fn apply_stored_grant_policy(
    mut grant: GrantInfo,
    stored: Option<&StoredGrantPolicy>,
) -> GrantInfo {
    if let Some(stored) = stored {
        grant.grant_scope = stored.grant_scope;
        // Layered model migration: old persisted policies may lack file_access
        // (deserialized as None via #[serde(default)]). Route through the
        // single-source-of-truth helper so Shell* scopes auto-include file
        // read_write per the layered permission model.
        grant.file_access = if stored.file_access == FileAccessScope::None {
            FileAccessScope::default_for(stored.grant_scope)
        } else {
            stored.file_access
        };
        grant.computer_use = stored.computer_use;
        grant.browser_use = stored.browser_use;
        grant.policy_binding = stored.policy_binding.clone();
        grant.shell_policy_set_version_snapshot = stored.shell_policy_set_version_snapshot;
        grant.interactive_allowed = stored.interactive_allowed;
        grant.stdin_allowed = stored.stdin_allowed;
    }
    grant
}

pub(super) fn max_optional_u64(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.max(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

/// Returns the strictly narrower (earlier) expiration timestamp between an
/// authoritative local expiration and a relay-reported expiration. `Some(ts)`
/// is always narrower than `None` (no expiration), so a compromised relay can
/// never turn a time-limited grant into a permanent one or extend its TTL.
pub(super) fn min_narrower_expires_at(local: Option<u64>, relay: Option<u64>) -> Option<u64> {
    match (local, relay) {
        (Some(l), Some(r)) => Some(l.min(r)),
        (Some(l), None) => Some(l),
        (None, Some(r)) => Some(r),
        (None, None) => None,
    }
}

pub(super) fn min_optional_u32(left: Option<u32>, right: Option<u32>) -> Option<u32> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (Some(value), None) | (None, Some(value)) => Some(value),
        (None, None) => None,
    }
}

/// F-09: Target's local persisted grant state is authoritative. Relay updates
/// (`grant_created`, `fetch_active_grants`) may only narrow expiration/call
/// budgets or advance usage timestamps; they must NEVER extend `expires_at`,
/// upgrade `grant_mode`, escalate scopes/policies, alter pinned ephemeral keys,
/// or reactivate a non-active grant.
pub(super) fn preserve_existing_grant_runtime_state(grant: &mut GrantInfo, existing: &GrantInfo) {
    grant.auth_method = existing.auth_method;
    grant.grant_mode = existing.grant_mode;
    grant.grant_scope = existing.grant_scope;
    grant.file_access = existing.file_access;
    grant.computer_use = existing.computer_use;
    grant.browser_use = existing.browser_use;
    grant.policy_binding = existing.policy_binding.clone();
    grant.shell_policy_set_version_snapshot = existing.shell_policy_set_version_snapshot;
    grant.interactive_allowed = existing.interactive_allowed;
    grant.stdin_allowed = existing.stdin_allowed;
    if !existing.caller_fingerprint.is_empty() {
        grant.caller_fingerprint = existing.caller_fingerprint.clone();
    }
    grant.first_authorized_at = existing.first_authorized_at;
    grant.expires_at = min_narrower_expires_at(existing.expires_at, grant.expires_at);
    grant.last_command_at = max_optional_u64(existing.last_command_at, grant.last_command_at);
    grant.last_used_at = max_optional_u64(existing.last_used_at, grant.last_used_at);
    grant.max_calls = min_optional_u32(existing.max_calls, grant.max_calls);
    grant.remaining_calls = min_optional_u32(existing.remaining_calls, grant.remaining_calls);
    grant.use_count = existing.use_count.max(grant.use_count);
    if existing.caller_ephemeral_pub.is_some() {
        grant.caller_ephemeral_pub = existing.caller_ephemeral_pub.clone();
    }
    if existing.client_ephemeral_pub.is_some() {
        grant.client_ephemeral_pub = existing.client_ephemeral_pub.clone();
    }
    if existing.ssh_key_id.is_some() {
        grant.ssh_key_id = existing.ssh_key_id.clone();
    }
    if existing.ssh_key_fingerprint.is_some() {
        grant.ssh_key_fingerprint = existing.ssh_key_fingerprint.clone();
    }
    if existing.status != GrantStatus::Active {
        grant.status = existing.status;
    }
}

pub(super) fn repair_legacy_ssh_grant_identity(
    grant: &mut GrantInfo,
    active_ssh_key: Option<&SshKeyRecord>,
) -> bool {
    if grant.auth_method != AuthMethod::SshPublickey {
        return false;
    }
    let Some(active_ssh_key) = active_ssh_key else {
        return false;
    };
    let legacy_or_missing_fingerprint = grant
        .ssh_key_fingerprint
        .as_deref()
        .map(|fingerprint| fingerprint.is_empty() || fingerprint == grant.caller_fingerprint)
        .unwrap_or(true);
    if !legacy_or_missing_fingerprint
        || grant.ssh_key_fingerprint.as_deref() == Some(&active_ssh_key.ssh_key_fingerprint)
    {
        return false;
    }

    grant.ssh_key_id = Some(active_ssh_key.id.clone());
    grant.ssh_key_fingerprint = Some(active_ssh_key.ssh_key_fingerprint.clone());
    true
}
