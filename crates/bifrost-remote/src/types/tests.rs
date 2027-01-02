use super::*;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};

#[test]
fn test_remote_invoke_default_max_records_is_capped_at_1000() {
    assert_eq!(RemoteInvokeConfig::default().max_records, 1_000);
}

#[test]
fn test_remote_invoke_default_pair_code_ttl_is_600_secs() {
    assert_eq!(RemoteInvokeConfig::default().pair_code_ttl_secs, 600);

    let from_missing: RemoteInvokeConfig = serde_json::from_value(serde_json::json!({
        "relay_url": "https://relay.example.com"
    }))
    .expect("deserialize config without pair_code_ttl_secs");
    assert_eq!(from_missing.pair_code_ttl_secs, 600);

    let from_custom: RemoteInvokeConfig = serde_json::from_value(serde_json::json!({
        "relay_url": "https://relay.example.com",
        "pair_code_ttl_secs": 900
    }))
    .expect("deserialize config with custom pair_code_ttl_secs");
    assert_eq!(from_custom.pair_code_ttl_secs, 900);
}

#[test]
fn test_publish_pair_code_request_serializes_ttl_and_keeps_backward_compat() {
    let with_ttl = PublishPairCodeRequest {
        client_instance_id: "inst-1".to_string(),
        pair_code: "123456".to_string(),
        expires_at: 1_700_000_600_000,
        ttl: Some(600),
        discovery_session_id: Some("sess-1".to_string()),
    };
    let serialized = serde_json::to_value(&with_ttl).expect("serialize with ttl");
    assert_eq!(serialized["client_instance_id"], "inst-1");
    assert_eq!(serialized["pair_code"], "123456");
    assert_eq!(serialized["expires_at"], 1_700_000_600_000_u64);
    assert_eq!(serialized["ttl"], 600);
    assert_eq!(serialized["discovery_session_id"], "sess-1");

    let without_ttl = PublishPairCodeRequest {
        client_instance_id: "inst-1".to_string(),
        pair_code: "123456".to_string(),
        expires_at: 1_700_000_600_000,
        ttl: None,
        discovery_session_id: None,
    };
    let serialized_none = serde_json::to_value(&without_ttl).expect("serialize without ttl");
    assert!(serialized_none.get("ttl").is_none());
    assert!(serialized_none.get("discovery_session_id").is_none());

    let legacy: PublishPairCodeRequest = serde_json::from_value(serde_json::json!({
        "client_instance_id": "inst-1",
        "pair_code": "123456",
        "expires_at": 1_700_000_600_000_u64
    }))
    .expect("deserialize legacy payload without ttl");
    assert_eq!(legacy.ttl, None);
    assert_eq!(legacy.expires_at, 1_700_000_600_000);
}

#[test]
fn test_grant_scope_rejects_legacy_remote_invoke_string() {
    let scope = serde_json::from_value::<GrantScope>(serde_json::Value::String(
        "remote_invoke".to_string(),
    ));
    assert!(scope.is_err());
}

#[test]
fn test_file_access_scope_allows_file_commands() {
    // FileAccessScope::None blocks file commands
    assert!(!FileAccessScope::None.allows_command(CommandKind::File));
    // FileAccessScope::Read allows file commands
    assert!(FileAccessScope::Read.allows_command(CommandKind::File));
    // FileAccessScope::ReadWrite allows file commands
    assert!(FileAccessScope::ReadWrite.allows_command(CommandKind::File));
    // File access does not affect non-file commands
    assert!(!FileAccessScope::ReadWrite.allows_command(CommandKind::ShellExec));
    assert!(!FileAccessScope::ReadWrite.allows_command(CommandKind::QueryReadonly));
}

#[test]
fn test_grant_scope_allows_query_for_all_levels() {
    assert!(GrantScope::RemoteQuery.allows_command(CommandKind::QueryReadonly));
    assert!(GrantScope::RemoteShellExec.allows_command(CommandKind::QueryReadonly));
    assert!(GrantScope::RemoteShellInteractive.allows_command(CommandKind::QueryReadonly));
}

#[test]
fn test_grant_scope_does_not_allow_file_for_shell_scopes() {
    // Shell scopes should NOT allow file commands (file_access handles that).
    assert!(!GrantScope::RemoteQuery.allows_command(CommandKind::File));
    assert!(!GrantScope::RemoteShellExec.allows_command(CommandKind::File));
    assert!(!GrantScope::RemoteShellInteractive.allows_command(CommandKind::File));
}

#[test]
fn test_scope_allows_command_combined() {
    // Shell interactive + file read_write = full access
    assert!(scope_allows_command(
        GrantScope::RemoteShellInteractive,
        FileAccessScope::ReadWrite,
        CommandKind::QueryReadonly
    ));
    assert!(scope_allows_command(
        GrantScope::RemoteShellInteractive,
        FileAccessScope::ReadWrite,
        CommandKind::ShellExec
    ));
    assert!(scope_allows_command(
        GrantScope::RemoteShellInteractive,
        FileAccessScope::ReadWrite,
        CommandKind::File
    ));
    assert!(scope_allows_command(
        GrantScope::RemoteShellInteractive,
        FileAccessScope::ReadWrite,
        CommandKind::PowerMgmt
    ));

    // Query only + no file = minimal access
    assert!(scope_allows_command(
        GrantScope::RemoteQuery,
        FileAccessScope::None,
        CommandKind::QueryReadonly
    ));
    assert!(!scope_allows_command(
        GrantScope::RemoteQuery,
        FileAccessScope::None,
        CommandKind::ShellExec
    ));
    assert!(!scope_allows_command(
        GrantScope::RemoteQuery,
        FileAccessScope::None,
        CommandKind::File
    ));

    // Shell exec + file read = shell + read-only file
    assert!(scope_allows_command(
        GrantScope::RemoteShellExec,
        FileAccessScope::Read,
        CommandKind::File
    ));

    // Orthogonal Computer Use and Browser Use scopes
    assert!(!scope_allows_command_with_automation(
        GrantScope::RemoteShellInteractive,
        FileAccessScope::ReadWrite,
        AutomationScope::None,
        AutomationScope::None,
        CommandKind::ComputerUse
    ));
    assert!(scope_allows_command_with_automation(
        GrantScope::RemoteQuery,
        FileAccessScope::None,
        AutomationScope::Observe,
        AutomationScope::None,
        CommandKind::ComputerUse
    ));
    assert!(!scope_allows_command_with_automation(
        GrantScope::RemoteQuery,
        FileAccessScope::None,
        AutomationScope::Observe,
        AutomationScope::None,
        CommandKind::BrowserUse
    ));
    assert!(scope_allows_command_with_automation(
        GrantScope::RemoteQuery,
        FileAccessScope::None,
        AutomationScope::None,
        AutomationScope::Control,
        CommandKind::BrowserUse
    ));
    assert_eq!(CommandKind::ComputerUse.as_str(), "computer.use");
    assert_eq!(CommandKind::BrowserUse.as_str(), "browser.use");
    assert!(scope_allows_command(
        GrantScope::RemoteShellExec,
        FileAccessScope::Read,
        CommandKind::ShellExec
    ));
}

#[test]
fn test_remote_command_defaults_to_query_readonly() {
    let command: RemoteCommand = serde_json::from_value(serde_json::json!({
        "command": "status"
    }))
    .expect("command should deserialize");
    assert_eq!(command.kind, CommandKind::QueryReadonly);
    assert_eq!(command.summary_label(), "status");
}

#[test]
fn test_remote_command_supports_shell_exec_shape() {
    let command: RemoteCommand = serde_json::from_value(serde_json::json!({
        "kind": "shell.exec",
        "policy_id": "deploy-api",
        "exec_mode": "argv_exec",
        "argv": ["./scripts/deploy.sh", "--env", "prod"],
        "cwd": "/srv/api",
        "env": {
            "NODE_ENV": "production"
        },
        "stdin_mode": "none",
        "timeout_ms": 600000,
        "pty": {
            "enabled": false
        },
        "output_mode": "split_streams"
    }))
    .expect("shell command should deserialize");

    assert_eq!(command.kind, CommandKind::ShellExec);
    assert_eq!(command.exec_mode, Some(ShellExecMode::ArgvExec));
    assert_eq!(command.policy_id.as_deref(), Some("deploy-api"));
    assert_eq!(
        command.argv,
        Some(vec![
            "./scripts/deploy.sh".to_string(),
            "--env".to_string(),
            "prod".to_string()
        ])
    );
    assert_eq!(command.pty.as_ref().map(|pty| pty.enabled), Some(false));
}

#[test]
fn test_encrypted_envelope_v2_populates_aad() {
    let envelope = EncryptedEnvelope::v2(
        "call-1".to_string(),
        7,
        FrameDirection::ClientToCaller,
        "cipher".to_string(),
        Some("stdout".to_string()),
        Some(CommandKind::ShellExec),
        Some(GrantScope::RemoteShellExec),
    );

    assert_eq!(envelope.version, 2);
    let aad = envelope.aad.expect("aad should exist");
    assert_eq!(aad.version, 2);
    assert_eq!(aad.call_id, "call-1");
    assert_eq!(aad.seq, 7);
    assert_eq!(aad.frame_type.as_deref(), Some("stdout"));
    assert_eq!(aad.command_kind, Some(CommandKind::ShellExec));
    assert_eq!(aad.grant_scope, Some(GrantScope::RemoteShellExec));
}

#[test]
fn test_derive_call_session_key_is_stable() {
    let first = derive_call_session_key(
        b"shared-secret",
        "call-1",
        Some("Y2FsbGVyLXB1Yg=="),
        Some("Y2xpZW50LXB1Yg=="),
        "",
        "",
    )
    .expect("first key");
    let second = derive_call_session_key(
        b"shared-secret",
        "call-1",
        Some("Y2FsbGVyLXB1Yg=="),
        Some("Y2xpZW50LXB1Yg=="),
        "",
        "",
    )
    .expect("second key");
    let other = derive_call_session_key(
        b"shared-secret",
        "call-2",
        Some("Y2FsbGVyLXB1Yg=="),
        Some("Y2xpZW50LXB1Yg=="),
        "",
        "",
    )
    .expect("other key");

    assert_eq!(first, second);
    assert_ne!(first, other);
}

#[test]
fn test_decrypt_remote_command_payload_roundtrip() {
    let session_key = derive_call_session_key(
        b"shared-secret",
        "call-crypto",
        Some("caller-ephemeral"),
        Some("client-ephemeral"),
        "",
        "",
    )
    .expect("session key");
    let aad = EnvelopeAad {
        version: 2,
        call_id: "call-crypto".to_string(),
        seq: 0,
        direction: FrameDirection::CallerToClient,
        token_hash: None,
        frame_type: Some("command".to_string()),
        command_kind: Some(CommandKind::QueryReadonly),
        grant_scope: Some(GrantScope::RemoteQuery),
        sender_key_id: None,
        metadata: None,
    };
    let command = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        command: "status".to_string(),
        args_json: Some(r#"{"limit":5}"#.to_string()),
        ..Default::default()
    };
    let plaintext = serde_json::to_vec(&command).expect("serialize command");

    let engine = base64::engine::general_purpose::STANDARD;
    let nonce_bytes = [7u8; 12];
    let mut in_out = plaintext.clone();
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, &session_key).expect("unbound key");
    let key = LessSafeKey::new(unbound);
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(serde_json::to_vec(&aad).expect("serialize aad")),
            &mut in_out,
        )
        .expect("seal payload");

    let payload = EncryptedPayload {
        version: 2,
        nonce: engine.encode(nonce_bytes),
        ciphertext: engine.encode(in_out),
        tag: engine.encode(tag.as_ref()),
        aad: Some(aad.clone()),
    };

    let decrypted =
        decrypt_remote_command_payload(&payload, &session_key, aad).expect("decrypt payload");
    assert_eq!(decrypted.kind, CommandKind::QueryReadonly);
    assert_eq!(decrypted.command, "status");
    assert_eq!(decrypted.args_json.as_deref(), Some(r#"{"limit":5}"#));
}

#[test]
fn test_decrypt_remote_command_payload_without_aad_rejected() {
    let session_key = derive_open_call_session_key(
        b"shared-secret",
        "grant-crypto",
        Some("caller-ephemeral"),
        Some("client-ephemeral"),
        CommandKind::QueryReadonly,
        "",
        "",
    )
    .expect("session key");
    let command = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        command: "status".to_string(),
        args_json: Some(r#"{"limit":5}"#.to_string()),
        ..Default::default()
    };
    let payload =
        encrypt_encrypted_payload_without_aad(&command, &session_key, 2).expect("encrypt payload");
    let fallback_aad = EnvelopeAad {
        version: 2,
        call_id: "ignored".to_string(),
        seq: 0,
        direction: FrameDirection::CallerToClient,
        token_hash: None,
        frame_type: Some("command".to_string()),
        command_kind: Some(CommandKind::QueryReadonly),
        grant_scope: Some(GrantScope::RemoteQuery),
        sender_key_id: None,
        metadata: None,
    };

    let err = decrypt_remote_command_payload(&payload, &session_key, fallback_aad)
        .expect_err("missing aad must be rejected");
    assert!(err.to_string().contains("requires authenticated AAD"));
}

#[test]
fn test_client_registration_ssh_route_serializes_three_states() {
    let base = ClientRegistrationRequest {
        challenge_id: "challenge".to_string(),
        client_instance_id: "client".to_string(),
        client_long_term_pubkey: "pubkey".to_string(),
        device_name: "device".to_string(),
        platform: "macos".to_string(),
        bifrost_version: "0.0.0-test".to_string(),
        signature: "signature".to_string(),
        timestamp: 1_700_000_000,
        ssh_device_route: None,
    };

    let omitted = serde_json::to_value(&base).expect("serialize omitted route");
    assert!(omitted.get("ssh_device_route").is_none());

    let mut clear = base.clone();
    clear.ssh_device_route = Some(None);
    let clear = serde_json::to_value(&clear).expect("serialize clear route");
    assert!(clear
        .get("ssh_device_route")
        .is_some_and(|value| value.is_null()));

    let mut publish = base;
    publish.ssh_device_route = Some(Some(SshDeviceRoute {
        device_code: "BF-0123456789ABCDEF".to_string(),
        public_key_pem: "public-key".to_string(),
    }));
    let publish = serde_json::to_value(&publish).expect("serialize publish route");
    assert_eq!(
        publish
            .get("ssh_device_route")
            .and_then(|value| value.get("device_code"))
            .and_then(|value| value.as_str()),
        Some("BF-0123456789ABCDEF")
    );
}
