//! Signed, self-contained offline releases. No paths, registry URLs or embedded trust roots.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use ring::signature::{Ed25519KeyPair, KeyPair, UnparsedPublicKey, ED25519};

const DOMAIN: &[u8] = b"bifrost.plugin.v1\0";

/// The exact UTF-8 bytes are signed. Object key ordering and JSON number
/// normalization on a different platform must not change their meaning.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Artifact {
    payload: String,
    signature: String,
    publisher: String,
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ReleaseInfo {
    pub plugin: String,
    pub version: String,
    pub digest: String,
    pub publisher: String,
}

fn message(payload: &str) -> Vec<u8> {
    [DOMAIN, payload.as_bytes()].concat()
}

impl Artifact {
    pub fn sign(value: Value, private: &[u8]) -> std::result::Result<Self, String> {
        let key = Ed25519KeyPair::from_pkcs8(private).map_err(|_| "invalid signing key")?;
        let package: Package =
            serde_json::from_value(value).map_err(|_| "invalid plugin package")?;
        package.validate().map_err(|e| e.to_string())?;
        let payload = encode(&package).map_err(|e| e.to_string())?;
        let artifact = Self {
            signature: STANDARD.encode(key.sign(&message(&payload))),
            publisher: STANDARD.encode(key.public_key()),
            payload,
        };
        if encode(&artifact).map_err(|e| e.to_string())?.len() > 1024 * 1024 - 1024 {
            return Err("release exceeds plugin request limit".into());
        }
        Ok(artifact)
    }

    pub(super) fn verify(&self, publisher: &str) -> Result<Package> {
        ensure(self.publisher == publisher, "untrusted publisher")?;
        let decode = |s: &str| {
            STANDARD
                .decode(s)
                .map_err(|_| Error::Invalid("invalid signature encoding"))
        };
        UnparsedPublicKey::new(&ED25519, decode(publisher)?)
            .verify(&message(&self.payload), &decode(&self.signature)?)
            .map_err(|_| Error::Invalid("release signature mismatch"))?;
        Ok(serde_json::from_str(&self.payload)?)
    }

    /// Verify index metadata against the signed payload before selecting a release.
    pub fn inspect(&self, publisher: &str) -> std::result::Result<ReleaseInfo, String> {
        let p = self.verify(publisher).map_err(|e| e.to_string())?;
        Ok(ReleaseInfo {
            plugin: p.manifest.id,
            version: p.manifest.version,
            digest: digest(&self.payload),
            publisher: publisher.to_owned(),
        })
    }
}
