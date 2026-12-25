use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair};
use serde_json::{Map, Value};
use unicode_normalization::UnicodeNormalization;

use bifrost_core::{BifrostError, Result};

const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

pub fn canonical_json(value: &Value) -> Result<String> {
    serde_json::to_string(&canonicalize(value))
        .map_err(|e| BifrostError::Config(format!("serialize PoP canonical JSON failed: {e}")))
}

pub fn caller_pubkey_b64(key_pair: &Ed25519KeyPair) -> String {
    base64::engine::general_purpose::STANDARD
        .encode(ed25519_spki_der(key_pair.public_key().as_ref()))
}

pub fn sign_envelope(mut body: Value, key_pair: &Ed25519KeyPair) -> Result<Value> {
    let object = body
        .as_object_mut()
        .ok_or_else(|| BifrostError::Config("PoP body must be a JSON object".to_string()))?;
    object.insert("ts".to_string(), Value::from(now_millis()));
    object.insert("nonce".to_string(), Value::String(random_nonce_hex()?));
    object.insert(
        "caller_pubkey".to_string(),
        Value::String(caller_pubkey_b64(key_pair)),
    );
    object.remove("signature");

    let payload = canonical_json(&body)?;
    let signature = key_pair.sign(payload.as_bytes());
    body.as_object_mut().expect("PoP body object").insert(
        "signature".to_string(),
        Value::String(base64::engine::general_purpose::STANDARD.encode(signature.as_ref())),
    );
    Ok(body)
}

/// F-05: sign a caller ephemeral X25519 public key with the caller PoP Ed25519
/// long-term key using the context-bound, timestamped v2 format verified by the
/// target (`types::verify_caller_ephemeral_sig_v2`).
pub fn sign_ephemeral_pub_v2(
    key_pair: &Ed25519KeyPair,
    context_binding: &str,
    caller_long_term_fp: &str,
    caller_ephemeral_pub_b64: &str,
    timestamp_ms: u64,
) -> String {
    let payload = bifrost_admin::remote_invoke::types::build_ephemeral_signature_payload_v2(
        context_binding,
        caller_long_term_fp,
        caller_ephemeral_pub_b64,
        timestamp_ms,
    );
    let signature = key_pair.sign(payload.as_bytes());
    let sig_b64 = base64::engine::general_purpose::STANDARD.encode(signature.as_ref());
    bifrost_admin::remote_invoke::types::encode_ephemeral_sig_v2(timestamp_ms, &sig_b64)
}

#[cfg(test)]
pub fn sign_ephemeral_pub(
    key_pair: &Ed25519KeyPair,
    caller_fingerprint: &str,
    caller_ephemeral_pub_b64: &str,
) -> String {
    let payload = ephemeral_signature_payload(caller_fingerprint, caller_ephemeral_pub_b64);
    let signature = key_pair.sign(payload.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(signature.as_ref())
}

#[cfg(test)]
const EPHEMERAL_SIG_DOMAIN: &str = "bifrost-remote-ephemeral-v1";

#[cfg(test)]
fn ephemeral_signature_payload(caller_fingerprint: &str, caller_ephemeral_pub_b64: &str) -> String {
    serde_json::json!([
        EPHEMERAL_SIG_DOMAIN,
        caller_fingerprint,
        caller_fingerprint,
        "",
        caller_ephemeral_pub_b64,
        0u64,
    ])
    .to_string()
}

fn canonicalize(value: &Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.iter().map(canonicalize).collect()),
        Value::Object(map) => {
            let mut sorted = BTreeMap::new();
            for (key, value) in map {
                if key == "signature" {
                    continue;
                }
                sorted.insert(key.clone(), canonicalize(value));
            }
            let mut out = Map::new();
            for (key, value) in sorted {
                out.insert(key, value);
            }
            Value::Object(out)
        }
        Value::String(s) => Value::String(s.nfc().collect()),
        _ => value.clone(),
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn random_nonce_hex() -> Result<String> {
    let mut bytes = [0u8; 16];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| BifrostError::Config("generate PoP nonce failed".to_string()))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn ed25519_spki_der(public_key: &[u8]) -> Vec<u8> {
    let mut der = Vec::with_capacity(ED25519_SPKI_PREFIX.len() + public_key.len());
    der.extend_from_slice(&ED25519_SPKI_PREFIX);
    der.extend_from_slice(public_key);
    der
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_json_sorts_recursively_and_omits_signature() {
        let value = serde_json::json!({
            "z": 1,
            "signature": "ignored",
            "a": { "d": 4, "b": 2 },
            "c": [3, { "y": 2, "x": 1 }]
        });

        let rendered = canonical_json(&value).expect("canonical JSON");
        assert_eq!(
            rendered,
            r#"{"a":{"b":2,"d":4},"c":[3,{"x":1,"y":2}],"z":1}"#
        );
    }

    #[test]
    fn sign_envelope_adds_required_fields() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("pkcs8");
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("keypair");
        let signed = sign_envelope(serde_json::json!({ "client_instance_id": "c1" }), &key_pair)
            .expect("sign");

        assert!(signed.get("ts").and_then(Value::as_u64).is_some());
        assert_eq!(
            signed.get("nonce").and_then(Value::as_str).unwrap().len(),
            32
        );
        assert!(signed
            .get("caller_pubkey")
            .and_then(Value::as_str)
            .is_some());
        assert!(signed.get("signature").and_then(Value::as_str).is_some());
    }

    #[test]
    fn canonical_json_normalizes_strings_to_nfc() {
        let decomposed = "Cafe\u{0301}";
        let rendered = canonical_json(&serde_json::json!({
            "text": decomposed,
            "nested": { "path": decomposed }
        }))
        .expect("canonical JSON");

        assert_eq!(rendered, r#"{"nested":{"path":"Café"},"text":"Café"}"#);
    }

    // P0-A: the caller signature MUST verify against the exact payload the
    // target reconstructs. This test rebuilds that payload verbatim (domain,
    // fp, fp, empty peer fp, ephemeral pub, ts=0) and verifies the signature
    // with the caller PoP public key, catching any caller/target drift.
    #[test]
    fn sign_ephemeral_pub_verifies_against_target_payload() {
        use ring::signature::{UnparsedPublicKey, ED25519};
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("pkcs8");
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("keypair");
        let fp = "cafefeed";
        let eph = "oaNKFHB0HF2375h+0cywBEOqPbh1zUga5nvlpAaxhk0=";
        let sig_b64 = sign_ephemeral_pub(&key_pair, fp, eph);
        let sig = base64::engine::general_purpose::STANDARD
            .decode(sig_b64)
            .expect("decode sig");
        // Rebuild the exact target-side payload shape.
        let expected_payload =
            serde_json::json!(["bifrost-remote-ephemeral-v1", fp, fp, "", eph, 0u64,]).to_string();
        UnparsedPublicKey::new(&ED25519, key_pair.public_key().as_ref())
            .verify(expected_payload.as_bytes(), &sig)
            .expect("signature must verify against target payload");
        // A tampered ephemeral pub must NOT verify with the original signature.
        let tampered = serde_json::json!([
            "bifrost-remote-ephemeral-v1",
            fp,
            fp,
            "",
            "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
            0u64,
        ])
        .to_string();
        assert!(
            UnparsedPublicKey::new(&ED25519, key_pair.public_key().as_ref())
                .verify(tampered.as_bytes(), &sig)
                .is_err()
        );
    }

    #[test]
    fn sign_ephemeral_pub_v2_roundtrips_with_admin_verifier() {
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).expect("pkcs8");
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).expect("keypair");
        let pub_b64 = caller_pubkey_b64(&key_pair);
        let caller_fp = bifrost_admin::remote_invoke::types::fingerprint_long_term_pubkey(&pub_b64)
            .expect("caller fp");
        let ctx = bifrost_admin::remote_invoke::types::pair_code_binding_context("654321");
        let eph = "oaNKFHB0HF2375h+0cywBEOqPbh1zUga5nvlpAaxhk0=";
        let ts = now_millis();

        let wire_sig = sign_ephemeral_pub_v2(&key_pair, &ctx, &caller_fp, eph, ts);
        let verified = bifrost_admin::remote_invoke::types::verify_caller_ephemeral_sig_v2(
            &pub_b64,
            eph,
            &wire_sig,
            std::slice::from_ref(&ctx),
            ts,
        )
        .expect("v2 sig verifies");
        assert_eq!(verified, caller_fp);

        // Wrong context must fail verification.
        let wrong_ctx = bifrost_admin::remote_invoke::types::pair_code_binding_context("000000");
        assert!(
            bifrost_admin::remote_invoke::types::verify_caller_ephemeral_sig_v2(
                &pub_b64,
                eph,
                &wire_sig,
                &[wrong_ctx],
                ts,
            )
            .is_err()
        );
    }
}
