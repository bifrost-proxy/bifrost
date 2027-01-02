use super::crypto::counter_nonce;
use super::*;
use sha2::{Digest, Sha256};

#[test]
fn output_transport_roundtrip() {
    for t in [
        OutputTransport::Inline,
        OutputTransport::Streaming,
        OutputTransport::SideChannel,
    ] {
        let s = serde_json::to_string(&t).unwrap();
        let back: OutputTransport = serde_json::from_str(&s).unwrap();
        assert_eq!(t, back);
    }
}

#[test]
fn stream_frame_roundtrip() {
    let frames = vec![
        StreamFrame::Stdout {
            seq: 0,
            offset: 0,
            data_b64: "YQ==".into(),
        },
        StreamFrame::Stderr {
            seq: 7,
            offset: 0,
            data_b64: "Yg==".into(),
        },
        StreamFrame::Heartbeat {
            ts: 1_700_000_000_000,
            stdout_offset: Some(65536),
            stderr_offset: Some(0),
        },
        StreamFrame::Reconnect {
            reason: "relay-wall-clock".into(),
            stdout_offset: 65536,
            stderr_offset: 0,
        },
        StreamFrame::Ack {
            stdout_seq: Some(5),
            stderr_seq: None,
        },
        StreamFrame::Done {
            exit_code: 0,
            total_stdout: 123,
            total_stderr: 0,
            stdout_sha256: "deadbeef".into(),
            stderr_sha256: "cafe".into(),
            duration_ms: 12,
            stdout_object: None,
            stderr_object: None,
        },
        StreamFrame::Error {
            code: "policy.denied".into(),
            message: "nope".into(),
        },
    ];
    for f in frames {
        let s = serde_json::to_string(&f).unwrap();
        let back: StreamFrame = serde_json::from_str(&s).unwrap();
        assert_eq!(s, serde_json::to_string(&back).unwrap());
    }
}

#[test]
fn object_ref_roundtrip() {
    let r = ObjectRef {
        url: "https://store.example/abc".into(),
        size: 123,
        sha256: "beef".into(),
        expires_at: 1_700_000_000,
        content_type: Some("application/octet-stream".into()),
    };
    let s = serde_json::to_string(&r).unwrap();
    let back: ObjectRef = serde_json::from_str(&s).unwrap();
    assert_eq!(back.url, r.url);
    assert_eq!(back.size, r.size);
}

#[test]
fn features_negotiation() {
    let a = ProtocolFeatures::default();
    let b = ProtocolFeatures::default();
    assert!(a.negotiates_large_output(&b));
    assert_eq!(a.effective_max_frame_bytes(&b), 256 * 1024);
}

// ---- P1-A / P0-A security regression tests ---------------------------

const ED25519_SPKI_PREFIX: &[u8] = &[
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

fn spki_der_b64(raw_pub: &[u8]) -> String {
    let mut der = Vec::with_capacity(ED25519_SPKI_PREFIX.len() + raw_pub.len());
    der.extend_from_slice(ED25519_SPKI_PREFIX);
    der.extend_from_slice(raw_pub);
    base64::engine::general_purpose::STANDARD.encode(der)
}

fn gen_ed25519() -> (ring::signature::Ed25519KeyPair, String) {
    use ring::signature::{Ed25519KeyPair, KeyPair};
    let rng = ring::rand::SystemRandom::new();
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("gen pkcs8");
    let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("parse pkcs8");
    let pub_b64 = spki_der_b64(kp.public_key().as_ref());
    (kp, pub_b64)
}

#[test]
fn p1a_counter_nonce_is_deterministic_and_direction_separated() {
    // Determinism: same (direction, seq) -> identical nonce.
    assert_eq!(
        counter_nonce(FrameDirection::CallerToClient, 7),
        counter_nonce(FrameDirection::CallerToClient, 7)
    );
    // Seq is 8-byte big-endian in the low bytes.
    let n = counter_nonce(FrameDirection::CallerToClient, 0x0102_0304_0506_0708);
    assert_eq!(&n[..4], &[0, 0, 0, 0]);
    assert_eq!(&n[4..], &0x0102_0304_0506_0708u64.to_be_bytes());
    // Direction is encoded in the prefix so the two peers never collide.
    let c2s = counter_nonce(FrameDirection::CallerToClient, 42);
    let s2c = counter_nonce(FrameDirection::ClientToCaller, 42);
    assert_ne!(c2s, s2c);
    assert_eq!(&c2s[..4], &[0, 0, 0, 0]);
    assert_eq!(&s2c[..4], &[0, 0, 0, 1]);
    // Different seq -> different nonce within a direction.
    assert_ne!(
        counter_nonce(FrameDirection::ClientToCaller, 1),
        counter_nonce(FrameDirection::ClientToCaller, 2)
    );
}

#[test]
fn p1a_counter_encryptor_roundtrips_and_uses_counter_nonce() {
    let key = [7u8; 32];
    let payload = serde_json::json!({ "chunk": "hello-p1a" });
    let sealed =
        encrypt_encrypted_payload_counter(&payload, &key, 2, FrameDirection::ClientToCaller, 5)
            .expect("encrypt");
    // Nonce on the wire is the deterministic counter nonce.
    let nonce = base64::engine::general_purpose::STANDARD
        .decode(&sealed.nonce)
        .expect("decode nonce");
    assert_eq!(
        nonce,
        counter_nonce(FrameDirection::ClientToCaller, 5).to_vec()
    );
    // Roundtrip via the matching no-AAD decryptor.
    let decoded: serde_json::Value =
        decrypt_encrypted_payload_without_aad(&sealed, &key).expect("decrypt");
    assert_eq!(decoded, payload);
}

#[test]
fn p0a_ephemeral_signature_verifies_and_binds_key_roundtrip() {
    // Positive: caller signs its ephemeral pubkey; target verifies + pins fp,
    // then both derive the SAME channel-bound session key and roundtrip.
    let (caller_kp, caller_lt_b64) = gen_ed25519();
    let (_client_kp, client_lt_b64) = gen_ed25519();
    let caller_fp = fingerprint_long_term_pubkey(&caller_lt_b64).expect("caller fp");
    let client_fp = fingerprint_long_term_pubkey(&client_lt_b64).expect("client fp");

    let caller_eph = "oaNKFHB0HF2375h+0cywBEOqPbh1zUga5nvlpAaxhk0=";
    let payload = build_ephemeral_signature_payload(
        "binding-123",
        "caller-instance",
        &client_fp,
        caller_eph,
        1_700_000_000,
    );
    let sig = {
        let s = caller_kp.sign(payload.as_bytes());
        base64::engine::general_purpose::STANDARD.encode(s.as_ref())
    };
    // Verify succeeds and pinned fingerprint matches.
    verify_ephemeral_signature(&caller_lt_b64, payload.as_bytes(), &sig, Some(&caller_fp))
        .expect("verification should succeed");

    // Channel binding: identical fp order on both sides -> identical key.
    let shared = [0x11u8; 32];
    let call_id = "call-p0a";
    let key_target = derive_call_session_key(
        &shared,
        call_id,
        Some(caller_eph),
        Some("+28VjQSK28Z+0Ckn9lRCn/D1Lq84MyU9DZTO5X/oZHs="),
        &caller_fp,
        &client_fp,
    )
    .expect("target key");
    let key_caller = derive_call_session_key(
        &shared,
        call_id,
        Some(caller_eph),
        Some("+28VjQSK28Z+0Ckn9lRCn/D1Lq84MyU9DZTO5X/oZHs="),
        &caller_fp,
        &client_fp,
    )
    .expect("caller key");
    assert_eq!(key_target, key_caller);
    let msg = serde_json::json!({ "chunk": "bound" });
    let sealed =
        encrypt_encrypted_payload_counter(&msg, &key_caller, 2, FrameDirection::ClientToCaller, 1)
            .expect("encrypt");
    let got: serde_json::Value =
        decrypt_encrypted_payload_without_aad(&sealed, &key_target).expect("decrypt");
    assert_eq!(got, msg);

    // Wrong ephemeral pub -> different key (binding is effective).
    let key_other = derive_call_session_key(
        &shared,
        call_id,
        Some("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
        Some("+28VjQSK28Z+0Ckn9lRCn/D1Lq84MyU9DZTO5X/oZHs="),
        &caller_fp,
        &client_fp,
    )
    .expect("other key");
    assert_ne!(key_other, key_caller);
}

#[test]
fn p0a_ephemeral_signature_rejects_tamper_and_wrong_fingerprint() {
    let (caller_kp, caller_lt_b64) = gen_ed25519();
    let caller_fp = fingerprint_long_term_pubkey(&caller_lt_b64).expect("caller fp");
    let caller_eph = "oaNKFHB0HF2375h+0cywBEOqPbh1zUga5nvlpAaxhk0=";
    let payload = build_ephemeral_signature_payload(
        "binding-123",
        "caller-instance",
        "sha256:peerfp",
        caller_eph,
        1_700_000_000,
    );
    let sig = base64::engine::general_purpose::STANDARD
        .encode(caller_kp.sign(payload.as_bytes()).as_ref());

    // Negative 1: tampered payload (different ephemeral pub) fails.
    let tampered = build_ephemeral_signature_payload(
        "binding-123",
        "caller-instance",
        "sha256:peerfp",
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        1_700_000_000,
    );
    assert!(verify_ephemeral_signature(
        &caller_lt_b64,
        tampered.as_bytes(),
        &sig,
        Some(&caller_fp)
    )
    .is_err());

    // Negative 2: correct signature but wrong pinned fingerprint fails.
    assert!(verify_ephemeral_signature(
        &caller_lt_b64,
        payload.as_bytes(),
        &sig,
        Some("sha256:0000000000000000000000000000000000000000000000000000000000000000")
    )
    .is_err());

    // Negative 3: signature from a different key fails.
    let (_other_kp, other_lt_b64) = gen_ed25519();
    assert!(verify_ephemeral_signature(&other_lt_b64, payload.as_bytes(), &sig, None).is_err());
}

#[test]
fn f01_open_call_v3_random_nonce_strict_aad_and_freshness() {
    let shared = [0x42u8; 32];
    let caller_eph = "oaNKFHB0HF2375h+0cywBEOqPbh1zUga5nvlpAaxhk0=";
    let client_eph = "+28VjQSK28Z+0Ckn9lRCn/D1Lq84MyU9DZTO5X/oZHs=";
    let instance_id = "client-inst-v3";
    let caller_fp = "sha256:caller-fp-1";
    let peer_fp = "ssh-peer-fp-1";
    let call_nonce_1 = "caller-call-nonce-00000001";
    let call_nonce_2 = "caller-call-nonce-00000002";
    let now = 1_700_000_000_000u64;
    let cmd = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        command: "status".to_string(),
        args_json: Some(r#"{"secret":"value"}"#.to_string()),
        ..Default::default()
    };

    let p1 = encrypt_open_call_command_v3(
        &cmd,
        &shared,
        caller_eph,
        client_eph,
        instance_id,
        CommandKind::QueryReadonly,
        call_nonce_1,
        caller_fp,
        peer_fp,
        now,
    )
    .expect("encrypt v3 1");
    let p2 = encrypt_open_call_command_v3(
        &cmd,
        &shared,
        caller_eph,
        client_eph,
        instance_id,
        CommandKind::QueryReadonly,
        call_nonce_2,
        caller_fp,
        peer_fp,
        now,
    )
    .expect("encrypt v3 2");
    assert_eq!(p1.version, E2EE_PROTOCOL_VERSION);
    assert_ne!(p1.nonce, p2.nonce);

    let dec = decrypt_open_call_command_v3(
        &p1,
        &shared,
        caller_eph,
        client_eph,
        instance_id,
        CommandKind::QueryReadonly,
        caller_fp,
        peer_fp,
        now + 10_000,
    )
    .expect("decrypt v3");
    assert_eq!(dec.command.command, "status");
    assert_eq!(dec.caller_call_nonce, call_nonce_1);
    assert_eq!(dec.issued_at_ms, now);

    // Version downgrade rejected.
    let mut bad_ver = p1.clone();
    bad_ver.version = 2;
    assert!(decrypt_open_call_command_v3(
        &bad_ver,
        &shared,
        caller_eph,
        client_eph,
        instance_id,
        CommandKind::QueryReadonly,
        caller_fp,
        peer_fp,
        now,
    )
    .is_err());

    // Missing AAD rejected.
    let mut no_aad = p1.clone();
    no_aad.aad = None;
    assert!(decrypt_open_call_command_v3(
        &no_aad,
        &shared,
        caller_eph,
        client_eph,
        instance_id,
        CommandKind::QueryReadonly,
        caller_fp,
        peer_fp,
        now,
    )
    .is_err());

    // Mismatched outer command_kind or target instance_id rejected.
    assert!(decrypt_open_call_command_v3(
        &p1,
        &shared,
        caller_eph,
        client_eph,
        instance_id,
        CommandKind::ShellExec,
        caller_fp,
        peer_fp,
        now,
    )
    .is_err());
    assert!(decrypt_open_call_command_v3(
        &p1,
        &shared,
        caller_eph,
        client_eph,
        "other-instance",
        CommandKind::QueryReadonly,
        caller_fp,
        peer_fp,
        now,
    )
    .is_err());

    // All-zero nonce rejected.
    let mut zero_nonce = p1.clone();
    zero_nonce.nonce = base64::engine::general_purpose::STANDARD.encode([0u8; 12]);
    assert!(decrypt_open_call_command_v3(
        &zero_nonce,
        &shared,
        caller_eph,
        client_eph,
        instance_id,
        CommandKind::QueryReadonly,
        caller_fp,
        peer_fp,
        now,
    )
    .is_err());

    // Stale timestamp outside 5-minute window rejected.
    assert!(decrypt_open_call_command_v3(
        &p1,
        &shared,
        caller_eph,
        client_eph,
        instance_id,
        CommandKind::QueryReadonly,
        caller_fp,
        peer_fp,
        now + OPEN_CALL_MAX_AGE_MS + 1,
    )
    .is_err());

    // Wrong channel-binding fingerprint fails authentication.
    assert!(decrypt_open_call_command_v3(
        &p1,
        &shared,
        caller_eph,
        client_eph,
        instance_id,
        CommandKind::QueryReadonly,
        "sha256:wrong-caller",
        peer_fp,
        now,
    )
    .is_err());

    // Invalid short caller_call_nonce rejected at encrypt time.
    assert!(encrypt_open_call_command_v3(
        &cmd,
        &shared,
        caller_eph,
        client_eph,
        instance_id,
        CommandKind::QueryReadonly,
        "short",
        caller_fp,
        peer_fp,
        now,
    )
    .is_err());
}

#[test]
fn f07_f08_call_subkeys_separation_and_strict_aad_v3() {
    let shared = [0x77u8; 32];
    let relay_call_id = "relay-call-1";
    let nonce_a = "caller-call-nonce-aaaa0001";
    let nonce_b = "caller-call-nonce-bbbb0002";
    let caller_eph = "oaNKFHB0HF2375h+0cywBEOqPbh1zUga5nvlpAaxhk0=";
    let client_eph = "+28VjQSK28Z+0Ckn9lRCn/D1Lq84MyU9DZTO5X/oZHs=";

    let k_stdin = derive_call_subkey_v3(
        &shared,
        relay_call_id,
        nonce_a,
        caller_eph,
        client_eph,
        "sha256:c",
        "p",
        CallSubkeyPurpose::CallerToClientStdin,
    )
    .expect("stdin key");
    let k_stdout = derive_call_subkey_v3(
        &shared,
        relay_call_id,
        nonce_a,
        caller_eph,
        client_eph,
        "sha256:c",
        "p",
        CallSubkeyPurpose::ClientToCallerStdout,
    )
    .expect("stdout key");
    let k_exit = derive_call_subkey_v3(
        &shared,
        relay_call_id,
        nonce_a,
        caller_eph,
        client_eph,
        "sha256:c",
        "p",
        CallSubkeyPurpose::ClientToCallerExit,
    )
    .expect("exit key");
    let k_stream = derive_call_subkey_v3(
        &shared,
        relay_call_id,
        nonce_a,
        caller_eph,
        client_eph,
        "sha256:c",
        "p",
        CallSubkeyPurpose::ClientToCallerStreamFrame,
    )
    .expect("stream key");
    assert_ne!(k_stdin, k_stdout);
    assert_ne!(k_stdin, k_exit);
    assert_ne!(k_stdin, k_stream);
    assert_ne!(k_stdout, k_exit);
    assert_ne!(k_stdout, k_stream);
    assert_ne!(k_exit, k_stream);

    // Even if malicious relay reuses relay_call_id, distinct caller_call_nonce yields distinct keys.
    let k_stdout_b = derive_call_subkey_v3(
        &shared,
        relay_call_id,
        nonce_b,
        caller_eph,
        client_eph,
        "sha256:c",
        "p",
        CallSubkeyPurpose::ClientToCallerStdout,
    )
    .expect("stdout key b");
    assert_ne!(k_stdout, k_stdout_b);

    // Empty relay_call_id rejected.
    assert!(derive_call_subkey_v3(
        &shared,
        "   ",
        nonce_a,
        caller_eph,
        client_eph,
        "sha256:c",
        "p",
        CallSubkeyPurpose::ClientToCallerStdout,
    )
    .is_err());

    let aad = build_call_frame_aad_v3(relay_call_id, 1, FrameDirection::ClientToCaller, "stdout");
    let sealed = encrypt_call_payload_v3(&serde_json::json!({ "chunk": "abc" }), &k_stdout, &aad)
        .expect("encrypt v3");
    let dec: serde_json::Value =
        decrypt_call_payload_v3(&sealed, &k_stdout, &aad).expect("decrypt v3");
    assert_eq!(dec["chunk"], "abc");

    // Wrong purpose subkey fails.
    assert!(decrypt_call_payload_v3::<serde_json::Value>(&sealed, &k_exit, &aad).is_err());
    // Tampered version fails.
    let mut bad_ver = sealed.clone();
    bad_ver.version = 2;
    assert!(decrypt_call_payload_v3::<serde_json::Value>(&bad_ver, &k_stdout, &aad).is_err());
    // Empty tag/nonce fails.
    let mut empty_tag = sealed.clone();
    empty_tag.tag.clear();
    assert!(decrypt_call_payload_v3::<serde_json::Value>(&empty_tag, &k_stdout, &aad).is_err());
    // Wrong AAD seq/frame_type fails.
    let wrong_aad =
        build_call_frame_aad_v3(relay_call_id, 2, FrameDirection::ClientToCaller, "stdout");
    assert!(decrypt_call_payload_v3::<serde_json::Value>(&sealed, &k_stdout, &wrong_aad).is_err());
    let mut bad_aad_enc = aad.clone();
    bad_aad_enc.version = 2;
    assert!(encrypt_call_payload_v3(&serde_json::json!({}), &k_stdout, &bad_aad_enc).is_err());
}

#[test]
fn f03_f05_ephemeral_v2_target_sig_and_ssh_e2e_proof_verification() {
    let (caller_kp, caller_lt_b64) = gen_ed25519();
    let (target_kp, target_lt_b64) = gen_ed25519();
    let (ssh_kp, ssh_pub_b64) = gen_ed25519();
    let caller_fp = fingerprint_long_term_pubkey(&caller_lt_b64).expect("caller fp");
    let target_fp = fingerprint_long_term_pubkey(&target_lt_b64).expect("target fp");
    let caller_eph = "oaNKFHB0HF2375h+0cywBEOqPbh1zUga5nvlpAaxhk0=";
    let client_eph = "+28VjQSK28Z+0Ckn9lRCn/D1Lq84MyU9DZTO5X/oZHs=";
    let now = 1_700_000_100_000u64;

    // Caller ephemeral v2 bound to pair_code.
    let ctx = pair_code_binding_context("123456");
    let payload = build_ephemeral_signature_payload_v2(&ctx, &caller_fp, caller_eph, now);
    let sig_b64 = base64::engine::general_purpose::STANDARD
        .encode(caller_kp.sign(payload.as_bytes()).as_ref());
    let wire = encode_ephemeral_sig_v2(now, &sig_b64);

    let verified_fp = verify_caller_ephemeral_sig_v2(
        &caller_lt_b64,
        caller_eph,
        &wire,
        std::slice::from_ref(&ctx),
        now + 1000,
    )
    .expect("valid v2 sig");
    assert_eq!(verified_fp, caller_fp);

    // Wrong pair_code context, missing v2 prefix, empty pubkey, empty contexts, and stale ts fail.
    assert!(verify_caller_ephemeral_sig_v2(
        &caller_lt_b64,
        caller_eph,
        &wire,
        &[pair_code_binding_context("999999")],
        now,
    )
    .is_err());
    assert!(verify_caller_ephemeral_sig_v2(
        &caller_lt_b64,
        caller_eph,
        &sig_b64,
        std::slice::from_ref(&ctx),
        now,
    )
    .is_err());
    assert!(
        verify_caller_ephemeral_sig_v2("", caller_eph, &wire, std::slice::from_ref(&ctx), now,)
            .is_err()
    );
    assert!(verify_caller_ephemeral_sig_v2(&caller_lt_b64, caller_eph, &wire, &[], now).is_err());
    assert!(verify_caller_ephemeral_sig_v2(
        &caller_lt_b64,
        caller_eph,
        &wire,
        std::slice::from_ref(&ctx),
        now + EPHEMERAL_SIG_MAX_AGE_MS + 1,
    )
    .is_err());

    // Custom freshness window (e.g. 10-minute pairing approval) accepts 8m and exact 10m,
    // rejects past 10m, while default verify_caller_ephemeral_sig_v2 still enforces 5m.
    let pairing_max_age_ms = default_pair_code_ttl_secs() * 1000;
    let verified_at_8m = verify_caller_ephemeral_sig_v2_with_max_age(
        &caller_lt_b64,
        caller_eph,
        &wire,
        std::slice::from_ref(&ctx),
        now + 8 * 60 * 1000,
        pairing_max_age_ms,
    )
    .expect("8-minute signature should pass within 10-minute pairing window");
    assert_eq!(verified_at_8m, caller_fp);
    assert!(verify_caller_ephemeral_sig_v2_with_max_age(
        &caller_lt_b64,
        caller_eph,
        &wire,
        std::slice::from_ref(&ctx),
        now + pairing_max_age_ms,
        pairing_max_age_ms,
    )
    .is_ok());
    assert!(verify_caller_ephemeral_sig_v2_with_max_age(
        &caller_lt_b64,
        caller_eph,
        &wire,
        std::slice::from_ref(&ctx),
        now + pairing_max_age_ms + 1,
        pairing_max_age_ms,
    )
    .is_err());

    // Target reverse signature & pinning.
    let t_payload = build_target_ephemeral_signature_payload(
        "client-1", &caller_fp, caller_eph, client_eph, now,
    );
    let t_sig_b64 = base64::engine::general_purpose::STANDARD
        .encode(target_kp.sign(t_payload.as_bytes()).as_ref());
    let t_wire = encode_target_ephemeral_sig(now, &t_sig_b64);
    let got_target_fp = verify_target_ephemeral_sig(
        &target_lt_b64,
        "client-1",
        &caller_fp,
        caller_eph,
        client_eph,
        &t_wire,
        Some(&target_fp),
        now + 500,
    )
    .expect("valid target sig");
    assert_eq!(got_target_fp, target_fp);
    // Wrong pinned fp / stale ts / wrong prefix fail.
    assert!(verify_target_ephemeral_sig(
        &target_lt_b64,
        "client-1",
        &caller_fp,
        caller_eph,
        client_eph,
        &t_wire,
        Some("sha256:0000"),
        now,
    )
    .is_err());
    assert!(verify_target_ephemeral_sig(
        &target_lt_b64,
        "client-1",
        &caller_fp,
        caller_eph,
        client_eph,
        &t_wire,
        None,
        now + EPHEMERAL_SIG_MAX_AGE_MS + 1,
    )
    .is_err());
    assert!(verify_target_ephemeral_sig(
        &target_lt_b64,
        "client-1",
        &caller_fp,
        caller_eph,
        client_eph,
        "v2:0:abc",
        None,
        now,
    )
    .is_err());

    // SSH E2E proof verification.
    let ssh_der = base64::engine::general_purpose::STANDARD
        .decode(&ssh_pub_b64)
        .expect("decode ssh der");
    let ssh_fp: String = Sha256::digest(&ssh_der)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let ssh_pem = format!("-----BEGIN PUBLIC KEY-----\n{ssh_pub_b64}\n-----END PUBLIC KEY-----\n");
    let ssh_payload = build_ssh_e2e_signature_payload(
        "BF-1234",
        &ssh_fp,
        "challenge-id-1234",
        "challenge-value-0123456789abcdef",
        caller_eph,
        &caller_lt_b64,
        now,
    );
    let ssh_sig = base64::engine::general_purpose::STANDARD
        .encode(ssh_kp.sign(ssh_payload.as_bytes()).as_ref());
    let proof = SshAuthProof {
        challenge_id: "challenge-id-1234".to_string(),
        challenge: "challenge-value-0123456789abcdef".to_string(),
        timestamp: now,
        signature: ssh_sig,
    };
    assert_eq!(ssh_device_binding_context(" BF-1234 "), "ssh:BF-1234");
    verify_ssh_e2e_proof(
        &ssh_pem,
        "BF-1234",
        &ssh_fp,
        caller_eph,
        &caller_lt_b64,
        &proof,
        now + 5_000,
    )
    .expect("valid ssh e2e proof");

    // Expired timestamp, swapped caller_eph, short challenge, bad PEM, wrong fp all fail.
    assert!(verify_ssh_e2e_proof(
        &ssh_pem,
        "BF-1234",
        &ssh_fp,
        caller_eph,
        &caller_lt_b64,
        &proof,
        now + SSH_E2E_PROOF_MAX_AGE_MS + 1,
    )
    .is_err());
    assert!(verify_ssh_e2e_proof(
        &ssh_pem,
        "BF-1234",
        &ssh_fp,
        "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        &caller_lt_b64,
        &proof,
        now,
    )
    .is_err());
    assert!(verify_ssh_e2e_proof(
        &ssh_pem,
        "BF-1234",
        "wrong-fp",
        caller_eph,
        &caller_lt_b64,
        &proof,
        now,
    )
    .is_err());
    assert!(verify_ssh_e2e_proof(
        "not-a-pem",
        "BF-1234",
        &ssh_fp,
        caller_eph,
        &caller_lt_b64,
        &proof,
        now,
    )
    .is_err());
    let short_proof = SshAuthProof {
        challenge_id: "short".to_string(),
        challenge: "short".to_string(),
        timestamp: now,
        signature: proof.signature.clone(),
    };
    assert!(verify_ssh_e2e_proof(
        &ssh_pem,
        "BF-1234",
        &ssh_fp,
        caller_eph,
        &caller_lt_b64,
        &short_proof,
        now,
    )
    .is_err());
}

#[test]
fn f10_f12_validate_relay_url_and_private_file_helpers() {
    assert_eq!(
        validate_relay_url("https://relay.example.com/", false).expect("https ok"),
        "https://relay.example.com"
    );
    assert_eq!(
        validate_relay_url("http://127.0.0.1:8888/", false).expect("loopback ok"),
        "http://127.0.0.1:8888"
    );
    assert_eq!(
        validate_relay_url("http://localhost:8888", false).expect("localhost ok"),
        "http://localhost:8888"
    );
    assert_eq!(
        validate_relay_url("http://[::1]:8888", false).expect("ipv6 loopback ok"),
        "http://[::1]:8888"
    );
    assert!(validate_relay_url("", false).is_err());
    assert!(validate_relay_url("ftp://relay.example.com", false).is_err());
    assert!(validate_relay_url("http://relay.example.com", false).is_err());
    assert_eq!(
        validate_relay_url("http://relay.example.com/", true).expect("opt-in http ok"),
        "http://relay.example.com"
    );
    {
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev = std::env::var(ALLOW_INSECURE_HTTP_RELAY_ENV).ok();
        unsafe {
            std::env::set_var(ALLOW_INSECURE_HTTP_RELAY_ENV, "1");
        }
        assert!(allow_insecure_http_relay_from_env());
        assert!(validate_relay_url("http://relay.example.com", false).is_ok());
        unsafe {
            std::env::set_var(ALLOW_INSECURE_HTTP_RELAY_ENV, "false");
        }
        assert!(!allow_insecure_http_relay_from_env());
        match prev {
            Some(v) => unsafe { std::env::set_var(ALLOW_INSECURE_HTTP_RELAY_ENV, v) },
            None => unsafe { std::env::remove_var(ALLOW_INSECURE_HTTP_RELAY_ENV) },
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("nested/secret.key");
    assert!(create_private_file_if_absent(&file, b"first-key").expect("create first"));
    assert!(!create_private_file_if_absent(&file, b"second-key").expect("noclobber second"));
    assert_eq!(std::fs::read(&file).expect("read"), b"first-key");
    write_private_file_atomic(&file, b"updated-key").expect("atomic update");
    assert_eq!(std::fs::read(&file).expect("read updated"), b"updated-key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let key_file = dir.path().join("nested/master.key");
    let k1 = [0x11u8; 32];
    let k2 = [0x22u8; 32];
    assert_eq!(
        persist_or_load_private_key_32(&key_file, k1).expect("create k1"),
        k1
    );
    // Second concurrent call must return the existing key without overwriting it.
    assert_eq!(
        persist_or_load_private_key_32(&key_file, k2).expect("load existing k1"),
        k1
    );

    // Exercise negative decode/format error paths on v3 helpers and PEM parser.
    assert!(decode_ed25519_spki_pem_raw_pubkey(
        "-----BEGIN PUBLIC KEY-----\n***invalid***\n-----END PUBLIC KEY-----"
    )
    .is_err());
    assert!(decode_ed25519_spki_pem_raw_pubkey(
        "-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----"
    )
    .is_err());
    let (_kp, lt_b64) = gen_ed25519();
    assert!(verify_caller_ephemeral_sig_v2(
        &lt_b64,
        "eph",
        "v2:no-colon",
        &["ctx".to_string()],
        1000
    )
    .is_err());
    assert!(verify_caller_ephemeral_sig_v2(
        &lt_b64,
        "eph",
        "v2:notanumber:sig",
        &["ctx".to_string()],
        1000
    )
    .is_err());
    assert!(verify_target_ephemeral_sig(
        &lt_b64,
        "c1",
        "fp",
        "ce",
        "te",
        "v1:no-colon",
        None,
        1000
    )
    .is_err());
    assert!(verify_target_ephemeral_sig(
        &lt_b64,
        "c1",
        "fp",
        "ce",
        "te",
        "v1:badts:sig",
        None,
        1000
    )
    .is_err());
    let bad_payload = EncryptedPayload {
        version: E2EE_PROTOCOL_VERSION,
        nonce: "%%%".to_string(),
        ciphertext: "%%%".to_string(),
        tag: "%%%".to_string(),
        aad: Some(build_open_call_aad_v3(
            "caller-call-nonce-12345678",
            CommandKind::QueryReadonly,
            "inst",
        )),
    };
    assert!(decrypt_open_call_command_v3(
        &bad_payload,
        &[1u8; 32],
        "ce",
        "te",
        "inst",
        CommandKind::QueryReadonly,
        "fp",
        "",
        1000
    )
    .is_err());
    let short_tag_payload = EncryptedPayload {
        version: E2EE_PROTOCOL_VERSION,
        nonce: base64::engine::general_purpose::STANDARD.encode([1u8; 12]),
        ciphertext: base64::engine::general_purpose::STANDARD.encode(b"ct"),
        tag: base64::engine::general_purpose::STANDARD.encode([2u8; 4]),
        aad: Some(build_open_call_aad_v3(
            "caller-call-nonce-12345678",
            CommandKind::QueryReadonly,
            "inst",
        )),
    };
    assert!(decrypt_open_call_command_v3(
        &short_tag_payload,
        &[1u8; 32],
        "ce",
        "te",
        "inst",
        CommandKind::QueryReadonly,
        "fp",
        "",
        1000
    )
    .is_err());
    let call_aad = build_call_frame_aad_v3("call-1", 1, FrameDirection::ClientToCaller, "stdout");
    let short_tag_call = EncryptedPayload {
        version: E2EE_PROTOCOL_VERSION,
        nonce: base64::engine::general_purpose::STANDARD
            .encode(counter_nonce(FrameDirection::ClientToCaller, 1)),
        ciphertext: base64::engine::general_purpose::STANDARD.encode(b"ct"),
        tag: base64::engine::general_purpose::STANDARD.encode([2u8; 4]),
        aad: Some(call_aad.clone()),
    };
    assert!(
        decrypt_call_payload_v3::<serde_json::Value>(&short_tag_call, &[1u8; 32], &call_aad)
            .is_err()
    );
}
