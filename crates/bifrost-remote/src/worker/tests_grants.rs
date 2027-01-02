use super::tests_history::make_call_info;
use super::*;
use crate::file_policy_store::{
    load_raw_config, save_raw_config, GrantMatch, RawConfig, RawGrantPolicy,
};
use crate::ssh_keys::SshKeyStatus;
use crate::types::{ShellExecMode, StdinMode};
use bifrost_core::file_access::FileOp;
use bifrost_storage::{RemoteShellPolicy, RemoteShellSet, RemoteShellStore};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

#[test]
fn test_normalize_registration_session_token_rejects_missing_or_empty() {
    assert_eq!(normalize_registration_session_token(None), None);
    assert_eq!(
        normalize_registration_session_token(Some("   \t\n".to_string())),
        None
    );
}

#[test]
fn test_normalize_registration_session_token_trims_valid_token() {
    assert_eq!(
        normalize_registration_session_token(Some("  sync-token  ".to_string())),
        Some("sync-token".to_string())
    );
}

pub(super) fn make_active_grant(grant_id: &str, mode: GrantMode) -> GrantInfo {
    GrantInfo {
        grant_id: grant_id.to_string(),
        client_instance_id: "test-instance".to_string(),
        caller_fingerprint: "test-fp".to_string(),
        caller_display_name: None,
        label: None,
        grant_mode: mode,
        grant_scope: GrantScope::RemoteQuery,
        file_access: Default::default(),
        computer_use: Default::default(),
        browser_use: Default::default(),
        auth_method: AuthMethod::PairCode,
        status: GrantStatus::Active,
        first_authorized_at: 1000,
        last_command_at: None,
        expires_at: None,
        last_used_at: None,
        max_calls: if mode == GrantMode::Once {
            Some(1)
        } else {
            None
        },
        remaining_calls: if mode == GrantMode::Once {
            Some(1)
        } else {
            None
        },
        use_count: 0,
        ssh_key_id: None,
        ssh_key_fingerprint: None,
        caller_ephemeral_pub: None,
        client_ephemeral_pub: None,
        policy_binding: None,
        shell_policy_set_version_snapshot: None,
        interactive_allowed: None,
        stdin_allowed: None,
        os_version: None,
        arch: None,
    }
}

pub(super) fn make_active_ssh_key() -> SshKeyRecord {
    SshKeyRecord {
        id: "ssh-key-current".to_string(),
        device_code: "BF-TEST".to_string(),
        label: "mira".to_string(),
        public_key_pem: "pub".to_string(),
        ssh_key_fingerprint: "real-ssh-fingerprint".to_string(),
        grant_mode: GrantMode::Permanent,
        status: SshKeyStatus::Active,
        created_at: 1000,
        last_used_at: None,
        last_caller_info: None,
    }
}

#[tokio::test]
async fn active_call_accepts_stdin_before_executor_start() {
    let active_call = ActiveCallControl::new(
        "grant-early-stdin".to_string(),
        "caller-nonce-early-stdin".to_string(),
        1000,
    );
    let mut stdin_rx = active_call.prepare_stdin_channel();

    active_call
        .send_stdin(b"early input\n".to_vec())
        .await
        .expect("pre-attached stdin sender should accept early bytes");

    let received = stdin_rx.recv().await.expect("stdin frame should be queued");
    assert_eq!(received, b"early input\n");
}

#[test]
fn command_accepts_stdin_for_stdin_mode_or_pty() {
    let mut command = RemoteCommand {
        kind: CommandKind::ShellExec,
        command: "shell.exec".to_string(),
        args_json: None,
        query: None,
        policy_id: None,
        exec_mode: None,
        argv: None,
        shell: None,
        command_text: None,
        cwd: None,
        env: None,
        stdin_mode: None,
        timeout_ms: None,
        login: false,
        pty: None,
        output_mode: None,
        stream_mode: None,
        grant_id: None,
        caller_fingerprint: None,
        ssh_fingerprint: None,
        file_access: Default::default(),
        computer_use: Default::default(),
        browser_use: Default::default(),
    };

    assert!(!command_accepts_stdin(&command));
    command.stdin_mode = Some(StdinMode::Stream);
    assert!(command_accepts_stdin(&command));
    command.stdin_mode = Some(StdinMode::None);
    assert!(!command_accepts_stdin(&command));
    command.pty = Some(crate::types::RemotePtyRequest {
        enabled: true,
        rows: None,
        cols: None,
    });
    assert!(command_accepts_stdin(&command));
}

#[test]
fn repair_legacy_ssh_grant_identity_replaces_caller_fingerprint_with_active_key() {
    let active_key = make_active_ssh_key();
    let mut grant = make_active_grant("legacy-ssh-grant", GrantMode::Permanent);
    grant.auth_method = AuthMethod::SshPublickey;
    grant.caller_fingerprint = "caller-fp".to_string();
    grant.ssh_key_id = Some("legacy-key".to_string());
    grant.ssh_key_fingerprint = Some("caller-fp".to_string());

    assert!(repair_legacy_ssh_grant_identity(
        &mut grant,
        Some(&active_key)
    ));
    assert_eq!(grant.ssh_key_id.as_deref(), Some("ssh-key-current"));
    assert_eq!(
        grant.ssh_key_fingerprint.as_deref(),
        Some("real-ssh-fingerprint")
    );
}

#[test]
fn repaired_legacy_ssh_grant_resolves_active_key_write_policy() {
    let active_key = make_active_ssh_key();
    let mut grant = make_active_grant("legacy-ssh-grant", GrantMode::Permanent);
    grant.auth_method = AuthMethod::SshPublickey;
    grant.caller_fingerprint = "caller-fp".to_string();
    grant.ssh_key_fingerprint = Some("caller-fp".to_string());

    let cfg = RawConfig {
        grants: vec![RawGrantPolicy {
            match_: GrantMatch {
                grant_id: None,
                caller_fingerprint: None,
                ssh_fingerprint: Some(active_key.ssh_key_fingerprint.clone()),
            },
            grant_id: None,
            name: Some("ssh-key:mira".to_string()),
            roots: vec![PathBuf::from("/")],
            denies: Vec::new(),
            write_denies: Vec::new(),
            ops: file_policy_full_ops(),
            max_read_bytes: None,
            max_write_bytes: None,
            respect_gitignore: None,
            allow_overwrite: Some(true),
            allow_recursive_delete: Some(false),
            max_transfer_bytes: None,
            transfer_chunk_max_bytes: None,
        }],
        default: None,
    };
    let store = crate::file_policy_store::FileAccessPolicyStore::from_raw(cfg);

    assert!(repair_legacy_ssh_grant_identity(
        &mut grant,
        Some(&active_key)
    ));
    let policy = store.resolve(
        &grant.grant_id,
        Some(&grant.caller_fingerprint),
        grant.ssh_key_fingerprint.as_deref(),
        Path::new("/home/testuser"),
    );
    assert!(
        policy
            .check(
                Path::new("hello.txt"),
                Path::new("/home/testuser"),
                FileOp::Write
            )
            .is_ok(),
        "repaired SSH grant should inherit the active key write policy"
    );
}

#[test]
fn repair_legacy_ssh_grant_identity_preserves_explicit_different_key() {
    let active_key = make_active_ssh_key();
    let mut grant = make_active_grant("other-ssh-grant", GrantMode::Permanent);
    grant.auth_method = AuthMethod::SshPublickey;
    grant.caller_fingerprint = "caller-fp".to_string();
    grant.ssh_key_fingerprint = Some("other-real-key".to_string());

    assert!(!repair_legacy_ssh_grant_identity(
        &mut grant,
        Some(&active_key)
    ));
    assert_eq!(grant.ssh_key_fingerprint.as_deref(), Some("other-real-key"));
}

pub(super) fn setup_remote_shell_store(
    version: u64,
) -> (std::sync::MutexGuard<'static, ()>, TempDir) {
    let guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir);
    let store = RemoteShellStore::new().expect("remote shell store");
    store
        .save(&RemoteShellSet {
            schema_version: 1,
            version,
            policies: vec![RemoteShellPolicy {
                id: "echo-argv".to_string(),
                name: "echo-argv".to_string(),
                description: None,
                enabled: true,
                profile_id: None,
                metadata: serde_json::json!({
                    "exec_mode": "argv_exec"
                }),
            }],
            profiles: vec![],
        })
        .expect("save store");
    (guard, dir)
}

pub(super) fn pwd_argv_program() -> &'static str {
    if cfg!(target_os = "windows") {
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
    } else {
        "/bin/pwd"
    }
}

pub(super) fn echo_argv() -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec![
            r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".to_string(),
            "-NoProfile".to_string(),
            "-Command".to_string(),
            "[Console]::Write('hello')".to_string(),
        ]
    } else {
        vec!["/bin/echo".to_string(), "hello".to_string()]
    }
}

pub(super) fn echo_argv_program() -> &'static str {
    if cfg!(target_os = "windows") {
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"
    } else {
        "/bin/echo"
    }
}

#[test]
fn remove_grant_policy_removes_exact_file_access_policy_but_keeps_fingerprint_policy() {
    let _guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir.clone());

    save_raw_config(&RawConfig {
        grants: vec![
            RawGrantPolicy {
                match_: GrantMatch {
                    grant_id: Some("grant-deleted".to_string()),
                    ..Default::default()
                },
                name: Some("exact-grant".to_string()),
                roots: vec![data_dir.clone()],
                ops: vec![FileOp::Read],
                ..Default::default()
            },
            RawGrantPolicy {
                match_: GrantMatch {
                    ssh_fingerprint: Some("ssh-fp".to_string()),
                    ..Default::default()
                },
                name: Some("ssh-default".to_string()),
                roots: vec![data_dir],
                ops: vec![FileOp::Read],
                ..Default::default()
            },
        ],
        default: None,
    })
    .expect("save file access config");

    let worker = RemoteInvokeWorker::new(
        RemoteInvokeConfig::default(),
        Identity::load_or_create(dir.path()).expect("identity"),
        None,
        RemoteHostContext::default(),
        "127.0.0.1",
        0,
    );

    worker.remove_grant_policy("grant-deleted");

    let cfg = load_raw_config();
    assert_eq!(cfg.grants.len(), 1);
    assert_eq!(cfg.grants[0].name.as_deref(), Some("ssh-default"));
    assert_eq!(
        cfg.grants[0].match_.ssh_fingerprint.as_deref(),
        Some("ssh-fp")
    );
    assert!(cfg
        .grants
        .iter()
        .all(
            |policy| policy.match_.grant_id.as_deref() != Some("grant-deleted")
                && policy.grant_id.as_deref() != Some("grant-deleted")
        ));
}

#[test]
fn remote_invoke_worker_reads_call_history_only_on_demand() {
    let _guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir.clone());

    let identity = Identity::load_or_create(dir.path()).expect("identity");
    let config = RemoteInvokeConfig::default();
    let store = CallHistoryStore::new(&data_dir);
    let mut persisted_call = make_call_info("persisted-call");
    persisted_call.started_at = now_millis();
    store
        .upsert(
            &config.relay_url,
            &identity.instance_id,
            &persisted_call,
            config.max_records as usize,
            config.retention_days,
        )
        .expect("persist call history");
    let log_path = store.client_log_path(&config.relay_url, &identity.instance_id);
    let before_metadata = std::fs::metadata(&log_path).expect("history log metadata");

    let worker = RemoteInvokeWorker::new(
        config,
        identity,
        None,
        RemoteHostContext::default(),
        "127.0.0.1",
        0,
    );

    let after_new_metadata = std::fs::metadata(&log_path).expect("history log metadata");
    assert_eq!(before_metadata.len(), after_new_metadata.len());

    let calls = worker.list_calls();

    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].call_id, "persisted-call");
}

#[test]
fn test_validate_grant_rejects_missing_grant() {
    let mut grants = HashMap::new();
    let result = validate_grant_for_call(&mut grants, "nonexistent", 5000);
    assert!(result.is_some());
    assert!(result.unwrap().contains("not found"));
}

#[test]
fn test_validate_grant_accepts_active_permanent() {
    let mut grants = HashMap::new();
    grants.insert(
        "g1".to_string(),
        make_active_grant("g1", GrantMode::Permanent),
    );
    let result = validate_grant_for_call(&mut grants, "g1", 5000);
    assert!(result.is_none());
    assert_eq!(grants["g1"].last_command_at, Some(5000));
    assert_eq!(grants["g1"].last_used_at, Some(5000));
}

#[test]
fn test_validate_grant_accepts_once_and_consumes() {
    let mut grants = HashMap::new();
    grants.insert("g1".to_string(), make_active_grant("g1", GrantMode::Once));
    assert_eq!(grants["g1"].remaining_calls, Some(1));

    let result = validate_grant_for_call(&mut grants, "g1", 5000);
    assert!(result.is_none());
    assert_eq!(grants["g1"].remaining_calls, Some(0));
    assert_eq!(grants["g1"].status, GrantStatus::Consumed);
    assert_eq!(grants["g1"].last_command_at, Some(5000));
    assert_eq!(grants["g1"].last_used_at, Some(5000));
}

#[test]
fn test_validate_grant_rejects_consumed_once() {
    let mut grants = HashMap::new();
    let mut grant = make_active_grant("g1", GrantMode::Once);
    grant.remaining_calls = Some(0);
    grant.status = GrantStatus::Active;
    grants.insert("g1".to_string(), grant);

    let result = validate_grant_for_call(&mut grants, "g1", 5000);
    assert!(result.is_some());
    assert!(result.unwrap().contains("no remaining calls"));
    assert_eq!(grants["g1"].status, GrantStatus::Consumed);
}

#[test]
fn test_validate_grant_rejects_expired() {
    let mut grants = HashMap::new();
    let mut grant = make_active_grant("g1", GrantMode::ThirtyMinutes);
    grant.expires_at = Some(3000);
    grants.insert("g1".to_string(), grant);

    let result = validate_grant_for_call(&mut grants, "g1", 5000);
    assert!(result.is_some());
    assert!(result.unwrap().contains("dead"));
}

#[test]
fn test_validate_grant_rejects_revoked() {
    let mut grants = HashMap::new();
    let mut grant = make_active_grant("g1", GrantMode::Permanent);
    grant.status = GrantStatus::Revoked;
    grants.insert("g1".to_string(), grant);

    let result = validate_grant_for_call(&mut grants, "g1", 5000);
    assert!(result.is_some());
    assert!(result.unwrap().contains("dead"));
}

#[test]
fn test_validate_grant_accepts_not_yet_expired() {
    let mut grants = HashMap::new();
    let mut grant = make_active_grant("g1", GrantMode::OneHour);
    grant.expires_at = Some(10000);
    grants.insert("g1".to_string(), grant);

    let result = validate_grant_for_call(&mut grants, "g1", 5000);
    assert!(result.is_none());
}

#[test]
fn test_is_grant_info_dead_expired_status() {
    let grant = GrantInfo {
        status: GrantStatus::Expired,
        ..make_active_grant("g", GrantMode::Permanent)
    };
    assert!(is_grant_info_dead(&grant, 0));
}

#[test]
fn test_is_grant_info_dead_time_expired() {
    let mut grant = make_active_grant("g", GrantMode::ThirtyMinutes);
    grant.expires_at = Some(1000);
    assert!(is_grant_info_dead(&grant, 2000));
    assert!(!is_grant_info_dead(&grant, 500));
}

#[test]
fn test_build_grant_info_from_grant_created_accepts_minimal_payload() {
    let payload = serde_json::json!({
        "grant_id": "grant-1",
        "caller_fingerprint": "caller-fp",
        "grant_mode": "permanent",
    });

    let grant = build_grant_info_from_grant_created(&payload, "client-a", 1234)
        .expect("grant should parse");

    assert_eq!(grant.grant_id, "grant-1");
    assert_eq!(grant.client_instance_id, "client-a");
    assert_eq!(grant.caller_fingerprint, "caller-fp");
    assert_eq!(grant.grant_mode, GrantMode::Permanent);
    assert_eq!(grant.first_authorized_at, 1234);
    assert_eq!(grant.max_calls, None);
    assert_eq!(grant.remaining_calls, None);
}

#[test]
fn test_build_grant_info_from_grant_created_prefers_nested_caller_info() {
    let payload = serde_json::json!({
        "grant_id": "grant-2",
        "caller_fingerprint": "outer-fp",
        "caller_info": {
            "fingerprint": "nested-fp",
            "display_name": "caller-name"
        },
        "grant_mode": "once",
        "expires_at": 9999
    });

    let grant = build_grant_info_from_grant_created(&payload, "client-b", 5678)
        .expect("grant should parse");

    assert_eq!(grant.caller_fingerprint, "nested-fp");
    assert_eq!(grant.caller_display_name.as_deref(), Some("caller-name"));
    assert_eq!(grant.grant_mode, GrantMode::Once);
    assert_eq!(grant.expires_at, Some(9999));
    assert_eq!(grant.max_calls, Some(1));
    assert_eq!(grant.remaining_calls, Some(1));
}

#[test]
fn test_build_grant_info_from_grant_created_preserves_relay_call_budget() {
    let payload = serde_json::json!({
        "grant_id": "grant-budget",
        "caller_fingerprint": "caller-fp",
        "grant_mode": "once",
        "max_calls": 1000,
        "remaining_calls": 997
    });

    let grant = build_grant_info_from_grant_created(&payload, "client-budget", 5678)
        .expect("grant should parse");

    assert_eq!(grant.grant_mode, GrantMode::Once);
    assert_eq!(grant.max_calls, Some(1000));
    assert_eq!(grant.remaining_calls, Some(997));
}

#[test]
fn test_build_grant_info_from_grant_created_rejects_missing_grant_id() {
    let payload = serde_json::json!({
        "caller_fingerprint": "caller-fp",
        "grant_mode": "once"
    });

    assert!(build_grant_info_from_grant_created(&payload, "client-c", 42).is_none());
}

#[test]
fn test_preserve_existing_grant_runtime_state_keeps_first_authorized_at_stable() {
    let mut existing = make_active_grant("grant-time", GrantMode::Permanent);
    existing.first_authorized_at = 1777557672411;
    existing.last_command_at = Some(1777557673000);
    existing.last_used_at = Some(1777557673000);
    existing.max_calls = Some(1);
    existing.remaining_calls = Some(0);
    existing.use_count = 3;

    let mut rebuilt = make_active_grant("grant-time", GrantMode::Permanent);
    rebuilt.first_authorized_at = 1777557672410;
    rebuilt.last_command_at = Some(1777557672999);
    rebuilt.last_used_at = None;
    rebuilt.max_calls = None;
    rebuilt.remaining_calls = Some(1);
    rebuilt.use_count = 1;

    preserve_existing_grant_runtime_state(&mut rebuilt, &existing);

    assert_eq!(rebuilt.first_authorized_at, existing.first_authorized_at);
    assert_eq!(rebuilt.last_command_at, existing.last_command_at);
    assert_eq!(rebuilt.last_used_at, existing.last_used_at);
    assert_eq!(rebuilt.max_calls, existing.max_calls);
    assert_eq!(rebuilt.remaining_calls, existing.remaining_calls);
    assert_eq!(rebuilt.use_count, existing.use_count);
}

#[test]
fn test_preserve_existing_grant_runtime_state_keeps_transport_identity_when_sync_omits_it() {
    let mut existing = make_active_grant("grant-crypto", GrantMode::Permanent);
    existing.auth_method = AuthMethod::SshPublickey;
    existing.ssh_key_id = Some("ssh-key-current".to_string());
    existing.ssh_key_fingerprint = Some("ssh-fingerprint-current".to_string());
    existing.caller_ephemeral_pub = Some("caller-ephemeral-current".to_string());
    existing.client_ephemeral_pub = Some("client-ephemeral-current".to_string());

    let mut rebuilt = make_active_grant("grant-crypto", GrantMode::Permanent);
    rebuilt.auth_method = AuthMethod::PairCode;
    rebuilt.ssh_key_id = None;
    rebuilt.ssh_key_fingerprint = None;
    rebuilt.caller_ephemeral_pub = None;
    rebuilt.client_ephemeral_pub = None;

    preserve_existing_grant_runtime_state(&mut rebuilt, &existing);

    assert_eq!(rebuilt.auth_method, AuthMethod::SshPublickey);
    assert_eq!(rebuilt.ssh_key_id, existing.ssh_key_id);
    assert_eq!(rebuilt.ssh_key_fingerprint, existing.ssh_key_fingerprint);
    assert_eq!(rebuilt.caller_ephemeral_pub, existing.caller_ephemeral_pub);
    assert_eq!(rebuilt.client_ephemeral_pub, existing.client_ephemeral_pub);
}

#[test]
fn test_preserve_existing_grant_runtime_state_keeps_ssh_key_grant_mode() {
    let mut existing = make_active_grant("grant-ssh-mode", GrantMode::Permanent);
    existing.auth_method = AuthMethod::SshPublickey;

    let mut rebuilt = make_active_grant("grant-ssh-mode", GrantMode::Once);
    rebuilt.auth_method = AuthMethod::PairCode;
    rebuilt.max_calls = Some(1000);
    rebuilt.remaining_calls = Some(997);

    preserve_existing_grant_runtime_state(&mut rebuilt, &existing);

    assert_eq!(rebuilt.auth_method, AuthMethod::SshPublickey);
    assert_eq!(rebuilt.grant_mode, GrantMode::Permanent);
    assert_eq!(rebuilt.max_calls, Some(1000));
    assert_eq!(rebuilt.remaining_calls, Some(997));
}

#[test]
fn test_is_relay_stale_pairing_error_matches_expired_and_not_pending() {
    let expired = BifrostError::Network(
        "relay submit_grant_decision failed with status 410 Gone: pairing_expired".to_string(),
    );
    let not_pending = BifrostError::Network(
        "relay submit_grant_decision failed with status 400 Bad Request: pairing_not_pending"
            .to_string(),
    );
    let unrelated = BifrostError::Network("relay submit_grant_decision unauthorized".to_string());

    assert!(is_relay_stale_pairing_error(&expired));
    assert!(is_relay_stale_pairing_error(&not_pending));
    assert!(!is_relay_stale_pairing_error(&unrelated));
}

#[test]
fn test_pairing_request_is_alive_prefers_relay_expires_at() {
    let pairing = TimestampedPairing {
        request: PairingRequest {
            pairing_id: "pairing-1".to_string(),
            caller_info: CallerInfo::default(),
            command_summary: CommandSummary::default(),
            command: RemoteCommand::default(),
            caller_pubkey: String::new(),
            expires_at: Some(3_000),
            client_ephemeral_pub: None,
            caller_ephemeral_pub: None,
        },
        received_at: 1_000,
        caller_ephemeral_sig: None,
        pair_code_snapshot: None,
    };

    assert!(!pairing_request_is_alive(&pairing, 3_500, 120_000));
    assert!(pairing_request_is_alive(&pairing, 2_500, 120_000));
}

#[test]
fn test_parse_relay_timestamp_millis_accepts_rfc3339() {
    let millis =
        parse_relay_timestamp_millis(&Value::String("2026-04-23T10:20:30.123Z".to_string()));

    assert_eq!(millis, Some(1_776_939_630_123));
}

#[test]
fn test_shell_grant_provision_promotes_to_remote_shell_exec_when_policy_exists() {
    let (_guard, _dir) = setup_remote_shell_store(7);

    let provision =
        shell_grant_provision(None, None, None, None, None).expect("shell grant provision");

    assert_eq!(provision.grant_scope, GrantScope::RemoteShellExec);
    // Shell scope 层级模型：默认自动带 file_access read_write
    assert_eq!(provision.file_access, FileAccessScope::ReadWrite);
    assert_eq!(provision.shell_policy_set_version_snapshot, Some(7));
    assert_eq!(
        provision
            .policy_binding
            .as_ref()
            .and_then(|value| value.get("mode"))
            .and_then(|value| value.as_str()),
        Some("all")
    );
}

#[test]
fn test_shell_grant_provision_accepts_selected_policy_binding() {
    let (_guard, _dir) = setup_remote_shell_store(7);

    let provision = shell_grant_provision(
        Some(GrantScope::RemoteShellExec),
        None,
        Some(serde_json::json!({
            "mode": "selected",
            "policy_ids": ["echo-argv"],
        })),
        Some(false),
        Some(true),
    )
    .expect("shell grant provision");

    assert_eq!(provision.grant_scope, GrantScope::RemoteShellExec);
    // Shell scope 自动带 file_access read_write
    assert_eq!(provision.file_access, FileAccessScope::ReadWrite);
    assert_eq!(provision.stdin_allowed, Some(true));
    assert_eq!(
        provision
            .policy_binding
            .as_ref()
            .and_then(|value| value.get("policy_ids"))
            .and_then(|value| value.as_array())
            .map(|values| values
                .iter()
                .filter_map(|value| value.as_str())
                .collect::<Vec<_>>()),
        Some(vec!["echo-argv"])
    );
}

#[test]
fn test_shell_grant_provision_with_file_access_without_shell_policy() {
    let _guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir);
    RemoteShellStore::new()
        .expect("remote shell store")
        .save(&RemoteShellSet {
            schema_version: 1,
            version: 1,
            policies: vec![],
            profiles: vec![],
        })
        .expect("save empty remote shell store");

    let provision = shell_grant_provision(None, Some(FileAccessScope::ReadWrite), None, None, None)
        .expect("file access should work without shell policy");

    // No enabled shell policy => falls back to RemoteQuery for shell scope
    assert_eq!(provision.grant_scope, GrantScope::RemoteQuery);
    // But file_access is preserved
    assert_eq!(provision.file_access, FileAccessScope::ReadWrite);
    assert!(provision.policy_binding.is_none());
    assert!(provision.shell_policy_set_version_snapshot.is_none());
}

#[test]
fn test_shell_grant_provision_with_file_access_and_shell_scope() {
    let _guard = crate::remote_shell_test_guard();
    let dir = TempDir::new().expect("tempdir");
    let data_dir = dir.path().join("bifrost-data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    bifrost_storage::set_data_dir(data_dir);
    RemoteShellStore::new()
        .expect("remote shell store")
        .save(&RemoteShellSet {
            schema_version: 1,
            version: 1,
            policies: vec![],
            profiles: vec![],
        })
        .expect("save empty remote shell store");

    // When no enabled shell policy, grant_scope falls back to RemoteQuery
    // but file_access is preserved from the request.
    let provision = shell_grant_provision(
        Some(GrantScope::RemoteShellExec),
        Some(FileAccessScope::ReadWrite),
        None,
        None,
        None,
    )
    .expect("file access should work even without shell policy");

    assert_eq!(provision.grant_scope, GrantScope::RemoteQuery);
    assert_eq!(provision.file_access, FileAccessScope::ReadWrite);
    assert!(provision.policy_binding.is_none());
    assert!(provision.shell_policy_set_version_snapshot.is_none());
}

#[test]
fn test_shell_grant_provision_rejects_unknown_selected_policy() {
    let (_guard, _dir) = setup_remote_shell_store(7);

    let error = shell_grant_provision(
        Some(GrantScope::RemoteShellExec),
        None,
        Some(serde_json::json!({
            "mode": "selected",
            "policy_ids": ["missing-policy"],
        })),
        None,
        None,
    )
    .expect_err("missing policy should fail");

    assert!(error.to_string().contains("missing-policy"));
}

#[test]
fn test_resolve_shell_command_policy_for_grant_applies_live_policy_edits() {
    let (_guard, _dir) = setup_remote_shell_store(9);
    let store = RemoteShellStore::new().unwrap();
    let mut set = store.load().unwrap();
    set.policies[0].metadata["allowed_executables"] = serde_json::json!([echo_argv_program()]);
    store.save(&set).unwrap();
    let grants = Arc::new(RwLock::new(HashMap::new()));
    let mut grant = make_active_grant("g1", GrantMode::Permanent);
    grant.grant_scope = GrantScope::RemoteShellExec;
    grant.policy_binding = Some(serde_json::json!({ "mode": "all" }));
    grant.shell_policy_set_version_snapshot = Some(8);
    grants.write().insert("g1".to_string(), grant);

    let mut command = RemoteCommand {
        kind: CommandKind::ShellExec,
        exec_mode: Some(ShellExecMode::ArgvExec),
        argv: Some(echo_argv()),
        ..Default::default()
    };
    let executor = Arc::new(RemoteInvokeExecutor::new("127.0.0.1", 18080));

    assert_eq!(
        resolve_shell_command_policy_for_grant(&mut command, &grants, "g1", &executor),
        None
    );
    assert_eq!(command.policy_id.as_deref(), Some("echo-argv"));

    set.version += 1;
    set.policies[0].enabled = false;
    store.save(&set).unwrap();
    command.policy_id = None;
    let reason =
        resolve_shell_command_policy_for_grant(&mut command, &grants, "g1", &executor).unwrap();
    assert!(reason.contains("no enabled shell policy"), "{reason}");
}

#[test]
fn test_resolve_shell_command_policy_for_grant_rejects_caller_selected_policy() {
    let (_guard, _dir) = setup_remote_shell_store(7);
    let grants = Arc::new(RwLock::new(HashMap::new()));
    let mut grant = make_active_grant("g1", GrantMode::Permanent);
    grant.grant_scope = GrantScope::RemoteShellExec;
    grant.policy_binding = Some(serde_json::json!({ "mode": "all" }));
    grant.shell_policy_set_version_snapshot = Some(7);
    grants.write().insert("g1".to_string(), grant);

    let mut command = RemoteCommand {
        kind: CommandKind::ShellExec,
        policy_id: Some("echo-argv".to_string()),
        exec_mode: Some(ShellExecMode::ArgvExec),
        argv: Some(echo_argv()),
        ..Default::default()
    };
    let executor = Arc::new(RemoteInvokeExecutor::new("127.0.0.1", 18080));

    let reason = resolve_shell_command_policy_for_grant(&mut command, &grants, "g1", &executor)
        .expect("caller policy should be rejected");
    assert!(reason.contains("must not specify policy_id"));
}

#[test]
fn test_resolve_shell_command_policy_for_grant_selects_target_policy() {
    let (_guard, dir) = setup_remote_shell_store(7);
    let data_dir = dir.path().join("bifrost-data");
    bifrost_storage::set_data_dir(data_dir);
    RemoteShellStore::new()
        .expect("store")
        .save(&RemoteShellSet {
            schema_version: 1,
            version: 7,
            policies: vec![
                RemoteShellPolicy {
                    id: "echo-argv".to_string(),
                    name: "echo-argv".to_string(),
                    description: None,
                    enabled: true,
                    profile_id: None,
                    metadata: serde_json::json!({
                        "exec_mode": "argv_exec",
                        "allowed_executables": [echo_argv_program()]
                    }),
                },
                RemoteShellPolicy {
                    id: "pwd-argv".to_string(),
                    name: "pwd-argv".to_string(),
                    description: None,
                    enabled: true,
                    profile_id: None,
                    metadata: serde_json::json!({
                        "exec_mode": "argv_exec",
                        "allowed_executables": [pwd_argv_program()]
                    }),
                },
            ],
            profiles: vec![],
        })
        .expect("save store");

    let grants = Arc::new(RwLock::new(HashMap::new()));
    let mut grant = make_active_grant("g1", GrantMode::Permanent);
    grant.grant_scope = GrantScope::RemoteShellExec;
    grant.policy_binding = Some(serde_json::json!({
        "mode": "selected",
        "policy_ids": ["pwd-argv"]
    }));
    grant.shell_policy_set_version_snapshot = Some(7);
    grants.write().insert("g1".to_string(), grant);

    let mut command = RemoteCommand {
        kind: CommandKind::ShellExec,
        exec_mode: Some(ShellExecMode::ArgvExec),
        argv: Some(vec![pwd_argv_program().to_string()]),
        ..Default::default()
    };
    let executor = Arc::new(RemoteInvokeExecutor::new("127.0.0.1", 18080));

    let reason = resolve_shell_command_policy_for_grant(&mut command, &grants, "g1", &executor);
    assert!(reason.is_none());
    assert_eq!(command.policy_id.as_deref(), Some("pwd-argv"));
}

#[test]
fn test_has_usable_grant_crypto_requires_matching_local_material() {
    let grant = GrantInfo {
        grant_id: "grant-1".to_string(),
        caller_ephemeral_pub: Some("caller-epk".to_string()),
        client_ephemeral_pub: Some("client-epk".to_string()),
        ..make_active_grant("grant-1", GrantMode::Permanent)
    };
    let mut grant_crypto = HashMap::new();

    assert!(!has_usable_grant_crypto(&grant_crypto, &grant));

    grant_crypto.insert(
        "grant-1".to_string(),
        GrantCryptoMaterial {
            shared_secret: vec![1, 2, 3],
            caller_ephemeral_pub: "caller-epk".to_string(),
            client_ephemeral_pub: "client-epk".to_string(),
            caller_long_term_fp: String::new(),
            peer_binding_fp: String::new(),
        },
    );
    assert!(has_usable_grant_crypto(&grant_crypto, &grant));

    grant_crypto.insert(
        "grant-1".to_string(),
        GrantCryptoMaterial {
            shared_secret: vec![1, 2, 3],
            caller_ephemeral_pub: "other-caller".to_string(),
            client_ephemeral_pub: "client-epk".to_string(),
            caller_long_term_fp: String::new(),
            peer_binding_fp: String::new(),
        },
    );
    assert!(!has_usable_grant_crypto(&grant_crypto, &grant));
}
