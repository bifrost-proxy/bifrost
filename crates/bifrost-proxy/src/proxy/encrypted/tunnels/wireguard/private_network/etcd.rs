//! etcd v3 JSON-gateway authority adapter for the opt-in private network.
//! Only intended for a trusted, authenticated etcd quorum. Do not issue
//! lease revoke/delete/restore while an old gateway might still serve.
//! This is not wired to the gateway data plane and does not configure a VIP.
use super::authority::{
    FenceError, GatewayAuthority, Id, LeaseGrant, LeaseRequest, SnapshotVersion,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer},
    ClientConfig, RootCertStore,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{io::Read, sync::Arc, time::Duration};
use url::Url;

const MAX_SNAPSHOT_BYTES: usize = 512 * 1024;
const MAX_RESPONSE_BYTES: usize = 2 * 1024 * 1024;
const TXN: &str = "/v3/kv/txn";
const GRANT: &str = "/v3/lease/grant";

/// Private control-plane transport. Implementation must not transparently
/// retry ambiguous writes, redirect, use environment proxies, or fall back
/// to unencrypted HTTP.
pub(super) trait EtcdTransport {
    fn post(&self, path: &str, body: Value) -> Result<Value, FenceError>;
}

pub(super) struct TlsEtcdTransport {
    origin: String,
    agent: ureq::Agent,
    token: String,
    token_provider: Option<Box<dyn Fn() -> Result<String, FenceError> + Send + Sync>>,
    cluster_id: u64,
}
impl TlsEtcdTransport {
    /// Trust only supplied etcd CA certificates and require a client
    /// certificate/key. The JSON gRPC gateway also needs an etcd auth token;
    /// TLS common-name identity alone isn't enough for its RBAC.
    pub(super) fn new(
        origin: &str,
        ca: Vec<CertificateDer<'static>>,
        cert: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        token: String,
        cluster_id: u64,
        deadline: Duration,
    ) -> Result<Self, FenceError> {
        let url = Url::parse(origin).map_err(|_| FenceError::InvalidMetadata)?;
        if url.scheme() != "https"
            || url.host().is_none()
            || url.path() != "/"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || cluster_id == 0
            || token.is_empty()
            || token.len() > 16 * 1024
            || !token.bytes().all(|c| c.is_ascii_graphic())
            || ca.is_empty()
            || cert.is_empty()
            || deadline.is_zero()
            || deadline > Duration::from_secs(5)
        {
            return Err(FenceError::InvalidMetadata);
        }
        // ureq owns the DER for its connector. Validate the configuration
        // eagerly as before, before any request can enter the transport.
        let convert = |chain: &[CertificateDer<'_>]| {
            chain
                .iter()
                .map(|c| ureq::tls::Certificate::from_der(c.as_ref()).to_owned())
                .collect::<Vec<_>>()
        };
        let root_certs = ureq::tls::RootCerts::new_with_certs(&convert(&ca));
        let kind = match &key {
            PrivateKeyDer::Pkcs1(_) => "RSA PRIVATE KEY",
            PrivateKeyDer::Pkcs8(_) => "PRIVATE KEY",
            PrivateKeyDer::Sec1(_) => "EC PRIVATE KEY",
            _ => return Err(FenceError::InvalidMetadata),
        };
        // ureq exposes the PEM parser but not its DER key-kind enum.
        let mut pem = zeroize::Zeroizing::new(String::with_capacity(
            key.secret_der().len().div_ceil(3) * 4 + 80,
        ));
        pem.push_str(&format!("-----BEGIN {kind}-----\n"));
        STANDARD.encode_string(key.secret_der(), &mut pem);
        pem.push_str(&format!("\n-----END {kind}-----\n"));
        let private_key = ureq::tls::PrivateKey::from_pem(pem.as_bytes())
            .map_err(|_| FenceError::InvalidMetadata)?;
        let client = ureq::tls::ClientCert::new_with_certs(&convert(&cert), private_key);
        let mut roots = RootCertStore::empty();
        for item in ca {
            roots.add(item).map_err(|_| FenceError::InvalidMetadata)?;
        }
        ClientConfig::builder_with_provider(bifrost_tls::crypto_provider())
            .with_safe_default_protocol_versions()
            .map_err(|_| FenceError::InvalidMetadata)?
            .with_root_certificates(roots)
            .with_client_auth_cert(cert, key)
            .map_err(|_| FenceError::InvalidMetadata)?;
        let tls = ureq::tls::TlsConfig::builder()
            .root_certs(root_certs)
            .client_cert(Some(client))
            .build();
        let agent = ureq::Agent::config_builder()
            .tls_config(tls)
            .max_redirects(0)
            .proxy(None)
            // No pooled connections (POSTs are never safe for transport
            // retries after an unknown result; avoid stale-pool retries).
            .max_idle_connections(0)
            .timeout_connect(Some(deadline))
            .timeout_per_read(Some(deadline))
            .timeout_per_write(Some(deadline))
            .timeout_global(Some(deadline))
            .build()
            .into();
        Ok(Self {
            origin: url.as_str().trim_end_matches('/').to_string(),
            agent,
            token,
            token_provider: None,
            cluster_id,
        })
    }
    pub(super) fn with_token_provider(
        mut self,
        provider: impl Fn() -> Result<String, FenceError> + Send + Sync + 'static,
    ) -> Self {
        self.token_provider = Some(Box::new(provider));
        self
    }
}
impl<T: EtcdTransport> EtcdTransport for Arc<T> {
    fn post(&self, path: &str, body: Value) -> Result<Value, FenceError> {
        (**self).post(path, body)
    }
}
impl EtcdTransport for TlsEtcdTransport {
    fn post(&self, path: &str, body: Value) -> Result<Value, FenceError> {
        if path != TXN && path != GRANT {
            return Err(FenceError::InvalidMetadata);
        }
        let token = match &self.token_provider {
            Some(provider) => provider()?,
            None => self.token.clone(),
        };
        let response = self
            .agent
            .post(format!("{}{}", self.origin, path))
            .header("Authorization", &token)
            .send_json(body)
            .map_err(|_| FenceError::Unavailable)?;
        // Never follow redirects or accept an unexpected API response.
        if response.status() != 200 {
            return Err(FenceError::Unavailable);
        }
        let mut bytes = Vec::new();
        response
            .into_body()
            .into_reader()
            .take(MAX_RESPONSE_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| FenceError::Unavailable)?;
        if bytes.len() > MAX_RESPONSE_BYTES {
            return Err(FenceError::Unavailable);
        }
        let result: Value = serde_json::from_slice(&bytes).map_err(|_| FenceError::Unavailable)?;
        if !result.is_object() || result.get("error").is_some() || result.get("code").is_some() {
            return Err(FenceError::Unavailable);
        }
        // A second independent etcd cluster is not a failover replica. Do
        // not accept responses from a misrouted/replaced authority cluster.
        if num(&result["header"]["cluster_id"])? != self.cluster_id {
            return Err(FenceError::Unavailable);
        }
        Ok(result)
    }
}

fn id_string(id: Id) -> String {
    format!("{id:032x}")
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    network: String,
    revision: u64,
    fingerprint: [u8; 32],
    // Canonical committed policy and identities (not private credential
    // material); the adapter checks exact SHA-256 bytes, not JSON ordering.
    payload: String,
    // Drain is durable. Existing local grants may remain valid UNTIL TTL,
    // so do not represent pending policy changes as committed.
    draining: bool,
}
impl Metadata {
    fn version(&self) -> SnapshotVersion {
        SnapshotVersion {
            revision: self.revision,
            fingerprint: self.fingerprint,
        }
    }
    fn validate(&self, network: Id) -> Result<(), FenceError> {
        if self.network != id_string(network) || self.revision == 0 {
            return Err(FenceError::InvalidSnapshot);
        }
        if self.payload.len() > MAX_SNAPSHOT_BYTES.div_ceil(3) * 4 {
            return Err(FenceError::InvalidSnapshot);
        }
        let bytes = STANDARD
            .decode(&self.payload)
            .map_err(|_| FenceError::InvalidSnapshot)?;
        if bytes.is_empty()
            || bytes.len() > MAX_SNAPSHOT_BYTES
            || <[u8; 32]>::from(Sha256::digest(&bytes)) != self.fingerprint
        {
            return Err(FenceError::InvalidSnapshot);
        }
        Ok(())
    }
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Owner {
    gateway: String,
    incarnation: String,
    epoch: u64,
    revision: u64,
    fingerprint: [u8; 32],
}
#[derive(Debug)]
struct Kv {
    modification: u64,
    lease: i64,
    value: Vec<u8>,
}
#[derive(Debug)]
struct Rows {
    meta: Option<Kv>,
    epoch: Option<Kv>,
    active: Option<Kv>,
}
#[derive(Clone)]
struct Keys {
    meta: String,
    epoch: String,
    active: String,
}
impl Keys {
    fn new(network: Id) -> Self {
        let prefix = format!("/bifrost/private-network/ha/v1/{}/", id_string(network));
        Self {
            meta: STANDARD.encode(format!("{prefix}metadata")),
            epoch: STANDARD.encode(format!("{prefix}epoch")),
            active: STANDARD.encode(format!("{prefix}active")),
        }
    }
}
fn num(v: &Value) -> Result<u64, FenceError> {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .ok_or(FenceError::Unavailable)
}
fn signed(v: &Value) -> Result<i64, FenceError> {
    v.as_str()
        .and_then(|s| s.parse().ok())
        .ok_or(FenceError::Unavailable)
}
fn json_bytes<T: Serialize>(item: &T) -> Result<Vec<u8>, FenceError> {
    serde_json::to_vec(item).map_err(|_| FenceError::InvalidMetadata)
}
fn json_read<T: for<'a> Deserialize<'a>>(bytes: &[u8]) -> Result<T, FenceError> {
    serde_json::from_slice(bytes).map_err(|_| FenceError::InvalidMetadata)
}
fn read_key(key: &str) -> Value {
    json!({"requestRange":{"key":key,"serializable":false}})
}
fn compare_key(key: &str, row: Option<&Kv>) -> Value {
    match row {
        Some(kv) => json!({"result":"EQUAL","target":"MOD","key":key,
                          "modRevision":kv.modification.to_string()}),
        None => json!({"result":"EQUAL","target":"VERSION","key":key,"version":"0"}),
    }
}
fn put(key: &str, value: &[u8], lease: Option<i64>) -> Value {
    let mut request = json!({"key":key,"value":STANDARD.encode(value)});
    if let Some(lease) = lease {
        request["lease"] = json!(lease.to_string());
    }
    json!({"requestPut":request})
}

fn parse_row(value: &Value, expected: &str) -> Result<Option<Kv>, FenceError> {
    let range = value
        .get("response_range")
        .and_then(Value::as_object)
        .ok_or(FenceError::Unavailable)?;
    // protobuf JSON may omit default fields, e.g. count=0 and empty kvs.
    let count = range.get("count").map(num).transpose()?.unwrap_or(0);
    let rows = match range.get("kvs") {
        Some(v) => v.as_array().ok_or(FenceError::Unavailable)?.as_slice(),
        None => &[],
    };
    if count != rows.len() as u64 || rows.len() > 1 {
        return Err(FenceError::Unavailable);
    }
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    if row.get("key").and_then(Value::as_str) != Some(expected) {
        return Err(FenceError::Unavailable);
    }
    let modification = num(&row["mod_revision"])?;
    let lease = row.get("lease").map(signed).transpose()?.unwrap_or(0);
    let value = STANDARD
        .decode(row["value"].as_str().ok_or(FenceError::Unavailable)?)
        .map_err(|_| FenceError::Unavailable)?;
    if modification == 0 || value.len() > MAX_RESPONSE_BYTES {
        return Err(FenceError::Unavailable);
    }
    Ok(Some(Kv {
        modification,
        lease,
        value,
    }))
}

fn rows(t: &impl EtcdTransport, keys: &Keys) -> Result<Rows, FenceError> {
    // One quorum-linearizable transaction read, not 3 separate snapshots.
    // gRPC gateway JSON emits canonical snake_case response fields.
    let result = t.post(
        TXN,
        json!({"compare":[],"success":[
        read_key(&keys.meta), read_key(&keys.epoch), read_key(&keys.active)
    ],"failure":[]}),
    )?;
    if result["succeeded"].as_bool() != Some(true) {
        return Err(FenceError::Unavailable);
    }
    let ops = result["responses"]
        .as_array()
        .ok_or(FenceError::Unavailable)?;
    if ops.len() != 3 {
        return Err(FenceError::Unavailable);
    }
    Ok(Rows {
        meta: parse_row(&ops[0], &keys.meta)?,
        epoch: parse_row(&ops[1], &keys.epoch)?,
        active: parse_row(&ops[2], &keys.active)?,
    })
}
fn read_metadata(rows: &Rows, network: Id) -> Result<Metadata, FenceError> {
    let m = rows.meta.as_ref().ok_or(FenceError::StaleSnapshot)?;
    if m.lease != 0 {
        return Err(FenceError::InvalidSnapshot);
    }
    let meta: Metadata = json_read(&m.value)?;
    meta.validate(network)?;
    Ok(meta)
}
fn read_epoch(rows: &Rows) -> Result<u64, FenceError> {
    let row = rows.epoch.as_ref().ok_or(FenceError::InvalidMetadata)?;
    if row.lease != 0 {
        return Err(FenceError::InvalidMetadata);
    }
    json_read::<u64>(&row.value)
}
fn cas(
    t: &impl EtcdTransport,
    keys: &Keys,
    before: &Rows,
    puts: Vec<Value>,
) -> Result<(), FenceError> {
    let expected = puts.len();
    let result = t.post(
        TXN,
        json!({"compare":[
        compare_key(&keys.meta,before.meta.as_ref()),
        compare_key(&keys.epoch,before.epoch.as_ref()),
        compare_key(&keys.active,before.active.as_ref())
    ],"success":puts,"failure":[]}),
    )?;
    if result["succeeded"].as_bool() == Some(true)
        && result["responses"].as_array().is_some_and(|v| {
            v.len() == expected && v.iter().all(|i| i.get("response_put").is_some())
        })
    {
        Ok(())
    } else {
        // No blind retry or lease release: a response failure can be ambiguous.
        Err(FenceError::Unavailable)
    }
}

/// Linux server clock that includes suspend time. Returning MAX on system
/// clock failure invalidates local leases and prevents further issuance.
#[cfg(target_os = "linux")]
pub(super) struct LinuxBootClock;
#[cfg(target_os = "linux")]
impl super::authority::Clock for LinuxBootClock {
    fn now(&self) -> Duration {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: points at a writable initialized timespec, no retention.
        let result = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
        if result != 0 || ts.tv_sec < 0 || !(0..1_000_000_000).contains(&ts.tv_nsec) {
            Duration::MAX
        } else {
            Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32)
        }
    }
}

pub(super) struct EtcdAuthority<T> {
    transport: T,
    network: Id,
    gateway: Id,
    // Unique random PROCESS identity. Never persist or share across restarts.
    incarnation: Id,
    ttl_seconds: u64,
    keys: Keys,
}
impl<T: EtcdTransport> EtcdAuthority<T> {
    pub(super) fn new(
        transport: T,
        network: Id,
        gateway: Id,
        ttl_seconds: u64,
    ) -> Result<Self, FenceError> {
        Self::with_incarnation(
            transport,
            network,
            gateway,
            uuid::Uuid::new_v4().as_u128(),
            ttl_seconds,
        )
    }

    fn with_incarnation(
        transport: T,
        network: Id,
        gateway: Id,
        incarnation: Id,
        ttl_seconds: u64,
    ) -> Result<Self, FenceError> {
        if network == 0 || gateway == 0 || incarnation == 0 || !(6..=60).contains(&ttl_seconds) {
            return Err(FenceError::InvalidMetadata);
        }
        Ok(Self {
            transport,
            network,
            gateway,
            incarnation,
            ttl_seconds,
            keys: Keys::new(network),
        })
    }
}
impl<T: EtcdTransport> GatewayAuthority for EtcdAuthority<T> {
    /// Must run off the data path, e.g. in a blocking task. Authority
    /// lease TTL is deliberately longer than local validity. Only an exact
    /// process incarnation can renew existing ownership. New ownership
    /// after etcd lease expiration advances a durable fencing epoch.
    fn renew(&self, request: LeaseRequest) -> Result<LeaseGrant, FenceError> {
        if request.network != self.network {
            return Err(FenceError::WrongNetwork);
        }
        if request.gateway != self.gateway {
            return Err(FenceError::WrongGateway);
        }
        let before = rows(&self.transport, &self.keys)?;
        let meta = read_metadata(&before, self.network)?;
        if meta.draining || meta.version() != request.local_version {
            return Err(FenceError::StaleSnapshot);
        }
        let old_epoch = read_epoch(&before)?;
        let epoch = if let Some(row) = before.active.as_ref() {
            let owner: Owner = json_read(&row.value)?;
            if row.lease <= 0
                || owner.epoch == 0
                || owner.epoch != old_epoch
                || owner.revision != meta.revision
                || owner.fingerprint != meta.fingerprint
            {
                return Err(FenceError::InvalidLease);
            }
            if owner.gateway != id_string(self.gateway)
                || owner.incarnation != id_string(self.incarnation)
            {
                // Legal owner may still be serving until its lease expires.
                return Err(FenceError::WrongGateway);
            }
            old_epoch
        } else {
            old_epoch.checked_add(1).ok_or(FenceError::InvalidLease)?
        };
        let lease = self
            .transport
            .post(GRANT, json!({"TTL":self.ttl_seconds.to_string()}))?;
        let ttl = num(&lease["TTL"])?;
        let id = signed(&lease["ID"])?;
        if id <= 0 || ttl < self.ttl_seconds || ttl > 3600 {
            return Err(FenceError::InvalidLease);
        }
        let owner = Owner {
            gateway: id_string(self.gateway),
            incarnation: id_string(self.incarnation),
            epoch,
            revision: meta.revision,
            fingerprint: meta.fingerprint,
        };
        let mut puts = Vec::with_capacity(2);
        if before.active.is_none() {
            puts.push(put(&self.keys.epoch, &json_bytes(&epoch)?, None));
        }
        puts.push(put(&self.keys.active, &json_bytes(&owner)?, Some(id)));
        // Atomically compare the current metadata, durable epoch and exact
        // leased owner record. Concurrent acquisition or policy/drain
        // changes make this transaction fail. Never delete the active key
        // or revoke a lease, including after ambiguous results.
        cas(&self.transport, &self.keys, &before, puts)?;
        // Fence derives deadline from start of overall renew operation.
        // Half requested TTL supplies a conservative buffer for timer
        // granularity, clock drift and control latency. This assumes a
        // suspend-aware monotonic gateway clock and trusted etcd quorum.
        Ok(LeaseGrant {
            network: self.network,
            owner: self.gateway,
            epoch,
            version: meta.version(),
            valid_for: Duration::from_secs(self.ttl_seconds / 2),
        })
    }
}

/// Administrative write path. This transport must have a separately scoped
/// etcd identity; gateway credentials must not be able to mutate metadata.
/// A snapshot change is staged with drain; commitment occurs only when
/// prior active lease key expired. No immediate revocation promise.
pub(super) struct SnapshotAdmin<T> {
    transport: T,
    network: Id,
    keys: Keys,
}
impl<T: EtcdTransport> SnapshotAdmin<T> {
    pub(super) fn new(transport: T, network: Id) -> Result<Self, FenceError> {
        if network == 0 {
            return Err(FenceError::InvalidMetadata);
        }
        Ok(Self {
            transport,
            network,
            keys: Keys::new(network),
        })
    }
    pub(super) fn read(&self) -> Result<(SnapshotVersion, Vec<u8>, bool), FenceError> {
        let before = rows(&self.transport, &self.keys)?;
        let meta = read_metadata(&before, self.network)?;
        Ok((
            meta.version(),
            STANDARD
                .decode(&meta.payload)
                .map_err(|_| FenceError::InvalidSnapshot)?,
            meta.draining,
        ))
    }

    /// Initial bootstrap only if all keys absent. Lost/corrupt epoch with
    /// existing metadata is an error, never reinitialize it.
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "Shared with the offline private_ha_admin example, never invoked by the serving gateway"
        )
    )]
    pub(super) fn initialize(&self, payload: &[u8]) -> Result<SnapshotVersion, FenceError> {
        let before = rows(&self.transport, &self.keys)?;
        if before.meta.is_some() || before.epoch.is_some() || before.active.is_some() {
            return Err(FenceError::InvalidMetadata);
        }
        let meta = self.build(1, payload)?;
        cas(
            &self.transport,
            &self.keys,
            &before,
            vec![
                put(&self.keys.meta, &json_bytes(&meta)?, None),
                put(&self.keys.epoch, &json_bytes(&0_u64)?, None),
            ],
        )?;
        Ok(meta.version())
    }
    /// Stop renewals; existing owner has until its conservative deadline.
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "Shared with the offline private_ha_admin example, never invoked by the serving gateway"
        )
    )]
    pub(super) fn drain(&self, expected: SnapshotVersion) -> Result<(), FenceError> {
        let before = rows(&self.transport, &self.keys)?;
        let mut meta = read_metadata(&before, self.network)?;
        read_epoch(&before)?;
        if meta.version() != expected {
            return Err(FenceError::StaleSnapshot);
        }
        if meta.draining {
            return Ok(());
        }
        meta.draining = true;
        cas(
            &self.transport,
            &self.keys,
            &before,
            vec![put(&self.keys.meta, &json_bytes(&meta)?, None)],
        )
    }
    /// No active key must remain. Snapshot commit is one CAS against current
    /// metadata, epoch and absence of active lease. It starts a new policy
    /// revision and permits a fresh owner to acquire only that new version.
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "Shared with the offline private_ha_admin example, never invoked by the serving gateway"
        )
    )]
    pub(super) fn publish(
        &self,
        expected: SnapshotVersion,
        payload: &[u8],
    ) -> Result<SnapshotVersion, FenceError> {
        let before = rows(&self.transport, &self.keys)?;
        let old = read_metadata(&before, self.network)?;
        read_epoch(&before)?;
        if old.version() != expected || !old.draining || before.active.is_some() {
            return Err(FenceError::StaleSnapshot);
        }
        let next = self.build(
            old.revision
                .checked_add(1)
                .ok_or(FenceError::InvalidSnapshot)?,
            payload,
        )?;
        cas(
            &self.transport,
            &self.keys,
            &before,
            vec![put(&self.keys.meta, &json_bytes(&next)?, None)],
        )?;
        Ok(next.version())
    }
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "Shared with the offline private_ha_admin example, never invoked by the serving gateway"
        )
    )]
    fn build(&self, revision: u64, payload: &[u8]) -> Result<Metadata, FenceError> {
        if payload.is_empty() || payload.len() > MAX_SNAPSHOT_BYTES {
            return Err(FenceError::InvalidSnapshot);
        }
        Ok(Metadata {
            network: id_string(self.network),
            revision,
            fingerprint: Sha256::digest(payload).into(),
            payload: STANDARD.encode(payload),
            draining: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{collections::HashMap, sync::Mutex};
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<FakeState>>);
    #[derive(Default)]
    struct FakeState {
        rows: HashMap<String, (u64, i64, String)>,
        lease: i64,
        rev: u64,
        fail_next_cas: bool,
        lose_after_cas: bool,
    }
    impl Fake {
        fn expire(&self) {
            self.0
                .lock()
                .unwrap()
                .rows
                .retain(|_, (_, lease, _)| *lease == 0);
        }
    }
    impl EtcdTransport for Fake {
        fn post(&self, path: &str, body: Value) -> Result<Value, FenceError> {
            let mut s = self.0.lock().unwrap();
            if path == GRANT {
                s.lease += 1;
                return Ok(json!({"ID":s.lease.to_string(),"TTL":body["TTL"]}));
            }
            assert_eq!(path, TXN);
            let compares = body["compare"].as_array().unwrap();
            let ok = compares.iter().all(|c| {
                let key = c["key"].as_str().unwrap();
                match c["target"].as_str().unwrap() {
                    "MOD" => s.rows.get(key).is_some_and(|(r, _, _)| {
                        r.to_string() == c["modRevision"].as_str().unwrap()
                    }),
                    "VERSION" => !s.rows.contains_key(key) && c["version"] == "0",
                    _ => panic!("unexpected compare"),
                }
            });
            if !compares.is_empty() && s.fail_next_cas {
                s.fail_next_cas = false;
                return Ok(json!({"succeeded":false}));
            }
            if !ok {
                return Ok(json!({"succeeded":false}));
            }
            let ops = body["success"].as_array().unwrap();
            if ops.iter().any(|o| o.get("requestPut").is_some()) {
                s.rev += 1;
            }
            let rev = s.rev;
            let responses:Vec<_>=ops.iter().map(|op|{
                if let Some(r)=op.get("requestRange"){
                    assert_eq!(r["serializable"],false);
                    let key=r["key"].as_str().unwrap();
                    match s.rows.get(key){
                        Some((r,l,v))=>json!({"response_range":{"count":"1","kvs":[{"key":key,"mod_revision":r.to_string(),"lease":l.to_string(),"value":v}]}}),
                        None=>json!({"response_range":{}})
                    }
                } else {
                    let p=&op["requestPut"];
                    let key=p["key"].as_str().unwrap().to_owned();
                    let lease=p.get("lease").map(signed).transpose().unwrap().unwrap_or(0);
                    let value=p["value"].as_str().unwrap().to_owned();
                    s.rows.insert(key,(rev,lease,value));
                    json!({"response_put":{}})
                }
            }).collect();
            if !compares.is_empty() && s.lose_after_cas {
                s.lose_after_cas = false;
                return Err(FenceError::Unavailable);
            }
            Ok(json!({"succeeded":true,"responses":responses}))
        }
    }
    fn request(gateway: Id, version: SnapshotVersion) -> LeaseRequest {
        LeaseRequest {
            network: 1,
            gateway,
            local_version: version,
        }
    }
    #[test]
    fn active_exclusivity_and_restart_incarnation() {
        let f = Fake::default();
        let admin = SnapshotAdmin::new(f.clone(), 1).unwrap();
        let v = admin.initialize(b"canonical policy 1").unwrap();
        let a = EtcdAuthority::with_incarnation(f.clone(), 1, 2, 10, 20).unwrap();
        let b = EtcdAuthority::with_incarnation(f.clone(), 1, 3, 20, 20).unwrap();
        let duplicate = EtcdAuthority::with_incarnation(f.clone(), 1, 2, 30, 20).unwrap();
        let first = a.renew(request(2, v)).unwrap();
        assert_eq!(first.epoch, 1);
        assert_eq!(first.valid_for, Duration::from_secs(10));
        assert_eq!(b.renew(request(3, v)), Err(FenceError::WrongGateway));
        assert_eq!(
            duplicate.renew(request(2, v)),
            Err(FenceError::WrongGateway)
        );
        assert_eq!(a.renew(request(2, v)).unwrap().epoch, 1);
        f.expire();
        assert_eq!(b.renew(request(3, v)).unwrap().epoch, 2);
        assert_eq!(a.renew(request(2, v)), Err(FenceError::WrongGateway));
    }
    #[test]
    fn concurrent_contenders_from_same_snapshot_only_one_commit() {
        use std::sync::Barrier;
        #[derive(Clone)]
        struct Race(Fake, Arc<Barrier>);
        impl EtcdTransport for Race {
            fn post(&self, path: &str, body: Value) -> Result<Value, FenceError> {
                let read = path == TXN && body["compare"].as_array().is_some_and(|v| v.is_empty());
                let output = self.0.post(path, body);
                if read {
                    self.1.wait();
                }
                output
            }
        }
        let f = Fake::default();
        let v = SnapshotAdmin::new(f.clone(), 1)
            .unwrap()
            .initialize(b"policy")
            .unwrap();
        let race = Race(f.clone(), Arc::new(Barrier::new(2)));
        let a = EtcdAuthority::new(race.clone(), 1, 2, 20).unwrap();
        let b = EtcdAuthority::new(race, 1, 3, 20).unwrap();
        let results = std::thread::scope(|scope| {
            let left = scope.spawn(|| a.renew(request(2, v)));
            let right = scope.spawn(|| b.renew(request(3, v)));
            [left.join().unwrap(), right.join().unwrap()]
        });
        assert_eq!(results.iter().filter(|v| v.is_ok()).count(), 1);
        assert_eq!(
            results
                .iter()
                .filter(|v| **v == Err(FenceError::Unavailable))
                .count(),
            1
        );
        let winner = results.into_iter().find_map(Result::ok).unwrap();
        assert_eq!(winner.epoch, 1);
    }

    #[test]
    fn adapter_and_fence_revoke_after_drain_without_stale_delivery() {
        use super::super::authority::{
            Device, DeviceIdentity, GatewayFence, MonotonicClock, NetworkMetadata, Snapshot,
        };
        use std::net::Ipv4Addr;
        let f = Fake::default();
        let admin = SnapshotAdmin::new(f.clone(), 1).unwrap();
        let v = admin.initialize(b"policy").unwrap();
        let a = EtcdAuthority::new(f.clone(), 1, 2, 20).unwrap();
        let net = NetworkMetadata::new(1, Ipv4Addr::new(10, 77, 0, 0), 24).unwrap();
        let src = DeviceIdentity {
            id: 10,
            address: Ipv4Addr::new(10, 77, 0, 2),
            credential_generation: 1,
        };
        let dst = DeviceIdentity {
            id: 11,
            address: Ipv4Addr::new(10, 77, 0, 3),
            credential_generation: 1,
        };
        let devices = |enabled| {
            vec![
                Device {
                    id: src.id,
                    address: src.address,
                    credential_generation: 1,
                    enabled: true,
                },
                Device {
                    id: dst.id,
                    address: dst.address,
                    credential_generation: 1,
                    enabled,
                },
            ]
        };
        let fence =
            GatewayFence::new(net, 2, Duration::from_secs(10), MonotonicClock::default()).unwrap();
        fence
            .install(Snapshot::new(net, v, devices(true)).unwrap())
            .unwrap();
        fence.refresh(&a).unwrap();
        let stamp = fence.stamp(src, dst).unwrap();
        admin.drain(v).unwrap();
        assert_eq!(fence.refresh(&a), Err(FenceError::StaleSnapshot));
        assert!(!fence.still_allowed(&stamp));
        f.expire();
        let v2 = admin.publish(v, b"revoked policy").unwrap();
        fence
            .install(Snapshot::new(net, v2, devices(false)).unwrap())
            .unwrap();
        fence.refresh(&a).unwrap();
        assert!(fence.stamp(src, dst).is_none());
        assert!(!fence.still_allowed(&stamp));
    }

    #[test]
    fn tls_transport_rejects_cleartext_and_non_origin_urls() {
        use rustls::pki_types::PrivatePkcs8KeyDer;
        for origin in [
            "http://127.0.0.1:2379",
            "https://user:password@localhost:2379",
            "https://localhost:2379/path",
            "https://localhost:2379/?query=bad",
        ] {
            assert!(matches!(
                TlsEtcdTransport::new(
                    origin,
                    vec![],
                    vec![],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(vec![0])),
                    "token".into(),
                    1,
                    Duration::from_secs(1)
                ),
                Err(FenceError::InvalidMetadata)
            ));
        }
    }

    #[test]
    fn drain_then_publish_waits_for_active_lease_and_pins_revision() {
        let f = Fake::default();
        let admin = SnapshotAdmin::new(f.clone(), 1).unwrap();
        let v = admin.initialize(b"canonical policy 1").unwrap();
        let a = EtcdAuthority::with_incarnation(f.clone(), 1, 2, 10, 20).unwrap();
        a.renew(request(2, v)).unwrap();
        admin.drain(v).unwrap();
        assert_eq!(a.renew(request(2, v)), Err(FenceError::StaleSnapshot));
        assert_eq!(
            admin.publish(v, b"revoked policy"),
            Err(FenceError::StaleSnapshot)
        );
        f.expire();
        let v2 = admin.publish(v, b"revoked policy").unwrap();
        assert_eq!(v2.revision, 2);
        assert_ne!(v2.fingerprint, v.fingerprint);
        assert_eq!(
            admin.read().unwrap(),
            (v2, b"revoked policy".to_vec(), false)
        );
        assert_eq!(a.renew(request(2, v)), Err(FenceError::StaleSnapshot));
        assert_eq!(a.renew(request(2, v2)).unwrap().epoch, 2);
    }
    #[test]
    fn compare_conflict_and_ambiguous_result_do_not_release_or_retry() {
        let f = Fake::default();
        let v = SnapshotAdmin::new(f.clone(), 1)
            .unwrap()
            .initialize(b"policy")
            .unwrap();
        let a = EtcdAuthority::with_incarnation(f.clone(), 1, 2, 10, 20).unwrap();
        let b = EtcdAuthority::with_incarnation(f.clone(), 1, 3, 20, 20).unwrap();
        f.0.lock().unwrap().fail_next_cas = true;
        assert_eq!(a.renew(request(2, v)), Err(FenceError::Unavailable));
        f.0.lock().unwrap().lose_after_cas = true;
        assert_eq!(a.renew(request(2, v)), Err(FenceError::Unavailable));
        assert_eq!(b.renew(request(3, v)), Err(FenceError::WrongGateway));
        f.expire();
        assert_eq!(b.renew(request(3, v)).unwrap().epoch, 2);
    }
    #[test]
    #[ignore = "requires isolated loopback etcd binary and generated mTLS/auth fixture"]
    fn real_etcd_loopback_acquire_drain_failover() {
        use rustls::pki_types::pem::PemObject;
        let endpoint = std::env::var("BIFROST_HA_TEST_URL").unwrap();
        let parsed = Url::parse(&endpoint).unwrap();
        assert_eq!(
            parsed.host_str(),
            Some("127.0.0.1"),
            "fixture must be loopback"
        );
        let fixture_transport = || {
            let ca = CertificateDer::from_pem_file(std::env::var("BIFROST_HA_TEST_CA").unwrap())
                .unwrap();
            let cert =
                CertificateDer::from_pem_file(std::env::var("BIFROST_HA_TEST_CERT").unwrap())
                    .unwrap();
            let key = PrivateKeyDer::from_pem_file(std::env::var("BIFROST_HA_TEST_KEY").unwrap())
                .unwrap();
            let token = std::env::var("BIFROST_HA_TEST_TOKEN").unwrap();
            TlsEtcdTransport::new(
                &endpoint,
                vec![ca],
                vec![cert],
                key,
                token,
                std::env::var("BIFROST_HA_TEST_CLUSTER_ID")
                    .unwrap()
                    .parse::<u64>()
                    .unwrap(),
                Duration::from_secs(2),
            )
            .unwrap()
        };
        let network = uuid::Uuid::new_v4().as_u128();
        let admin = SnapshotAdmin::new(fixture_transport(), network).unwrap();
        let v = admin.initialize(b"real fixture canonical policy").unwrap();
        let a = EtcdAuthority::new(fixture_transport(), network, 2, 6).unwrap();
        let b = EtcdAuthority::new(fixture_transport(), network, 3, 6).unwrap();
        let req = |gateway, version| LeaseRequest {
            network,
            gateway,
            local_version: version,
        };
        let first = a.renew(req(2, v)).unwrap();
        assert_eq!(first.epoch, 1);
        assert_eq!(b.renew(req(3, v)), Err(FenceError::WrongGateway));
        admin.drain(v).unwrap();
        assert_eq!(a.renew(req(2, v)), Err(FenceError::StaleSnapshot));
        assert_eq!(
            admin.publish(v, b"revocation"),
            Err(FenceError::StaleSnapshot)
        );
        // Wait for actual etcd lease expiration. Never revoke/delete to
        // accelerate it: the old owner may still be active.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let v2 = loop {
            match admin.publish(v, b"revocation") {
                Ok(v) => break v,
                Err(FenceError::StaleSnapshot) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(200))
                }
                other => panic!("publish after lease expiry failed: {other:?}"),
            }
        };
        assert_eq!(v2.revision, 2);
        assert_eq!(b.renew(req(3, v)).unwrap_err(), FenceError::StaleSnapshot);
        assert_eq!(b.renew(req(3, v2)).unwrap().epoch, 2);
        assert_eq!(a.renew(req(2, v2)), Err(FenceError::WrongGateway));
    }
    #[cfg(target_os = "linux")]
    #[test]
    fn boot_clock_is_available_and_monotonic() {
        use super::super::authority::Clock;
        let a = LinuxBootClock.now();
        assert_ne!(a, Duration::MAX);
        assert!(LinuxBootClock.now() >= a);
    }

    #[test]
    fn corrupt_epoch_and_metadata_do_not_reinitialize() {
        let f = Fake::default();
        let admin = SnapshotAdmin::new(f.clone(), 1).unwrap();
        let v = admin.initialize(b"policy").unwrap();
        let a = EtcdAuthority::with_incarnation(f.clone(), 1, 2, 10, 20).unwrap();
        f.0.lock().unwrap().rows.remove(&Keys::new(1).epoch);
        assert_eq!(a.renew(request(2, v)), Err(FenceError::InvalidMetadata));
        assert_eq!(
            admin.initialize(b"policy"),
            Err(FenceError::InvalidMetadata)
        );
        f.0.lock()
            .unwrap()
            .rows
            .get_mut(&Keys::new(1).meta)
            .unwrap()
            .2 = STANDARD.encode(b"corrupted JSON");
        assert!(admin.read().is_err());
    }

    #[test]
    fn tls_transport_uses_dynamic_token_provider_and_rejects_unknown_paths() {
        use rustls::pki_types::PrivatePkcs8KeyDer;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let generated = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let ca = CertificateDer::from(generated.cert.der().to_vec());
        let cert = CertificateDer::from(generated.cert.der().to_vec());
        let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
            generated.signing_key.serialize_der(),
        ));
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let transport = TlsEtcdTransport::new(
            "https://127.0.0.1:2379",
            vec![ca],
            vec![cert],
            key,
            "static-token".into(),
            1,
            Duration::from_secs(1),
        )
        .unwrap()
        .with_token_provider(move || {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            Err(FenceError::Unavailable)
        });
        assert_eq!(
            transport.post("/v3/unexpected", json!({})),
            Err(FenceError::InvalidMetadata)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(transport.post(TXN, json!({})), Err(FenceError::Unavailable));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
