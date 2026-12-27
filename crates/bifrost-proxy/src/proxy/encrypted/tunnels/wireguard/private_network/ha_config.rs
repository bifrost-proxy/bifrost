//! Explicit Linux-only active/passive configuration; secrets are file-backed.
use super::{
    authority::{FenceError, Id},
    etcd::TlsEtcdTransport,
};
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use serde::Deserialize;
use std::{
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    mode: String,
    network_id: String,
    gateway_id: String,
    etcd_origin: String,
    etcd_cluster_id: String,
    etcd_ca_file: PathBuf,
    etcd_client_cert_file: PathBuf,
    etcd_client_key_file: PathBuf,
    etcd_auth_token_file: PathBuf,
    credential_commitment_key_file: PathBuf,
    lease_ttl_seconds: u64,
    renewal_interval_seconds: u64,
    request_timeout_ms: u64,
}
pub(super) fn id(s: &str) -> Option<Id> {
    let u = uuid::Uuid::parse_str(s).ok()?;
    (!u.is_nil() && u.to_string() == s).then(|| u.as_u128())
}
fn read(path: &Path, max: usize, secret: bool) -> Result<Vec<u8>, FenceError> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .map_err(|_| FenceError::InvalidMetadata)?;
    let m = file.metadata().map_err(|_| FenceError::InvalidMetadata)?;
    if !m.is_file() || m.len() > max as u64 {
        return Err(FenceError::InvalidMetadata);
    }
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::PermissionsExt;
        if m.permissions().mode() & 0o077 != 0 {
            return Err(FenceError::InvalidMetadata);
        }
    }
    #[cfg(not(unix))]
    if secret {
        return Err(FenceError::InvalidMetadata);
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| FenceError::InvalidMetadata)?;
    if bytes.is_empty() || bytes.len() > max {
        return Err(FenceError::InvalidMetadata);
    }
    Ok(bytes)
}
impl Config {
    pub(super) fn parse(json: &str) -> Result<Self, FenceError> {
        if json.len() > 32 * 1024 {
            return Err(FenceError::InvalidMetadata);
        }
        let c: Self = serde_json::from_str(json).map_err(|_| FenceError::InvalidMetadata)?;
        let paths = [
            &c.etcd_ca_file,
            &c.etcd_client_cert_file,
            &c.etcd_client_key_file,
            &c.etcd_auth_token_file,
            &c.credential_commitment_key_file,
        ];
        let deadline = Duration::from_millis(c.request_timeout_ms);
        let cluster = c
            .etcd_cluster_id
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0 && n.to_string() == c.etcd_cluster_id);
        let u = url::Url::parse(&c.etcd_origin).map_err(|_| FenceError::InvalidMetadata)?;
        if c.mode != "active_standby"
            || id(&c.network_id).is_none()
            || id(&c.gateway_id).is_none()
            || c.network_id == c.gateway_id
            || cluster.is_none()
            || u.scheme() != "https"
            || u.host().is_none()
            || u.path() != "/"
            || !u.username().is_empty()
            || u.password().is_some()
            || u.query().is_some()
            || u.fragment().is_some()
            || paths.iter().any(|p| !p.is_absolute())
            || paths
                .iter()
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                != paths.len()
            || !(12..=60).contains(&c.lease_ttl_seconds)
            || !(1..=10).contains(&c.renewal_interval_seconds)
            || !(100..=1000).contains(&c.request_timeout_ms)
            || c.interval() + deadline * 4 + Duration::from_secs(1) >= c.local_ttl()
        {
            return Err(FenceError::InvalidMetadata);
        }
        Ok(c)
    }
    pub(super) fn network(&self) -> Id {
        id(&self.network_id).expect("validated")
    }
    pub(super) fn gateway(&self) -> Id {
        id(&self.gateway_id).expect("validated")
    }
    pub(super) fn ttl(&self) -> u64 {
        self.lease_ttl_seconds
    }
    pub(super) fn local_ttl(&self) -> Duration {
        Duration::from_secs(self.lease_ttl_seconds / 2)
    }
    pub(super) fn interval(&self) -> Duration {
        Duration::from_secs(self.renewal_interval_seconds)
    }
    pub(super) fn credential_key(&self) -> Result<[u8; 32], FenceError> {
        let key: [u8; 32] = read(&self.credential_commitment_key_file, 32, true)?
            .try_into()
            .map_err(|_| FenceError::InvalidMetadata)?;
        if key == [0; 32] {
            return Err(FenceError::InvalidMetadata);
        }
        Ok(key)
    }
    pub(super) fn transport(&self) -> Result<TlsEtcdTransport, FenceError> {
        let ca = read(&self.etcd_ca_file, 512 * 1024, false)?;
        let cert = read(&self.etcd_client_cert_file, 512 * 1024, false)?;
        let key = read(&self.etcd_client_key_file, 128 * 1024, true)?;
        let token = read(&self.etcd_auth_token_file, 16 * 1024, true)?;
        let ca = CertificateDer::pem_slice_iter(&ca)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| FenceError::InvalidMetadata)?;
        let cert = CertificateDer::pem_slice_iter(&cert)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| FenceError::InvalidMetadata)?;
        let key = PrivateKeyDer::from_pem_slice(&key).map_err(|_| FenceError::InvalidMetadata)?;
        let token = String::from_utf8(token)
            .map_err(|_| FenceError::InvalidMetadata)?
            .trim()
            .to_owned();
        let deadline = Duration::from_millis(self.request_timeout_ms);
        let transport = TlsEtcdTransport::new(
            &self.etcd_origin,
            ca,
            cert,
            key,
            token,
            self.etcd_cluster_id
                .parse()
                .map_err(|_| FenceError::InvalidMetadata)?,
            deadline,
        )?;
        let path = self.etcd_auth_token_file.clone();
        Ok(transport.with_token_provider(move || {
            let value = read(&path, 16 * 1024, true)?;
            let value = String::from_utf8(value)
                .map_err(|_| FenceError::Unavailable)?
                .trim()
                .to_owned();
            if value.is_empty() || !value.bytes().all(|c| c.is_ascii_graphic()) {
                return Err(FenceError::Unavailable);
            }
            Ok(value)
        }))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_plaintext_and_missing_key() {
        let c = serde_json::json!({"mode":"active_standby","network_id":uuid::Uuid::from_u128(8).to_string(),"gateway_id":uuid::Uuid::from_u128(9).to_string(),"etcd_origin":"https://localhost:2379","etcd_cluster_id":"1","etcd_ca_file":"/ca","etcd_client_cert_file":"/cert","etcd_client_key_file":"/key","etcd_auth_token_file":"/token","credential_commitment_key_file":"/commitment","lease_ttl_seconds":20,"renewal_interval_seconds":1,"request_timeout_ms":500});
        assert!(Config::parse(&c.to_string()).is_ok());
        let mut bad = c.clone();
        bad["etcd_origin"] = "http://localhost:2379".into();
        assert!(Config::parse(&bad.to_string()).is_err());
        bad = c;
        bad.as_object_mut()
            .unwrap()
            .remove("credential_commitment_key_file");
        assert!(Config::parse(&bad.to_string()).is_err());
    }
}
