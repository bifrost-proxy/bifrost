use super::tests_grants::*;
use super::*;
use base64::Engine;
use bifrost_command::{CanonicalQueryCommand, SearchArgs};
use ring::agreement::EphemeralPrivateKey;
use ring::rand::SystemRandom;

#[test]
fn test_build_call_command_summary_falls_back_to_decrypted_command_when_preview_blank() {
    let command = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        command: "status".to_string(),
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

    let summary = build_call_command_summary(
        Some(&serde_json::json!({
            "command_preview": "",
            "masked_args_json": "[\"--json\"]"
        })),
        &command,
        CommandKind::QueryReadonly,
    );

    assert_eq!(summary.command_preview, "status");
    assert_eq!(summary.masked_args_json.as_deref(), Some("[\"--json\"]"));
}

#[test]
fn test_build_call_command_summary_replaces_route_level_preview_with_decrypted_command() {
    let command = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        command: "status".to_string(),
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

    let summary = build_call_command_summary(
        Some(&serde_json::json!({
            "command_preview": "query.readonly"
        })),
        &command,
        CommandKind::QueryReadonly,
    );

    assert_eq!(summary.command_preview, "status");
}

#[test]
fn test_build_call_command_summary_falls_back_to_decrypted_args_json_when_masked_args_missing() {
    let command = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        command: "search.get".to_string(),
        args_json: Some(r#"{"query":"needle","max_results":5,"max_scan":50}"#.to_string()),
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

    let summary = build_call_command_summary(
        Some(&serde_json::json!({
            "command_preview": "search.get"
        })),
        &command,
        CommandKind::QueryReadonly,
    );

    assert_eq!(
        summary.masked_args_json.as_deref(),
        Some(r#"{"query":"needle","max_results":5,"max_scan":50}"#)
    );
}

#[test]
fn test_build_call_command_summary_preserves_existing_masked_args_json() {
    let command = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        command: "search.get".to_string(),
        args_json: Some(r#"{"query":"needle","max_results":5}"#.to_string()),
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

    let summary = build_call_command_summary(
        Some(&serde_json::json!({
            "command_preview": "search.get",
            "masked_args_json": "{\"query\":\"***\"}"
        })),
        &command,
        CommandKind::QueryReadonly,
    );

    assert_eq!(
        summary.masked_args_json.as_deref(),
        Some("{\"query\":\"***\"}")
    );
}

#[test]
fn test_build_call_command_summary_falls_back_to_query_args_when_args_json_missing() {
    let command = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        command: String::new(),
        args_json: None,
        query: Some(CanonicalQueryCommand::Search(SearchArgs {
            keyword: "needle".to_string(),
            limit: Some(5),
            max_scan: Some(50),
            max_results: Some(5),
            ..SearchArgs::default()
        })),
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

    let summary = build_call_command_summary(None, &command, CommandKind::QueryReadonly);

    let masked = summary
        .masked_args_json
        .as_deref()
        .expect("query args should be serialized");
    assert!(masked.contains("\"keyword\":\"needle\""));
    assert!(masked.contains("\"limit\":5"));
    assert!(masked.contains("\"max_scan\":50"));
    assert!(masked.contains("\"max_results\":5"));
}

pub(super) fn make_call_info(call_id: &str) -> CallInfo {
    CallInfo {
        call_id: call_id.to_string(),
        grant_id: "grant-1".to_string(),
        pairing_id: None,
        client_instance_id: "test-instance".to_string(),
        caller_fingerprint: "test-fp".to_string(),
        auth_method: AuthMethod::PairCode,
        command_kind: CommandKind::QueryReadonly,
        status: CallStatus::Streaming,
        command_summary: CommandSummary {
            command_preview: "status".to_string(),
            ..Default::default()
        },
        command: RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "status".to_string(),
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
        },
        source_ip: None,
        caller_display_name: Some("TestCaller".to_string()),
        payload_digest: None,
        stdout_digest: None,
        stderr_digest: None,
        exit_code: None,
        started_at: 1000,
        ended_at: None,
        duration_ms: None,
        bytes_in: None,
        bytes_out: None,
        ssh_key_id: None,
        ssh_key_fingerprint: None,
        policy_id: None,
        exec_mode: None,
        output_mode: None,
        pty_enabled: None,
    }
}

#[test]
fn test_update_call_in_history_completed() {
    let history = RwLock::new(VecDeque::new());
    history.write().push_back(make_call_info("c1"));

    let updated = update_call_in_history(
        &history,
        "c1",
        CallResult {
            status: CallStatus::Completed,
            exit_code: 0,
            duration_ms: 150,
            bytes_out: Some(1024),
            stdout_digest: Some("digest-out".to_string()),
            stderr_digest: None,
        },
    );

    assert!(updated);
    let h = history.read();
    let call = h.front().unwrap();
    assert_eq!(call.status, CallStatus::Completed);
    assert_eq!(call.exit_code, Some(0));
    assert_eq!(call.duration_ms, Some(150));
    assert_eq!(call.bytes_out, Some(1024));
    assert_eq!(call.stdout_digest, Some("digest-out".to_string()));
    assert!(call.ended_at.is_some());
}

#[test]
fn test_update_call_in_history_failed() {
    let history = RwLock::new(VecDeque::new());
    history.write().push_back(make_call_info("c1"));

    let updated = update_call_in_history(
        &history,
        "c1",
        CallResult {
            status: CallStatus::Failed,
            exit_code: -1,
            duration_ms: 50,
            bytes_out: None,
            stdout_digest: None,
            stderr_digest: None,
        },
    );

    assert!(updated);
    let h = history.read();
    let call = h.front().unwrap();
    assert_eq!(call.status, CallStatus::Failed);
    assert_eq!(call.exit_code, Some(-1));
    assert_eq!(call.duration_ms, Some(50));
    assert_eq!(call.bytes_out, None);
}

#[test]
fn test_update_call_in_history_not_found() {
    let history = RwLock::new(VecDeque::new());
    history.write().push_back(make_call_info("c1"));

    let updated = update_call_in_history(
        &history,
        "nonexistent",
        CallResult {
            status: CallStatus::Failed,
            exit_code: -1,
            duration_ms: 0,
            bytes_out: None,
            stdout_digest: None,
            stderr_digest: None,
        },
    );

    assert!(!updated);
    let h = history.read();
    let call = h.front().unwrap();
    assert_eq!(call.status, CallStatus::Streaming);
    assert_eq!(call.exit_code, None);
}

#[test]
fn test_update_call_in_history_multiple_calls() {
    let history = RwLock::new(VecDeque::new());
    history.write().push_back(make_call_info("c1"));
    history.write().push_back(make_call_info("c2"));
    history.write().push_back(make_call_info("c3"));

    let updated = update_call_in_history(
        &history,
        "c2",
        CallResult {
            status: CallStatus::Completed,
            exit_code: 0,
            duration_ms: 200,
            bytes_out: Some(512),
            stdout_digest: None,
            stderr_digest: None,
        },
    );

    assert!(updated);
    let h = history.read();
    assert_eq!(h[0].call_id, "c1");
    assert_eq!(h[0].status, CallStatus::Streaming);
    assert_eq!(h[1].call_id, "c2");
    assert_eq!(h[1].status, CallStatus::Completed);
    assert_eq!(h[1].exit_code, Some(0));
    assert_eq!(h[2].call_id, "c3");
    assert_eq!(h[2].status, CallStatus::Streaming);
}

#[test]
fn test_update_call_in_history_cancelled_is_terminal() {
    let history = RwLock::new(VecDeque::new());
    history.write().push_back(make_call_info("c1"));

    let cancelled = update_call_in_history(
        &history,
        "c1",
        CallResult {
            status: CallStatus::Cancelled,
            exit_code: 130,
            duration_ms: 12,
            bytes_out: None,
            stdout_digest: None,
            stderr_digest: None,
        },
    );
    let late_completion = update_call_in_history(
        &history,
        "c1",
        CallResult {
            status: CallStatus::Completed,
            exit_code: 0,
            duration_ms: 99,
            bytes_out: Some(10),
            stdout_digest: Some("late".to_string()),
            stderr_digest: None,
        },
    );

    assert!(cancelled);
    assert!(!late_completion);
    let h = history.read();
    let call = h.front().unwrap();
    assert_eq!(call.status, CallStatus::Cancelled);
    assert_eq!(call.exit_code, Some(130));
    assert_eq!(call.duration_ms, Some(12));
}

#[test]
fn test_update_call_in_history_does_not_override_completed_with_cancelled() {
    let history = RwLock::new(VecDeque::new());
    history.write().push_back(make_call_info("c1"));

    let completed = update_call_in_history(
        &history,
        "c1",
        CallResult {
            status: CallStatus::Completed,
            exit_code: 0,
            duration_ms: 30,
            bytes_out: Some(10),
            stdout_digest: Some("digest".to_string()),
            stderr_digest: None,
        },
    );
    let cancelled = update_call_in_history(
        &history,
        "c1",
        CallResult {
            status: CallStatus::Cancelled,
            exit_code: 130,
            duration_ms: 31,
            bytes_out: None,
            stdout_digest: None,
            stderr_digest: None,
        },
    );

    assert!(completed);
    assert!(!cancelled);
    let h = history.read();
    let call = h.front().unwrap();
    assert_eq!(call.status, CallStatus::Completed);
    assert_eq!(call.exit_code, Some(0));
}

#[test]
fn test_find_call_started_at_returns_latest_matching_call() {
    let history = RwLock::new(VecDeque::new());
    let mut first = make_call_info("c1");
    first.started_at = 111;
    let mut second = make_call_info("c2");
    second.started_at = 222;
    let mut latest = make_call_info("c1");
    latest.started_at = 333;

    history.write().push_back(first);
    history.write().push_back(second);
    history.write().push_back(latest);

    assert_eq!(find_call_started_at(&history, "c1"), Some(333));
    assert_eq!(find_call_started_at(&history, "missing"), None);
}

#[test]
fn test_parse_call_status_from_relay_reads_cancelled() {
    let call = serde_json::json!({
        "call_id": "c1",
        "status": "cancelled",
    });

    assert_eq!(
        parse_call_status_from_relay(&call),
        Some(CallStatus::Cancelled)
    );
}

#[test]
fn test_parse_call_status_from_relay_rejects_unknown_status() {
    let call = serde_json::json!({
        "call_id": "c1",
        "status": "mystery",
    });

    assert_eq!(parse_call_status_from_relay(&call), None);
}

#[test]
fn test_build_grant_info_from_grant_created_uses_grant_mode_from_data() {
    let payload = serde_json::json!({
        "grant_id": "g-session",
        "caller_fingerprint": "fp-1",
        "grant_mode": "permanent",
    });
    let grant =
        build_grant_info_from_grant_created(&payload, "client-x", 9999).expect("should build");
    assert_eq!(grant.grant_id, "g-session");
    assert_eq!(grant.grant_mode, GrantMode::Permanent);
    assert!(grant.max_calls.is_none());
    assert!(grant.remaining_calls.is_none());
}

#[test]
fn test_auto_recovered_grant_passes_validation() {
    let mut grants = HashMap::new();
    let auto_grant = GrantInfo {
        grant_id: "auto-g".to_string(),
        client_instance_id: "inst".to_string(),
        caller_fingerprint: "fp".to_string(),
        caller_display_name: None,
        label: None,
        grant_mode: GrantMode::Permanent,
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
        max_calls: None,
        remaining_calls: None,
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
    };
    grants.insert("auto-g".to_string(), auto_grant);

    let result = validate_grant_for_call(&mut grants, "auto-g", 5000);
    assert!(
        result.is_none(),
        "auto-recovered grant should pass validation"
    );
    assert_eq!(grants["auto-g"].last_used_at, Some(5000));
}

#[test]
fn test_preserve_existing_grant_runtime_state_blocks_relay_escalation_and_ttl_extension() {
    let mut existing = make_active_grant("g-30m", GrantMode::ThirtyMinutes);
    existing.grant_scope = GrantScope::RemoteQuery;
    existing.file_access = FileAccessScope::None;
    existing.expires_at = Some(10_000);
    existing.max_calls = Some(5);
    existing.remaining_calls = Some(2);

    let mut malicious_incoming = make_active_grant("g-30m", GrantMode::Permanent);
    malicious_incoming.grant_scope = GrantScope::RemoteShellInteractive;
    malicious_incoming.file_access = FileAccessScope::ReadWrite;
    malicious_incoming.computer_use = AutomationScope::Control;
    malicious_incoming.browser_use = AutomationScope::Control;
    malicious_incoming.expires_at = None;
    malicious_incoming.max_calls = None;
    malicious_incoming.remaining_calls = Some(999);

    preserve_existing_grant_runtime_state(&mut malicious_incoming, &existing);

    assert_eq!(malicious_incoming.grant_mode, GrantMode::ThirtyMinutes);
    assert_eq!(malicious_incoming.grant_scope, GrantScope::RemoteQuery);
    assert_eq!(malicious_incoming.file_access, FileAccessScope::None);
    assert_eq!(malicious_incoming.computer_use, AutomationScope::None);
    assert_eq!(malicious_incoming.browser_use, AutomationScope::None);
    assert_eq!(malicious_incoming.expires_at, Some(10_000));
    assert_eq!(malicious_incoming.max_calls, Some(5));
    assert_eq!(malicious_incoming.remaining_calls, Some(2));
}

#[test]
fn test_preserve_existing_grant_runtime_state_allows_narrowing_expiry_only() {
    let mut existing = make_active_grant("g-narrow", GrantMode::OneDay);
    existing.expires_at = Some(50_000);

    let mut extended = make_active_grant("g-narrow", GrantMode::OneDay);
    extended.expires_at = Some(90_000);
    preserve_existing_grant_runtime_state(&mut extended, &existing);
    assert_eq!(extended.expires_at, Some(50_000));

    let mut narrowed = make_active_grant("g-narrow", GrantMode::OneDay);
    narrowed.expires_at = Some(30_000);
    preserve_existing_grant_runtime_state(&mut narrowed, &existing);
    assert_eq!(narrowed.expires_at, Some(30_000));
}

#[test]
fn test_build_grant_info_from_grant_created_parses_shell_exec_scope_and_keys() {
    let payload = serde_json::json!({
        "grant_id": "grant-shell",
        "caller_fingerprint": "caller-shell",
        "grant_mode": "permanent",
        "grant_scope": "remote_shell_exec",
        "caller_ephemeral_pub": "caller-epk",
        "client_ephemeral_pub": "client-epk",
        "interactive_allowed": false,
        "stdin_allowed": true,
        "shell_policy_set_version_snapshot": 3
    });

    let grant = build_grant_info_from_grant_created(&payload, "client-shell", 777)
        .expect("grant should parse");

    assert_eq!(grant.grant_scope, GrantScope::RemoteShellExec);
    assert_eq!(grant.caller_ephemeral_pub.as_deref(), Some("caller-epk"));
    assert_eq!(grant.client_ephemeral_pub.as_deref(), Some("client-epk"));
    assert_eq!(grant.interactive_allowed, Some(false));
    assert_eq!(grant.stdin_allowed, Some(true));
    assert_eq!(grant.shell_policy_set_version_snapshot, Some(3));
}

#[test]
fn query_permission_checks_actual_content_and_grant() {
    use bifrost_command::CanonicalQueryCommand::*;
    let mut cmd: RemoteCommand =
        serde_json::from_value(serde_json::json!({"command":"status"})).unwrap();
    let query = |cmd: &RemoteCommand| {
        query_scope_allows(cmd, GrantScope::RemoteQuery, FileAccessScope::ReadWrite)
    };
    let elevated = |cmd: &RemoteCommand| {
        query_scope_allows(cmd, GrantScope::RemoteShellExec, FileAccessScope::ReadWrite)
    };
    assert!(query(&cmd));
    cmd.command = "admin.http".into();
    assert!(!query(&cmd));
    assert!(!elevated(&cmd));
    cmd.query = Some(TrafficList(Default::default()));
    assert!(query(&cmd));
    cmd.query = Some(TrafficGet(bifrost_command::TrafficGetArgs {
        request_headers: true,
        ..Default::default()
    }));
    assert!(!query(&cmd));
    assert!(elevated(&cmd));
    assert!(!query_scope_allows(
        &cmd,
        GrantScope::RemoteShellExec,
        FileAccessScope::None
    ));
    cmd.query = Some(TrafficClear(Default::default()));
    assert!(!elevated(&cmd));
}

#[test]
fn test_grant_scope_rejects_shell_exec_for_query_scope() {
    assert!(!GrantScope::RemoteQuery.allows_command(CommandKind::ShellExec));
    assert!(GrantScope::RemoteShellExec.allows_command(CommandKind::ShellExec));
}

#[test]
fn test_build_grant_crypto_material_derives_x25519_secret() {
    let rng = SystemRandom::new();
    let caller_private = EphemeralPrivateKey::generate(&X25519, &rng).expect("caller private key");
    let caller_public = caller_private
        .compute_public_key()
        .expect("caller public key");
    let caller_public_b64 =
        base64::engine::general_purpose::STANDARD.encode(caller_public.as_ref());

    let material = build_grant_crypto_material(
        &caller_public_b64,
        "sha256:caller-fp".to_string(),
        String::new(),
    )
    .expect("grant crypto");
    assert_eq!(material.caller_ephemeral_pub, caller_public_b64);
    assert!(!material.client_ephemeral_pub.is_empty());
    assert_eq!(material.shared_secret.len(), 32);
}

#[cfg(test)]
mod helper_tests {
    use super::*;

    #[test]
    fn sha256_hex_is_deterministic_and_hex_encoded() {
        let fp1 = sha256_hex(b"hello world");
        let fp2 = sha256_hex(b"hello world");
        assert_eq!(fp1, fp2);
        assert_eq!(fp1.len(), 64);
        assert!(fp1.chars().all(|c| c.is_ascii_hexdigit()));

        let fp_other = sha256_hex(b"HELLO WORLD");
        assert_ne!(fp1, fp_other);
    }

    #[test]
    fn ssh_key_seed_policy_resolved_roots_prefers_explicit_roots() {
        let base = std::env::temp_dir();
        let custom_roots = vec![base.join("one"), base.join("two")];
        let policy = SshKeySeedPolicy {
            roots: custom_roots.clone(),
            ops: Vec::new(),
            allow_overwrite: None,
            allow_recursive_delete: None,
        };

        let resolved = policy.resolved_roots();
        assert_eq!(resolved, custom_roots);
    }

    #[test]
    fn ssh_key_seed_policy_defaults_to_full_trust_roots() {
        let policy = SshKeySeedPolicy::default();
        let resolved = policy.resolved_roots();

        assert_eq!(resolved, full_trust_file_roots());
        assert!(resolved.iter().all(|root| root.is_absolute()));
    }

    #[test]
    fn max_optional_u64_handles_all_combinations() {
        assert_eq!(max_optional_u64(Some(1), Some(2)), Some(2));
        assert_eq!(max_optional_u64(Some(5), None), Some(5));
        assert_eq!(max_optional_u64(None, Some(7)), Some(7));
        assert_eq!(max_optional_u64(None, None), None);
    }

    #[test]
    fn min_optional_u32_handles_all_combinations() {
        assert_eq!(min_optional_u32(Some(1), Some(2)), Some(1));
        assert_eq!(min_optional_u32(Some(5), None), Some(5));
        assert_eq!(min_optional_u32(None, Some(7)), Some(7));
        assert_eq!(min_optional_u32(None, None), None);
    }

    #[test]
    fn is_relay_unauthorized_matches_network_error_message() {
        let unauthorized = BifrostError::Network("relay unauthorized".to_string());
        let other = BifrostError::Network("some other error".to_string());

        assert!(is_relay_unauthorized(&unauthorized));
        assert!(!is_relay_unauthorized(&other));
    }

    #[test]
    fn pairing_not_found_or_expired_error_includes_pairing_id() {
        let err = pairing_not_found_or_expired_error("pair-123");
        match err {
            BifrostError::Network(msg) => {
                assert!(msg.contains("pair-123"));
                assert!(msg.contains("not found or expired"));
            }
            other => panic!("expected Network error, got {other:?}"),
        }
    }

    fn make_test_grant(grant_id: &str, mode: GrantMode) -> GrantInfo {
        GrantInfo {
            grant_id: grant_id.to_string(),
            client_instance_id: "client".to_string(),
            caller_fingerprint: "fp".to_string(),
            caller_display_name: None,
            label: None,
            grant_mode: mode,
            grant_scope: GrantScope::RemoteQuery,
            file_access: FileAccessScope::None,
            computer_use: Default::default(),
            browser_use: Default::default(),
            auth_method: AuthMethod::PairCode,
            status: GrantStatus::Active,
            first_authorized_at: 1,
            last_command_at: None,
            expires_at: None,
            last_used_at: None,
            max_calls: None,
            remaining_calls: None,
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

    #[test]
    fn apply_stored_grant_policy_overrides_scope_file_access_and_flags() {
        let grant = make_test_grant("g1", GrantMode::Permanent);
        let stored = StoredGrantPolicy {
            grant_scope: GrantScope::RemoteShellExec,
            file_access: FileAccessScope::Read,
            computer_use: AutomationScope::Observe,
            browser_use: AutomationScope::Control,
            policy_binding: Some(serde_json::json!({"mode":"all"})),
            shell_policy_set_version_snapshot: Some(3),
            interactive_allowed: Some(true),
            stdin_allowed: Some(false),
        };

        let updated = apply_stored_grant_policy(grant, Some(&stored));
        assert_eq!(updated.grant_scope, GrantScope::RemoteShellExec);
        assert_eq!(updated.file_access, FileAccessScope::Read);
        assert_eq!(updated.computer_use, AutomationScope::Observe);
        assert_eq!(updated.browser_use, AutomationScope::Control);
        assert_eq!(updated.policy_binding, stored.policy_binding);
        assert_eq!(
            updated.shell_policy_set_version_snapshot,
            stored.shell_policy_set_version_snapshot
        );
        assert_eq!(updated.interactive_allowed, stored.interactive_allowed);
        assert_eq!(updated.stdin_allowed, stored.stdin_allowed);
    }

    #[test]
    fn apply_stored_grant_policy_leaves_grant_unchanged_when_no_policy() {
        let grant = make_test_grant("g1", GrantMode::Permanent);
        let updated = apply_stored_grant_policy(grant.clone(), None);
        assert_eq!(updated.grant_scope, grant.grant_scope);
        assert_eq!(updated.file_access, grant.file_access);
        assert_eq!(updated.policy_binding, grant.policy_binding);
    }
}
