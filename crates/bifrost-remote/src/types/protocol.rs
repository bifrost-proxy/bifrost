use base64::Engine;
use bifrost_core::{BifrostError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::crypto::default_encrypted_envelope_version;
use super::*;

// ---------------------------------------------------------------------------
// SSE event payloads (Relay -> Client)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientSseEvent {
    ClientHelloAck {
        stream_id: String,
        server_time: u64,
    },
    PairingRequest {
        pairing_id: String,
        caller_info: CallerInfo,
        command_summary: CommandSummary,
        command: Box<RemoteCommand>,
        caller_pubkey: String,
        client_ephemeral_pub: Option<String>,
        caller_ephemeral_pub: Option<String>,
    },
    GrantCreated {
        grant_id: String,
        call_id: String,
        relay_token: String,
        caller_ephemeral_pub: String,
        client_ephemeral_pub: Option<String>,
        grant_mode: GrantMode,
        #[serde(default)]
        grant_scope: GrantScope,
        #[serde(default)]
        file_access: FileAccessScope,
        #[serde(skip_serializing_if = "Option::is_none")]
        policy_binding: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        shell_policy_set_version_snapshot: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        interactive_allowed: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stdin_allowed: Option<bool>,
        expires_at: Option<u64>,
    },
    CallOpen {
        call_id: String,
        grant_id: String,
        caller_ephemeral_pub: String,
        command_summary: CommandSummary,
        #[serde(default)]
        command_kind: CommandKind,
        command_encrypted: EncryptedPayload,
        #[serde(skip_serializing_if = "Option::is_none")]
        call_meta: Option<CallMeta>,
    },
    CallFrame {
        call_id: String,
        envelope: EncryptedEnvelope,
    },
    CallCancel {
        call_id: String,
        reason: Option<String>,
    },
    GrantRevoked {
        grant_id: String,
        reason: Option<String>,
    },
    SshConnect {
        connect_id: String,
        device_code: String,
        ssh_key_fingerprint: String,
        caller_info: Option<CallerInfo>,
        relay_verified: bool,
    },
    Ping {
        server_time: u64,
    },
}

// ---------------------------------------------------------------------------
// Pairing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingRequest {
    pub pairing_id: String,
    pub caller_info: CallerInfo,
    pub command_summary: CommandSummary,
    pub command: RemoteCommand,
    pub caller_pubkey: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_ephemeral_pub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_ephemeral_pub: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantInfo {
    pub grant_id: String,
    pub client_instance_id: String,
    pub caller_fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub grant_mode: GrantMode,
    #[serde(default)]
    pub grant_scope: GrantScope,
    #[serde(default)]
    pub file_access: FileAccessScope,
    #[serde(default)]
    pub computer_use: AutomationScope,
    #[serde(default)]
    pub browser_use: AutomationScope,
    #[serde(default = "default_auth_method")]
    pub auth_method: AuthMethod,
    pub status: GrantStatus,
    pub first_authorized_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_command_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<u64>,
    pub max_calls: Option<u32>,
    pub remaining_calls: Option<u32>,
    #[serde(default)]
    pub use_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_key_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_ephemeral_pub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_ephemeral_pub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_binding: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell_policy_set_version_snapshot: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interactive_allowed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdin_allowed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallInfo {
    pub call_id: String,
    pub grant_id: String,
    pub pairing_id: Option<String>,
    pub client_instance_id: String,
    pub caller_fingerprint: String,
    #[serde(default = "default_auth_method")]
    pub auth_method: AuthMethod,
    #[serde(default)]
    pub command_kind: CommandKind,
    pub status: CallStatus,
    pub command_summary: CommandSummary,
    pub command: RemoteCommand,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_ip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub started_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_key_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exec_mode: Option<ShellExecMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_mode: Option<OutputMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pty_enabled: Option<bool>,
}

// ---------------------------------------------------------------------------
// Discovery session
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverySession {
    pub session_id: String,
    pub pair_code: String,
    pub expires_at: u64,
    pub created_at: u64,
}

// ---------------------------------------------------------------------------
// Client -> Relay HTTP request bodies
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientRegistrationRequest {
    pub challenge_id: String,
    pub client_instance_id: String,
    pub client_long_term_pubkey: String,
    pub device_name: String,
    pub platform: String,
    pub bifrost_version: String,
    pub signature: String,
    pub timestamp: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_device_route: Option<Option<SshDeviceRoute>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientRegistrationResponse {
    pub client_auth_token: String,
    pub expires_at: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientRegistrationChallengeRequest {
    pub client_instance_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientRegistrationChallengeResponse {
    pub challenge_id: String,
    pub challenge: String,
    pub expires_at: u64,
    pub algorithm: String,
}

#[allow(clippy::too_many_arguments)]
pub fn build_registration_signature_payload(
    challenge_id: &str,
    challenge: &str,
    client_instance_id: &str,
    device_name: &str,
    platform: &str,
    bifrost_version: &str,
    client_long_term_pubkey: &str,
    timestamp: u64,
) -> String {
    serde_json::json!([
        "bifrost-remote-register-v1",
        challenge_id,
        challenge,
        client_instance_id,
        device_name,
        platform,
        bifrost_version,
        client_long_term_pubkey,
        timestamp,
    ])
    .to_string()
}

// ---------------------------------------------------------------------------
// P0-A: ephemeral-key handshake authentication + long-term key pinning.
//
// Both peers sign their own X25519 ephemeral public key with their Ed25519
// long-term private key. The peer verifies the signature with the long-term
// public key carried alongside it, then pins that long-term key by fingerprint.
// This defeats a relay-in-the-middle that swaps ephemeral keys: it cannot
// forge a signature without the long-term private key.
// ---------------------------------------------------------------------------

/// Domain-separation tag for the ephemeral-key authentication signature.
pub const EPHEMERAL_SIG_DOMAIN: &str = "bifrost-remote-ephemeral-v1";
pub const EPHEMERAL_SIG_V2_DOMAIN: &str = "bifrost-remote-ephemeral-v2";
pub const TARGET_EPHEMERAL_SIG_DOMAIN: &str = "bifrost-target-ephemeral-v1";
pub const SSH_CONNECT_E2E_DOMAIN: &str = "bifrost-ssh-connect-e2e-v1";

const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

pub fn pair_code_binding_context(pair_code: &str) -> String {
    let digest = Sha256::digest(pair_code.trim().as_bytes());
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("pair_code:{hex}")
}

pub fn ssh_device_binding_context(device_code: &str) -> String {
    format!("ssh:{}", device_code.trim())
}

pub fn build_ephemeral_signature_payload_v2(
    context_binding: &str,
    caller_long_term_fp: &str,
    ephemeral_pub_b64: &str,
    timestamp_ms: u64,
) -> String {
    serde_json::json!([
        EPHEMERAL_SIG_V2_DOMAIN,
        context_binding,
        caller_long_term_fp,
        ephemeral_pub_b64,
        timestamp_ms,
    ])
    .to_string()
}

pub fn encode_ephemeral_sig_v2(timestamp_ms: u64, sig_b64: &str) -> String {
    format!("v2:{timestamp_ms}:{sig_b64}")
}

pub fn verify_caller_ephemeral_sig_v2(
    caller_long_term_pubkey_b64: &str,
    caller_ephemeral_pub_b64: &str,
    wire_sig: &str,
    expected_contexts: &[String],
    now_ms: u64,
) -> Result<String> {
    verify_caller_ephemeral_sig_v2_with_max_age(
        caller_long_term_pubkey_b64,
        caller_ephemeral_pub_b64,
        wire_sig,
        expected_contexts,
        now_ms,
        EPHEMERAL_SIG_MAX_AGE_MS,
    )
}

pub fn verify_caller_ephemeral_sig_v2_with_max_age(
    caller_long_term_pubkey_b64: &str,
    caller_ephemeral_pub_b64: &str,
    wire_sig: &str,
    expected_contexts: &[String],
    now_ms: u64,
    max_age_ms: u64,
) -> Result<String> {
    if caller_long_term_pubkey_b64.trim().is_empty() {
        return Err(BifrostError::Config(
            "caller_pubkey is required for authenticated ephemeral handshake".to_string(),
        ));
    }
    if expected_contexts.is_empty() {
        return Err(BifrostError::Config(
            "missing local binding context for ephemeral handshake verification".to_string(),
        ));
    }
    let rest = wire_sig.strip_prefix("v2:").ok_or_else(|| {
        BifrostError::Config(
            "caller_ephemeral_sig must use context-bound v2 format (unsigned/legacy signatures rejected)"
                .to_string(),
        )
    })?;
    let (ts_str, sig_b64) = rest.split_once(':').ok_or_else(|| {
        BifrostError::Config("malformed v2 caller_ephemeral_sig encoding".to_string())
    })?;
    let timestamp_ms: u64 = ts_str.parse().map_err(|_| {
        BifrostError::Config("invalid timestamp in caller_ephemeral_sig".to_string())
    })?;
    if now_ms.abs_diff(timestamp_ms) > max_age_ms {
        return Err(BifrostError::Config(
            "caller_ephemeral_sig timestamp is outside the allowed freshness window".to_string(),
        ));
    }
    let caller_fp = fingerprint_long_term_pubkey(caller_long_term_pubkey_b64)?;
    for ctx in expected_contexts {
        let payload = build_ephemeral_signature_payload_v2(
            ctx,
            &caller_fp,
            caller_ephemeral_pub_b64,
            timestamp_ms,
        );
        if verify_ephemeral_signature(
            caller_long_term_pubkey_b64,
            payload.as_bytes(),
            sig_b64,
            Some(&caller_fp),
        )
        .is_ok()
        {
            return Ok(caller_fp);
        }
    }
    Err(BifrostError::Config(
        "caller_ephemeral_sig verification failed against active handshake context".to_string(),
    ))
}

pub fn build_target_ephemeral_signature_payload(
    client_instance_id: &str,
    caller_long_term_fp: &str,
    caller_ephemeral_pub_b64: &str,
    client_ephemeral_pub_b64: &str,
    timestamp_ms: u64,
) -> String {
    serde_json::json!([
        TARGET_EPHEMERAL_SIG_DOMAIN,
        client_instance_id,
        caller_long_term_fp,
        caller_ephemeral_pub_b64,
        client_ephemeral_pub_b64,
        timestamp_ms,
    ])
    .to_string()
}

pub fn encode_target_ephemeral_sig(timestamp_ms: u64, sig_b64: &str) -> String {
    format!("v1:{timestamp_ms}:{sig_b64}")
}

#[allow(clippy::too_many_arguments)]
pub fn verify_target_ephemeral_sig(
    client_long_term_pubkey_b64: &str,
    client_instance_id: &str,
    caller_long_term_fp: &str,
    caller_ephemeral_pub_b64: &str,
    client_ephemeral_pub_b64: &str,
    wire_sig: &str,
    pinned_client_fp: Option<&str>,
    now_ms: u64,
) -> Result<String> {
    let rest = wire_sig.strip_prefix("v1:").ok_or_else(|| {
        BifrostError::Config("malformed target client_ephemeral_sig version prefix".to_string())
    })?;
    let (ts_str, sig_b64) = rest.split_once(':').ok_or_else(|| {
        BifrostError::Config("malformed target client_ephemeral_sig encoding".to_string())
    })?;
    let timestamp_ms: u64 = ts_str.parse().map_err(|_| {
        BifrostError::Config("invalid timestamp in target client_ephemeral_sig".to_string())
    })?;
    if now_ms.abs_diff(timestamp_ms) > EPHEMERAL_SIG_MAX_AGE_MS {
        return Err(BifrostError::Config(
            "target client_ephemeral_sig timestamp is outside the allowed freshness window"
                .to_string(),
        ));
    }
    let payload = build_target_ephemeral_signature_payload(
        client_instance_id,
        caller_long_term_fp,
        caller_ephemeral_pub_b64,
        client_ephemeral_pub_b64,
        timestamp_ms,
    );
    verify_ephemeral_signature(
        client_long_term_pubkey_b64,
        payload.as_bytes(),
        sig_b64,
        pinned_client_fp,
    )?;
    fingerprint_long_term_pubkey(client_long_term_pubkey_b64)
}

#[allow(clippy::too_many_arguments)]
pub fn build_ssh_e2e_signature_payload(
    device_code: &str,
    ssh_key_fingerprint: &str,
    challenge_id: &str,
    challenge: &str,
    caller_ephemeral_pub_b64: &str,
    caller_long_term_pubkey_b64: &str,
    timestamp_ms: u64,
) -> String {
    serde_json::json!([
        SSH_CONNECT_E2E_DOMAIN,
        device_code,
        ssh_key_fingerprint,
        challenge_id,
        challenge,
        caller_ephemeral_pub_b64,
        caller_long_term_pubkey_b64,
        timestamp_ms,
    ])
    .to_string()
}

pub fn decode_ed25519_spki_pem_raw_pubkey(public_key_pem: &str) -> Result<(Vec<u8>, [u8; 32])> {
    let body = public_key_pem
        .split_once("-----BEGIN PUBLIC KEY-----")
        .and_then(|(_, rest)| rest.split_once("-----END PUBLIC KEY-----"))
        .map(|(inner, _)| inner)
        .ok_or_else(|| BifrostError::Config("invalid Ed25519 public key PEM".to_string()))?;
    let b64: String = body
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| BifrostError::Config(format!("decode Ed25519 public key PEM failed: {e}")))?;
    if der.len() != ED25519_SPKI_PREFIX.len() + 32 || !der.starts_with(&ED25519_SPKI_PREFIX) {
        return Err(BifrostError::Config(
            "public key PEM is not a valid Ed25519 SPKI DER key".to_string(),
        ));
    }
    let mut raw = [0u8; 32];
    raw.copy_from_slice(&der[ED25519_SPKI_PREFIX.len()..]);
    Ok((der, raw))
}

#[allow(clippy::too_many_arguments)]
pub fn verify_ssh_e2e_proof(
    public_key_pem: &str,
    device_code: &str,
    ssh_key_fingerprint: &str,
    caller_ephemeral_pub_b64: &str,
    caller_long_term_pubkey_b64: &str,
    proof: &SshAuthProof,
    now_ms: u64,
) -> Result<()> {
    if proof.challenge_id.trim().len() < 8 || proof.challenge.trim().len() < 16 {
        return Err(BifrostError::Config(
            "ssh_auth_proof challenge_id or challenge is too short".to_string(),
        ));
    }
    if now_ms.abs_diff(proof.timestamp) > SSH_E2E_PROOF_MAX_AGE_MS {
        return Err(BifrostError::Config(
            "ssh_auth_proof timestamp is outside the freshness window".to_string(),
        ));
    }
    let (der, raw_pub) = decode_ed25519_spki_pem_raw_pubkey(public_key_pem)?;
    let computed_fp: String = Sha256::digest(&der)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if computed_fp != ssh_key_fingerprint {
        return Err(BifrostError::Config(
            "local SSH public key fingerprint mismatch".to_string(),
        ));
    }
    let payload = build_ssh_e2e_signature_payload(
        device_code,
        ssh_key_fingerprint,
        &proof.challenge_id,
        &proof.challenge,
        caller_ephemeral_pub_b64,
        caller_long_term_pubkey_b64,
        proof.timestamp,
    );
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(&proof.signature)
        .map_err(|e| {
            BifrostError::Config(format!("invalid ssh_auth_proof signature base64: {e}"))
        })?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &raw_pub)
        .verify(payload.as_bytes(), &sig_bytes)
        .map_err(|_| {
            BifrostError::Config("end-to-end SSH signature verification failed".to_string())
        })
}

/// Canonical JSON payload that each peer signs over its own ephemeral pubkey.
/// The field order is FIXED and MUST be identical on caller and target.
pub fn build_ephemeral_signature_payload(
    binding_id: &str,
    signer_instance_id: &str,
    peer_fingerprint: &str,
    ephemeral_pub_b64: &str,
    timestamp: u64,
) -> String {
    serde_json::json!([
        EPHEMERAL_SIG_DOMAIN,
        binding_id,
        signer_instance_id,
        peer_fingerprint,
        ephemeral_pub_b64,
        timestamp,
    ])
    .to_string()
}

/// SHA-256 fingerprint of a long-term public key (base64 SPKI DER input),
/// formatted identically to `identity::sha256_fingerprint` (`sha256:` prefix).
pub fn fingerprint_long_term_pubkey(long_term_pubkey_b64: &str) -> Result<String> {
    let engine = base64::engine::general_purpose::STANDARD;
    let der = engine
        .decode(long_term_pubkey_b64)
        .map_err(|e| BifrostError::Config(format!("invalid long-term pubkey encoding: {e}")))?;
    Ok(sha256_fingerprint_hex(&der))
}

fn sha256_fingerprint_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2 + 7);
    out.push_str("sha256:");
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Verify an ephemeral-key signature and enforce long-term-key pinning.
///
/// P0-A is FAIL-CLOSED: if `signature`/`long_term_pubkey` are absent the caller
/// (see wiring in worker.rs / cli) decides policy, but whenever they ARE present
/// they MUST verify, and if `pinned_fingerprint` is Some it MUST match. Any
/// mismatch or malformed input returns Err and the session is refused.
pub fn verify_ephemeral_signature(
    long_term_pubkey_b64: &str,
    payload: &[u8],
    signature_b64: &str,
    pinned_fingerprint: Option<&str>,
) -> Result<()> {
    use ring::signature::{UnparsedPublicKey, ED25519};
    let engine = base64::engine::general_purpose::STANDARD;
    let der = engine
        .decode(long_term_pubkey_b64)
        .map_err(|e| BifrostError::Config(format!("invalid signer long-term pubkey: {e}")))?;
    if der.len() < 13 {
        return Err(BifrostError::Config(
            "signer long-term pubkey too short for SPKI DER".to_string(),
        ));
    }
    // Ed25519 SPKI DER prefix is 12 bytes; the raw key follows.
    let raw = &der[12..];
    let signature = engine
        .decode(signature_b64)
        .map_err(|e| BifrostError::Config(format!("invalid ephemeral signature: {e}")))?;
    UnparsedPublicKey::new(&ED25519, raw)
        .verify(payload, &signature)
        .map_err(|_| {
            BifrostError::Config("ephemeral key signature verification failed".to_string())
        })?;
    if let Some(pinned) = pinned_fingerprint {
        let actual = sha256_fingerprint_hex(&der);
        if actual != pinned {
            return Err(BifrostError::Config(format!(
                "long-term key fingerprint mismatch (pinned={pinned}, got={actual})"
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublishPairCodeRequest {
    pub client_instance_id: String,
    pub pair_code: String,
    pub expires_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttl: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub discovery_session_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientHeartbeatRequest {
    pub client_instance_id: String,
    pub stream_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_call_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_device_route: Option<Option<SshDeviceRoute>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantDecisionRequest {
    pub pairing_id: String,
    pub client_instance_id: String,
    pub decision: GrantDecision,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_mode: Option<GrantMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<GrantScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_access: Option<FileAccessScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub computer_use: Option<AutomationScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_use: Option<AutomationScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_ephemeral_pub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_long_term_pubkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ephemeral_sig: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateGrantRequest {
    pub client_instance_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<GrantScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_access: Option<FileAccessScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub computer_use: Option<AutomationScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_use: Option<AutomationScope>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientCallFrameRequest {
    pub call_id: String,
    pub client_instance_id: String,
    pub envelope_json: String,
}

/// PR#6c: wire payload for POST /v4/remote-invoke/client/calls/:id/stream-frame.
/// `frame_json` is the canonical JSON serialization of a `StreamFrame`
/// (see `stream_emit::frame_to_json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientCallStreamFrameRequest {
    pub call_id: String,
    pub client_instance_id: String,
    pub frame_json: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientCallExitRequest {
    pub call_id: String,
    pub client_instance_id: String,
    pub exit_code: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stderr_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_encrypted: Option<EncryptedPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshDeviceRoute {
    pub device_code: String,
    pub public_key_pem: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshConnectEvent {
    pub connect_id: String,
    pub device_code: String,
    pub ssh_key_fingerprint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_ephemeral_pub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_pubkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_ephemeral_sig: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_auth_proof: Option<SshAuthProof>,
    #[serde(default)]
    pub caller_info: Option<CallerInfo>,
    #[serde(default)]
    pub relay_verified: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshConnectResultStatus {
    Approved,
    Rejected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshConnectResultRequest {
    pub connect_id: String,
    pub status: SshConnectResultStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssh_key_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_mode: Option<GrantMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<GrantScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_access: Option<FileAccessScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub caller_ephemeral_pub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_ephemeral_pub: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_long_term_pubkey: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_ephemeral_sig: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemotePtyRequest {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cols: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedPayload {
    #[serde(default = "default_encrypted_envelope_version")]
    pub version: u32,
    pub nonce: String,
    pub ciphertext: String,
    pub tag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aad: Option<EnvelopeAad>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallMeta {
    #[serde(default)]
    pub command_kind: CommandKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pty_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_mode: Option<OutputMode>,
}

// ---------------------------------------------------------------------------
// Relay API response helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteInvokeRequest {
    pub command: RemoteCommand,
    pub command_summary: CommandSummary,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RemoteInvokeResponse {
    #[serde(default)]
    pub exit_code: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// SHA-1 digest of the (possibly truncated) inline  field.
    /// Kept for backward compatibility with legacy clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_digest: Option<String>,
    #[serde(default)]
    pub duration_ms: u64,
    // PR#2 large-output fields (all optional, additive, backward compatible):
    /// Total byte count of the full stdout stream as seen by the executor.
    /// When present and greater than , the
    /// inline field was truncated by the executor's output cap.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_total_bytes: Option<u64>,
    /// Same for stderr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_total_bytes: Option<u64>,
    /// Hex-encoded SHA-256 of the **full** stdout bytes (not the truncated
    /// inline preview). Callers MUST use this for end-to-end verification
    /// when reassembling stdout from streamed chunks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_sha256_full: Option<String>,
    /// Same for stderr.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_sha256_full: Option<String>,
    /// True iff the executor truncated either stream when building the
    /// inline preview. Callers may use this as a hint to fall back to
    /// streamed chunks or a side-channel download.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout_truncated: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_truncated: Option<bool>,
}

// BEGIN PR#1 large-output protocol extensions
//
// ADDITIVE types for the `large_output_v1` protocol revision. Older peers
// that do not understand the new variants negotiate down to
// `OutputTransport::Inline` via `ProtocolFeatures` during handshake. No
// existing on-wire form is broken by this block.

pub const PROTOCOL_VERSION: u32 = 2;
pub const PROTOCOL_FEATURE_LARGE_OUTPUT_V1: &str = "large_output_v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputTransport {
    /// Legacy: stdout/stderr returned inline inside `RemoteInvokeResponse`,
    /// bounded by `max_output_bytes`. Preserves pre-v1 behaviour.
    #[default]
    Inline,
    /// v1: executor emits StreamFrame::Stdout/Stderr chunks with monotonic
    /// seq and base64-encoded payload. Final response carries digest + size.
    Streaming,
    /// v1: executor uploads full stdout/stderr to object storage; final
    /// response carries an `ObjectRef`. SSE still emitted for live tailing.
    SideChannel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectRef {
    pub url: String,
    pub size: u64,
    pub sha256: String,
    pub expires_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
}

// StreamFrame variants have a large size spread (Done carries digests
// and optional ObjectRef, Ack/Heartbeat are tiny). Boxing the large
// variants would change the wire-format / serde layout and break
// cross-version compatibility, so we allow the lint on the enum itself.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StreamFrame {
    Stdout {
        seq: u64,
        /// PR#3b: absolute byte offset of the first byte in `data_b64` within
        /// the total stdout stream. Enables receivers to detect gaps, dedup
        /// on resume, and reassemble in order even across reconnects.
        #[serde(default)]
        offset: u64,
        data_b64: String,
    },
    Stderr {
        seq: u64,
        #[serde(default)]
        offset: u64,
        data_b64: String,
    },
    Heartbeat {
        ts: u64,
        /// PR#3b: last stdout/stderr offsets the executor has emitted so a
        /// disconnected receiver can tell whether it is behind.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stdout_offset: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stderr_offset: Option<u64>,
    },
    /// PR#3b: advisory signal from executor to receiver: "the current relay
    /// connection is approaching its wall-clock limit; please reconnect soon
    /// with Resume(call_id, from_offset)". Receivers that ignore this will
    /// still get correct data, but may hit a hard relay-side disconnect.
    Reconnect {
        reason: String,
        stdout_offset: u64,
        stderr_offset: u64,
    },
    Ack {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stdout_seq: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stderr_seq: Option<u64>,
    },
    Done {
        exit_code: i32,
        total_stdout: u64,
        total_stderr: u64,
        stdout_sha256: String,
        stderr_sha256: String,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stdout_object: Option<ObjectRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stderr_object: Option<ObjectRef>,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProtocolFeatures {
    pub version: u32,
    #[serde(default)]
    pub features: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_inline_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_frame_bytes: Option<u64>,
}

impl Default for ProtocolFeatures {
    fn default() -> Self {
        Self {
            version: PROTOCOL_VERSION,
            features: vec![PROTOCOL_FEATURE_LARGE_OUTPUT_V1.to_string()],
            max_inline_bytes: Some(4 * 1024 * 1024),
            max_frame_bytes: Some(256 * 1024),
        }
    }
}

impl ProtocolFeatures {
    pub fn negotiates_large_output(&self, peer: &ProtocolFeatures) -> bool {
        self.features
            .iter()
            .any(|f| f == PROTOCOL_FEATURE_LARGE_OUTPUT_V1)
            && peer
                .features
                .iter()
                .any(|f| f == PROTOCOL_FEATURE_LARGE_OUTPUT_V1)
    }
    pub fn effective_max_frame_bytes(&self, peer: &ProtocolFeatures) -> u64 {
        let a = self.max_frame_bytes.unwrap_or(256 * 1024);
        let b = peer.max_frame_bytes.unwrap_or(256 * 1024);
        a.min(b)
    }
    pub fn effective_max_inline_bytes(&self, peer: &ProtocolFeatures) -> u64 {
        let a = self.max_inline_bytes.unwrap_or(4 * 1024 * 1024);
        let b = peer.max_inline_bytes.unwrap_or(4 * 1024 * 1024);
        a.min(b)
    }
}
