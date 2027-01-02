use base64::Engine;
use bifrost_core::{BifrostError, Result};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, CHACHA20_POLY1305};
use ring::rand::SecureRandom;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::*;

/// P1-A deterministic counter nonce = 4-byte direction prefix || 8-byte seq (BE).
/// Replaces the previous random 12-byte nonce. Because both peers share the same
/// session key, uniqueness is guaranteed by (direction, seq) rather than by RNG,
/// eliminating the birthday-bound nonce-reuse risk of random nonces.
pub(super) fn counter_nonce(direction: FrameDirection, seq: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[..4].copy_from_slice(&direction.nonce_prefix());
    nonce[4..].copy_from_slice(&seq.to_be_bytes());
    nonce
}

pub fn verify_encrypted_payload_counter_nonce(
    payload: &EncryptedPayload,
    direction: FrameDirection,
    seq: u64,
) -> Result<()> {
    let engine = base64::engine::general_purpose::STANDARD;
    let nonce_bytes = engine.decode(&payload.nonce).map_err(|e| {
        BifrostError::Config(format!("invalid encrypted payload counter nonce: {e}"))
    })?;
    if nonce_bytes.len() != 12 {
        return Err(BifrostError::Config(format!(
            "invalid encrypted payload counter nonce length: {}",
            nonce_bytes.len()
        )));
    }
    let expected = counter_nonce(direction, seq);
    if nonce_bytes.as_slice() != expected {
        return Err(BifrostError::Config(
            "encrypted payload counter nonce does not match envelope direction/seq".to_string(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncryptedEnvelope {
    #[serde(default = "default_encrypted_envelope_version")]
    pub version: u32,
    pub call_id: String,
    pub seq: u64,
    #[serde(default)]
    pub direction: FrameDirection,
    pub nonce: String,
    pub ciphertext: String,
    pub tag: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aad: Option<EnvelopeAad>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvelopeAad {
    #[serde(default = "default_encrypted_envelope_version")]
    pub version: u32,
    #[serde(default)]
    pub call_id: String,
    #[serde(default)]
    pub seq: u64,
    pub direction: FrameDirection,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_kind: Option<CommandKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_scope: Option<GrantScope>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sender_key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

impl EncryptedEnvelope {
    pub fn v2(
        call_id: String,
        seq: u64,
        direction: FrameDirection,
        ciphertext: String,
        frame_type: Option<String>,
        command_kind: Option<CommandKind>,
        grant_scope: Option<GrantScope>,
    ) -> Self {
        let aad = EnvelopeAad {
            version: default_encrypted_envelope_version(),
            call_id: call_id.clone(),
            seq,
            direction,
            token_hash: None,
            frame_type,
            command_kind,
            grant_scope,
            sender_key_id: None,
            metadata: None,
        };

        Self {
            version: default_encrypted_envelope_version(),
            call_id,
            seq,
            direction,
            nonce: String::new(),
            ciphertext,
            tag: String::new(),
            aad: Some(aad),
        }
    }
}

pub(super) fn default_encrypted_envelope_version() -> u32 {
    2
}

const E2E_HKDF_INFO_PREFIX: &[u8] = b"bifrost-e2e-v1";
const OPEN_CALL_HKDF_INFO_PREFIX: &[u8] = b"bifrost-open-call-v2";
const E2E_V3_OPEN_CALL_SALT_DOMAIN: &[u8] = b"bifrost-e2e-v3-open-call-salt";
const E2E_V3_CALL_SALT_DOMAIN: &[u8] = b"bifrost-e2e-v3-call-salt";
const E2E_V3_OPEN_CALL_INFO_DOMAIN: &[u8] = b"bifrost-e2e-v3-c2s-cmd";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallSubkeyPurpose {
    CallerToClientStdin,
    ClientToCallerStdout,
    ClientToCallerExit,
    ClientToCallerStreamFrame,
}

impl CallSubkeyPurpose {
    pub fn domain_label(self) -> &'static [u8] {
        match self {
            Self::CallerToClientStdin => b"bifrost-e2e-v3-c2s-stdin",
            Self::ClientToCallerStdout => b"bifrost-e2e-v3-s2c-stdout",
            Self::ClientToCallerExit => b"bifrost-e2e-v3-s2c-exit",
            Self::ClientToCallerStreamFrame => b"bifrost-e2e-v3-s2c-stream",
        }
    }
}

fn append_length_prefixed(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
}

fn validate_call_nonce(caller_call_nonce: &str) -> Result<()> {
    let trimmed = caller_call_nonce.trim();
    if trimmed.len() < 16
        || trimmed.len() > 80
        || trimmed != caller_call_nonce
        || !trimmed.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(BifrostError::Config(
            "invalid caller_call_nonce: must be 16..=80 printable ASCII characters".to_string(),
        ));
    }
    Ok(())
}

pub fn build_open_call_aad_v3(
    caller_call_nonce: &str,
    command_kind: CommandKind,
    client_instance_id: &str,
) -> EnvelopeAad {
    EnvelopeAad {
        version: E2EE_PROTOCOL_VERSION,
        call_id: caller_call_nonce.to_string(),
        seq: 0,
        direction: FrameDirection::CallerToClient,
        token_hash: None,
        frame_type: Some("command".to_string()),
        command_kind: Some(command_kind),
        grant_scope: None,
        sender_key_id: Some(client_instance_id.to_string()),
        metadata: None,
    }
}

pub fn build_call_frame_aad_v3(
    relay_call_id: &str,
    seq: u64,
    direction: FrameDirection,
    frame_type: &str,
) -> EnvelopeAad {
    EnvelopeAad {
        version: E2EE_PROTOCOL_VERSION,
        call_id: relay_call_id.to_string(),
        seq,
        direction,
        token_hash: None,
        frame_type: Some(frame_type.to_string()),
        command_kind: None,
        grant_scope: None,
        sender_key_id: None,
        metadata: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn derive_open_call_key_v3(
    shared_secret: &[u8],
    caller_ephemeral_pub: &str,
    client_ephemeral_pub: &str,
    client_instance_id: &str,
    command_kind: CommandKind,
    nonce_bytes: &[u8; 12],
    caller_call_nonce: &str,
    caller_long_term_fp: &str,
    peer_binding_fp: &str,
) -> Result<[u8; 32]> {
    if nonce_bytes == &[0u8; 12] {
        return Err(BifrostError::Config(
            "open_call v3 rejects all-zero nonce".to_string(),
        ));
    }
    validate_call_nonce(caller_call_nonce)?;

    let mut salt_hasher = Sha256::new();
    salt_hasher.update(E2E_V3_OPEN_CALL_SALT_DOMAIN);
    salt_hasher.update(nonce_bytes);
    salt_hasher.update((caller_call_nonce.len() as u32).to_be_bytes());
    salt_hasher.update(caller_call_nonce.as_bytes());
    let salt_digest = salt_hasher.finalize();

    let salt = Salt::new(HKDF_SHA256, salt_digest.as_ref());
    let prk = salt.extract(shared_secret);

    let caller_pub = decode_base64_or_raw(caller_ephemeral_pub);
    let client_pub = decode_base64_or_raw(client_ephemeral_pub);
    let mut info = Vec::with_capacity(256);
    append_length_prefixed(&mut info, E2E_V3_OPEN_CALL_INFO_DOMAIN);
    append_length_prefixed(&mut info, &caller_pub);
    append_length_prefixed(&mut info, &client_pub);
    append_length_prefixed(&mut info, client_instance_id.as_bytes());
    append_length_prefixed(&mut info, command_kind.as_str().as_bytes());
    append_length_prefixed(&mut info, caller_long_term_fp.as_bytes());
    append_length_prefixed(&mut info, peer_binding_fp.as_bytes());

    let info_slice = [info.as_slice()];
    let okm = prk.expand(&info_slice, SessionKeyLen).map_err(|_| {
        BifrostError::Config("expand remote invoke v3 open_call key failed".to_string())
    })?;
    let mut key = [0u8; 32];
    okm.fill(&mut key).map_err(|_| {
        BifrostError::Config("fill remote invoke v3 open_call key failed".to_string())
    })?;
    Ok(key)
}

#[allow(clippy::too_many_arguments)]
pub fn derive_call_subkey_v3(
    shared_secret: &[u8],
    relay_call_id: &str,
    caller_call_nonce: &str,
    caller_ephemeral_pub: &str,
    client_ephemeral_pub: &str,
    caller_long_term_fp: &str,
    peer_binding_fp: &str,
    purpose: CallSubkeyPurpose,
) -> Result<[u8; 32]> {
    if relay_call_id.trim().is_empty() {
        return Err(BifrostError::Config(
            "relay_call_id cannot be empty for call subkey derivation".to_string(),
        ));
    }
    validate_call_nonce(caller_call_nonce)?;

    let mut salt_hasher = Sha256::new();
    salt_hasher.update(E2E_V3_CALL_SALT_DOMAIN);
    salt_hasher.update((relay_call_id.len() as u32).to_be_bytes());
    salt_hasher.update(relay_call_id.as_bytes());
    salt_hasher.update((caller_call_nonce.len() as u32).to_be_bytes());
    salt_hasher.update(caller_call_nonce.as_bytes());
    let salt_digest = salt_hasher.finalize();

    let salt = Salt::new(HKDF_SHA256, salt_digest.as_ref());
    let prk = salt.extract(shared_secret);

    let caller_pub = decode_base64_or_raw(caller_ephemeral_pub);
    let client_pub = decode_base64_or_raw(client_ephemeral_pub);
    let mut info = Vec::with_capacity(256);
    append_length_prefixed(&mut info, purpose.domain_label());
    append_length_prefixed(&mut info, &caller_pub);
    append_length_prefixed(&mut info, &client_pub);
    append_length_prefixed(&mut info, caller_long_term_fp.as_bytes());
    append_length_prefixed(&mut info, peer_binding_fp.as_bytes());

    let info_slice = [info.as_slice()];
    let okm = prk.expand(&info_slice, SessionKeyLen).map_err(|_| {
        BifrostError::Config("expand remote invoke v3 call subkey failed".to_string())
    })?;
    let mut key = [0u8; 32];
    okm.fill(&mut key).map_err(|_| {
        BifrostError::Config("fill remote invoke v3 call subkey failed".to_string())
    })?;
    Ok(key)
}

#[derive(Debug, Clone, Serialize)]
struct OpenCallPlaintextWrite<'a, T: Serialize> {
    issued_at_ms: u64,
    #[serde(flatten)]
    command: &'a T,
}

#[derive(Debug, Clone, Deserialize)]
struct OpenCallPlaintextRead {
    issued_at_ms: u64,
    #[serde(flatten)]
    command: RemoteCommand,
}

#[allow(clippy::too_many_arguments)]
pub fn encrypt_open_call_command_v3<T: Serialize>(
    command: &T,
    shared_secret: &[u8],
    caller_ephemeral_pub: &str,
    client_ephemeral_pub: &str,
    client_instance_id: &str,
    command_kind: CommandKind,
    caller_call_nonce: &str,
    caller_long_term_fp: &str,
    peer_binding_fp: &str,
    issued_at_ms: u64,
) -> Result<EncryptedPayload> {
    validate_call_nonce(caller_call_nonce)?;
    let rng = ring::rand::SystemRandom::new();
    let mut nonce_bytes = [0u8; 12];
    for _ in 0..8 {
        rng.fill(&mut nonce_bytes).map_err(|_| {
            BifrostError::Config("generate open_call random nonce failed".to_string())
        })?;
        if nonce_bytes != [0u8; 12] {
            break;
        }
    }
    if nonce_bytes == [0u8; 12] {
        return Err(BifrostError::Config(
            "CSPRNG failed to produce non-zero open_call nonce".to_string(),
        ));
    }

    let key_bytes = derive_open_call_key_v3(
        shared_secret,
        caller_ephemeral_pub,
        client_ephemeral_pub,
        client_instance_id,
        command_kind,
        &nonce_bytes,
        caller_call_nonce,
        caller_long_term_fp,
        peer_binding_fp,
    )?;

    let aad = build_open_call_aad_v3(caller_call_nonce, command_kind, client_instance_id);
    let aad_json = serde_json::to_vec(&aad)
        .map_err(|e| BifrostError::Config(format!("serialize open_call v3 aad: {e}")))?;
    let plaintext = serde_json::to_vec(&OpenCallPlaintextWrite {
        issued_at_ms,
        command,
    })
    .map_err(|e| BifrostError::Config(format!("serialize open_call v3 plaintext: {e}")))?;

    let unbound = UnboundKey::new(&CHACHA20_POLY1305, &key_bytes)
        .map_err(|_| BifrostError::Config("build open_call v3 encrypt key failed".to_string()))?;
    let key = LessSafeKey::new(unbound);

    let mut in_out = plaintext;
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad_json),
            &mut in_out,
        )
        .map_err(|_| BifrostError::Config("encrypt open_call v3 payload failed".to_string()))?;

    let engine = base64::engine::general_purpose::STANDARD;
    Ok(EncryptedPayload {
        version: E2EE_PROTOCOL_VERSION,
        nonce: engine.encode(nonce_bytes),
        ciphertext: engine.encode(in_out),
        tag: engine.encode(tag.as_ref()),
        aad: Some(aad),
    })
}

#[derive(Debug)]
pub struct DecryptedOpenCallV3 {
    pub command: RemoteCommand,
    pub caller_call_nonce: String,
    pub nonce_bytes: [u8; 12],
    pub issued_at_ms: u64,
}

#[allow(clippy::too_many_arguments)]
pub fn decrypt_open_call_command_v3(
    payload: &EncryptedPayload,
    shared_secret: &[u8],
    caller_ephemeral_pub: &str,
    client_ephemeral_pub: &str,
    local_client_instance_id: &str,
    outer_command_kind: CommandKind,
    caller_long_term_fp: &str,
    peer_binding_fp: &str,
    now_ms: u64,
) -> Result<DecryptedOpenCallV3> {
    if payload.version != E2EE_PROTOCOL_VERSION {
        return Err(BifrostError::Config(format!(
            "unsupported open_call encryption version {} (expected {}); refusing downgrade",
            payload.version, E2EE_PROTOCOL_VERSION
        )));
    }
    let wire_aad = payload.aad.as_ref().ok_or_else(|| {
        BifrostError::Config(
            "encrypted open_call v3 payload requires authenticated AAD".to_string(),
        )
    })?;
    let caller_call_nonce = wire_aad.call_id.as_str();
    validate_call_nonce(caller_call_nonce)?;

    let expected_aad = build_open_call_aad_v3(
        caller_call_nonce,
        outer_command_kind,
        local_client_instance_id,
    );
    if wire_aad != &expected_aad {
        return Err(BifrostError::Config(
            "encrypted open_call AAD does not match expected target context".to_string(),
        ));
    }

    let engine = base64::engine::general_purpose::STANDARD;
    let nonce_raw = engine
        .decode(&payload.nonce)
        .map_err(|e| BifrostError::Config(format!("invalid open_call nonce: {e}")))?;
    let nonce_bytes: [u8; 12] = nonce_raw.try_into().map_err(|_| {
        BifrostError::Config("encrypted open_call nonce must be 12 bytes".to_string())
    })?;
    if nonce_bytes == [0u8; 12] {
        return Err(BifrostError::Config(
            "open_call v3 rejects all-zero nonce".to_string(),
        ));
    }

    let ciphertext = engine
        .decode(&payload.ciphertext)
        .map_err(|e| BifrostError::Config(format!("invalid open_call ciphertext: {e}")))?;
    let tag = engine
        .decode(&payload.tag)
        .map_err(|e| BifrostError::Config(format!("invalid open_call tag: {e}")))?;
    if tag.len() != 16 {
        return Err(BifrostError::Config(format!(
            "invalid open_call tag length: {}",
            tag.len()
        )));
    }

    let key_bytes = derive_open_call_key_v3(
        shared_secret,
        caller_ephemeral_pub,
        client_ephemeral_pub,
        local_client_instance_id,
        outer_command_kind,
        &nonce_bytes,
        caller_call_nonce,
        caller_long_term_fp,
        peer_binding_fp,
    )?;

    let aad_json = serde_json::to_vec(&expected_aad)
        .map_err(|e| BifrostError::Config(format!("serialize expected open_call aad: {e}")))?;
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, &key_bytes)
        .map_err(|_| BifrostError::Config("build open_call v3 decrypt key failed".to_string()))?;
    let key = LessSafeKey::new(unbound);

    let mut in_out = ciphertext;
    in_out.extend_from_slice(&tag);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad_json),
            &mut in_out,
        )
        .map_err(|_| {
            BifrostError::Config("encrypted open_call authentication failed".to_string())
        })?;

    let envelope: OpenCallPlaintextRead = serde_json::from_slice(plaintext)
        .map_err(|e| BifrostError::Config(format!("decode open_call v3 plaintext: {e}")))?;
    if now_ms.abs_diff(envelope.issued_at_ms) > OPEN_CALL_MAX_AGE_MS {
        return Err(BifrostError::Config(
            "encrypted open_call timestamp is outside the freshness window".to_string(),
        ));
    }

    Ok(DecryptedOpenCallV3 {
        command: envelope.command,
        caller_call_nonce: caller_call_nonce.to_string(),
        nonce_bytes,
        issued_at_ms: envelope.issued_at_ms,
    })
}

pub fn encrypt_call_payload_v3<T: Serialize>(
    payload: &T,
    subkey: &[u8; 32],
    expected_aad: &EnvelopeAad,
) -> Result<EncryptedPayload> {
    if expected_aad.version != E2EE_PROTOCOL_VERSION {
        return Err(BifrostError::Config(format!(
            "call payload v3 requires AAD version {}",
            E2EE_PROTOCOL_VERSION
        )));
    }
    let plaintext = serde_json::to_vec(payload)
        .map_err(|e| BifrostError::Config(format!("encode v3 call payload json: {e}")))?;
    let aad_json = serde_json::to_vec(expected_aad)
        .map_err(|e| BifrostError::Config(format!("serialize v3 call payload aad: {e}")))?;

    let unbound = UnboundKey::new(&CHACHA20_POLY1305, subkey)
        .map_err(|_| BifrostError::Config("build v3 call encrypt key failed".to_string()))?;
    let key = LessSafeKey::new(unbound);

    let nonce_bytes = counter_nonce(expected_aad.direction, expected_aad.seq);
    let mut in_out = plaintext;
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad_json),
            &mut in_out,
        )
        .map_err(|_| BifrostError::Config("encrypt v3 call payload failed".to_string()))?;

    let engine = base64::engine::general_purpose::STANDARD;
    Ok(EncryptedPayload {
        version: E2EE_PROTOCOL_VERSION,
        nonce: engine.encode(nonce_bytes),
        ciphertext: engine.encode(in_out),
        tag: engine.encode(tag.as_ref()),
        aad: Some(expected_aad.clone()),
    })
}

pub fn decrypt_call_payload_v3<T: DeserializeOwned>(
    payload: &EncryptedPayload,
    subkey: &[u8; 32],
    expected_aad: &EnvelopeAad,
) -> Result<T> {
    if payload.version != E2EE_PROTOCOL_VERSION {
        return Err(BifrostError::Config(format!(
            "unsupported call frame encryption version {} (expected {}); refusing downgrade",
            payload.version, E2EE_PROTOCOL_VERSION
        )));
    }
    if payload.nonce.is_empty() || payload.tag.is_empty() {
        return Err(BifrostError::Config(
            "encrypted call frame missing nonce or authentication tag".to_string(),
        ));
    }
    verify_encrypted_payload_counter_nonce(payload, expected_aad.direction, expected_aad.seq)?;
    if payload.aad.as_ref() != Some(expected_aad) {
        return Err(BifrostError::Config(
            "encrypted call frame AAD does not match expected direction/seq/frame_type".to_string(),
        ));
    }

    let engine = base64::engine::general_purpose::STANDARD;
    let nonce_raw = engine
        .decode(&payload.nonce)
        .map_err(|e| BifrostError::Config(format!("invalid v3 call payload nonce: {e}")))?;
    let nonce_bytes: [u8; 12] = nonce_raw.try_into().map_err(|_| {
        BifrostError::Config("encrypted v3 call payload nonce must be 12 bytes".to_string())
    })?;
    let ciphertext = engine
        .decode(&payload.ciphertext)
        .map_err(|e| BifrostError::Config(format!("invalid v3 call payload ciphertext: {e}")))?;
    let tag = engine
        .decode(&payload.tag)
        .map_err(|e| BifrostError::Config(format!("invalid v3 call payload tag: {e}")))?;
    if tag.len() != 16 {
        return Err(BifrostError::Config(format!(
            "invalid v3 call payload tag length: {}",
            tag.len()
        )));
    }

    let aad_json = serde_json::to_vec(expected_aad)
        .map_err(|e| BifrostError::Config(format!("serialize expected v3 call aad: {e}")))?;
    let unbound = UnboundKey::new(&CHACHA20_POLY1305, subkey)
        .map_err(|_| BifrostError::Config("build v3 call decrypt key failed".to_string()))?;
    let key = LessSafeKey::new(unbound);

    let mut in_out = ciphertext;
    in_out.extend_from_slice(&tag);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad_json),
            &mut in_out,
        )
        .map_err(|_| {
            BifrostError::Config("encrypted call payload authentication failed".to_string())
        })?;

    serde_json::from_slice(plaintext)
        .map_err(|e| BifrostError::Config(format!("decode v3 call payload json: {e}")))
}

pub fn derive_open_call_session_key(
    shared_secret: &[u8],
    _grant_id: &str,
    caller_ephemeral_pub: Option<&str>,
    client_ephemeral_pub: Option<&str>,
    command_kind: CommandKind,
    // P0-A #4 channel binding: long-term key fingerprints of both peers.
    // Empty string == no binding (legacy). Caller and target MUST pass the
    // SAME values in the SAME order or the derived key will not match.
    caller_long_term_fp: &str,
    client_long_term_fp: &str,
) -> Result<[u8; 32]> {
    // v5 callers no longer see grant_id, so the open-call key schedule cannot
    // depend on it. The grant_id parameter is kept for source compatibility.
    let salt = Salt::new(HKDF_SHA256, b"bifrost-open-call-v5");
    let prk = salt.extract(shared_secret);

    let caller_pub = decode_base64_or_raw(caller_ephemeral_pub.unwrap_or_default());
    let client_pub = decode_base64_or_raw(client_ephemeral_pub.unwrap_or_default());
    let info_parts: [&[u8]; 6] = [
        OPEN_CALL_HKDF_INFO_PREFIX,
        caller_pub.as_slice(),
        client_pub.as_slice(),
        command_kind.as_str().as_bytes(),
        caller_long_term_fp.as_bytes(),
        client_long_term_fp.as_bytes(),
    ];

    let okm = prk.expand(&info_parts, SessionKeyLen).map_err(|_| {
        BifrostError::Config("expand remote invoke open_call key failed".to_string())
    })?;

    let mut session_key = [0u8; 32];
    okm.fill(&mut session_key)
        .map_err(|_| BifrostError::Config("fill remote invoke open_call key failed".to_string()))?;
    Ok(session_key)
}

pub fn derive_call_session_key(
    shared_secret: &[u8],
    call_id: &str,
    caller_ephemeral_pub: Option<&str>,
    client_ephemeral_pub: Option<&str>,
    // P0-A #4 channel binding: see derive_open_call_session_key.
    caller_long_term_fp: &str,
    client_long_term_fp: &str,
) -> Result<[u8; 32]> {
    let salt = Salt::new(HKDF_SHA256, call_id.as_bytes());
    let prk = salt.extract(shared_secret);

    let caller_pub = decode_base64_or_raw(caller_ephemeral_pub.unwrap_or_default());
    let client_pub = decode_base64_or_raw(client_ephemeral_pub.unwrap_or_default());
    let info_parts: [&[u8]; 5] = [
        E2E_HKDF_INFO_PREFIX,
        caller_pub.as_slice(),
        client_pub.as_slice(),
        caller_long_term_fp.as_bytes(),
        client_long_term_fp.as_bytes(),
    ];
    let okm = prk
        .expand(&info_parts, SessionKeyLen)
        .map_err(|_| BifrostError::Config("expand remote invoke session key failed".to_string()))?;

    let mut session_key = [0u8; 32];
    okm.fill(&mut session_key)
        .map_err(|_| BifrostError::Config("fill remote invoke session key failed".to_string()))?;
    Ok(session_key)
}

pub fn decrypt_remote_command_payload(
    payload: &EncryptedPayload,
    session_key: &[u8; 32],
    expected_aad: EnvelopeAad,
) -> Result<RemoteCommand> {
    if payload.aad.is_none() {
        return Err(BifrostError::Config(
            "encrypted remote command payload requires authenticated AAD".to_string(),
        ));
    }
    if payload.aad.as_ref() != Some(&expected_aad) {
        return Err(BifrostError::Config(
            "encrypted remote command payload AAD does not match expected context".to_string(),
        ));
    }
    decrypt_encrypted_payload(payload, session_key, expected_aad)
}

pub fn encrypt_encrypted_payload<T>(
    payload: &T,
    session_key: &[u8; 32],
    aad: &EnvelopeAad,
) -> Result<EncryptedPayload>
where
    T: Serialize,
{
    let plaintext = serde_json::to_vec(payload)
        .map_err(|e| BifrostError::Config(format!("encode encrypted payload json: {}", e)))?;
    let aad_json = serde_json::to_vec(aad)
        .map_err(|e| BifrostError::Config(format!("serialize encrypted payload aad: {}", e)))?;

    let unbound = UnboundKey::new(&CHACHA20_POLY1305, session_key)
        .map_err(|_| BifrostError::Config("build remote invoke encrypt key failed".to_string()))?;
    let key = LessSafeKey::new(unbound);

    // P1-A: deterministic counter nonce (direction || seq) instead of random.
    // Still transmitted in payload.nonce so the peer decrypt path is unchanged.
    let nonce_bytes = counter_nonce(aad.direction, aad.seq);

    let mut in_out = plaintext;
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::from(aad_json),
            &mut in_out,
        )
        .map_err(|_| BifrostError::Config("encrypt remote invoke payload failed".to_string()))?;

    let engine = base64::engine::general_purpose::STANDARD;
    Ok(EncryptedPayload {
        version: aad.version,
        nonce: engine.encode(nonce_bytes),
        ciphertext: engine.encode(in_out),
        tag: engine.encode(tag.as_ref()),
        aad: Some(aad.clone()),
    })
}

pub fn encrypt_encrypted_payload_without_aad<T>(
    payload: &T,
    session_key: &[u8; 32],
    version: u32,
) -> Result<EncryptedPayload>
where
    T: Serialize,
{
    let plaintext = serde_json::to_vec(payload)
        .map_err(|e| BifrostError::Config(format!("encode encrypted payload json: {}", e)))?;

    let unbound = UnboundKey::new(&CHACHA20_POLY1305, session_key)
        .map_err(|_| BifrostError::Config("build remote invoke encrypt key failed".to_string()))?;
    let key = LessSafeKey::new(unbound);

    let mut nonce_bytes = [0u8; 12];
    ring::rand::SystemRandom::new()
        .fill(&mut nonce_bytes)
        .map_err(|_| BifrostError::Config("generate encrypted payload nonce failed".to_string()))?;

    let mut in_out = plaintext;
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::empty(),
            &mut in_out,
        )
        .map_err(|_| BifrostError::Config("encrypt remote invoke payload failed".to_string()))?;

    let engine = base64::engine::general_purpose::STANDARD;
    Ok(EncryptedPayload {
        version,
        nonce: engine.encode(nonce_bytes),
        ciphertext: engine.encode(in_out),
        tag: engine.encode(tag.as_ref()),
        aad: None,
    })
}

/// P1-A: counter-nonce variant of the no-AAD frame encryptor.
///
/// Identical wire format to `encrypt_encrypted_payload_without_aad` (empty AEAD
/// AAD, nonce transmitted in `payload.nonce`), but the nonce is a deterministic
/// `direction || seq` counter instead of a random value. Because both peers
/// share ONE call session key, encoding the direction in the nonce prefix keeps
/// the caller->client and client->caller nonce spaces disjoint, and the seq
/// keeps each direction collision-free. The peer decrypt path is unchanged: it
/// still reads the transmitted nonce, so this is fully wire-compatible.
///
/// CALLER CONTRACT: for a given (session_key, direction) the caller MUST pass a
/// strictly unique `seq`. Frames use seq = 1.. and call-exit uses seq = 0.
pub fn encrypt_encrypted_payload_counter<T>(
    payload: &T,
    session_key: &[u8; 32],
    version: u32,
    direction: FrameDirection,
    seq: u64,
) -> Result<EncryptedPayload>
where
    T: Serialize,
{
    let plaintext = serde_json::to_vec(payload)
        .map_err(|e| BifrostError::Config(format!("encode encrypted payload json: {}", e)))?;

    let unbound = UnboundKey::new(&CHACHA20_POLY1305, session_key)
        .map_err(|_| BifrostError::Config("build remote invoke encrypt key failed".to_string()))?;
    let key = LessSafeKey::new(unbound);

    let nonce_bytes = counter_nonce(direction, seq);

    let mut in_out = plaintext;
    let tag = key
        .seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce_bytes),
            Aad::empty(),
            &mut in_out,
        )
        .map_err(|_| BifrostError::Config("encrypt remote invoke payload failed".to_string()))?;

    let engine = base64::engine::general_purpose::STANDARD;
    Ok(EncryptedPayload {
        version,
        nonce: engine.encode(nonce_bytes),
        ciphertext: engine.encode(in_out),
        tag: engine.encode(tag.as_ref()),
        aad: None,
    })
}

fn decrypt_encrypted_payload<T>(
    payload: &EncryptedPayload,
    session_key: &[u8; 32],
    expected_aad: EnvelopeAad,
) -> Result<T>
where
    T: DeserializeOwned,
{
    let engine = base64::engine::general_purpose::STANDARD;
    let nonce_bytes = engine
        .decode(&payload.nonce)
        .map_err(|e| BifrostError::Config(format!("invalid encrypted payload nonce: {}", e)))?;
    if nonce_bytes.len() != 12 {
        return Err(BifrostError::Config(format!(
            "invalid encrypted payload nonce length: {}",
            nonce_bytes.len()
        )));
    }

    let ciphertext = engine.decode(&payload.ciphertext).map_err(|e| {
        BifrostError::Config(format!("invalid encrypted payload ciphertext: {}", e))
    })?;
    let tag = engine
        .decode(&payload.tag)
        .map_err(|e| BifrostError::Config(format!("invalid encrypted payload tag: {}", e)))?;
    if tag.len() != 16 {
        return Err(BifrostError::Config(format!(
            "invalid encrypted payload tag length: {}",
            tag.len()
        )));
    }

    if payload.aad.as_ref() != Some(&expected_aad) {
        return Err(BifrostError::Config(
            "encrypted payload AAD does not match expected context".to_string(),
        ));
    }
    let aad_json = serde_json::to_vec(&expected_aad)
        .map_err(|e| BifrostError::Config(format!("serialize encrypted payload aad: {}", e)))?;

    let unbound = UnboundKey::new(&CHACHA20_POLY1305, session_key)
        .map_err(|_| BifrostError::Config("build remote invoke decrypt key failed".to_string()))?;
    let key = LessSafeKey::new(unbound);

    let mut in_out = ciphertext;
    in_out.extend_from_slice(&tag);

    let mut nonce_array = [0u8; 12];
    nonce_array.copy_from_slice(&nonce_bytes);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_array),
            Aad::from(aad_json),
            &mut in_out,
        )
        .map_err(|_| BifrostError::Config("encrypted payload authentication failed".to_string()))?;

    serde_json::from_slice(plaintext)
        .map_err(|e| BifrostError::Config(format!("decode remote invoke payload json: {}", e)))
}

pub fn decrypt_encrypted_payload_without_aad<T>(
    payload: &EncryptedPayload,
    session_key: &[u8; 32],
) -> Result<T>
where
    T: DeserializeOwned,
{
    let engine = base64::engine::general_purpose::STANDARD;
    let nonce_bytes = engine
        .decode(&payload.nonce)
        .map_err(|e| BifrostError::Config(format!("invalid encrypted payload nonce: {}", e)))?;
    if nonce_bytes.len() != 12 {
        return Err(BifrostError::Config(format!(
            "invalid encrypted payload nonce length: {}",
            nonce_bytes.len()
        )));
    }

    let ciphertext = engine.decode(&payload.ciphertext).map_err(|e| {
        BifrostError::Config(format!("invalid encrypted payload ciphertext: {}", e))
    })?;
    let tag = engine
        .decode(&payload.tag)
        .map_err(|e| BifrostError::Config(format!("invalid encrypted payload tag: {}", e)))?;
    if tag.len() != 16 {
        return Err(BifrostError::Config(format!(
            "invalid encrypted payload tag length: {}",
            tag.len()
        )));
    }

    let unbound = UnboundKey::new(&CHACHA20_POLY1305, session_key)
        .map_err(|_| BifrostError::Config("build remote invoke decrypt key failed".to_string()))?;
    let key = LessSafeKey::new(unbound);

    let mut in_out = ciphertext;
    in_out.extend_from_slice(&tag);

    let mut nonce_array = [0u8; 12];
    nonce_array.copy_from_slice(&nonce_bytes);
    let plaintext = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce_array),
            Aad::empty(),
            &mut in_out,
        )
        .map_err(|_| BifrostError::Config("encrypted payload authentication failed".to_string()))?;

    serde_json::from_slice(plaintext)
        .map_err(|e| BifrostError::Config(format!("decode remote invoke payload json: {}", e)))
}

fn decode_base64_or_raw(value: &str) -> Vec<u8> {
    if value.is_empty() {
        return Vec::new();
    }

    let engine = base64::engine::general_purpose::STANDARD;
    match engine.decode(value) {
        Ok(decoded) if !decoded.is_empty() => decoded,
        _ => value.as_bytes().to_vec(),
    }
}

struct SessionKeyLen;

impl ring::hkdf::KeyType for SessionKeyLen {
    fn len(&self) -> usize {
        32
    }
}
