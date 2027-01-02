//! Local WG admission and immutable private-network ownership. All authority
//! requests run on a supervised blocking thread, never under packet locks.
use super::{
    authority::{
        Device, DeviceIdentity, FenceError, FenceStamp, GatewayFence, MemberStamp, NetworkMetadata,
        Snapshot,
    },
    etcd::{EtcdAuthority, LinuxBootClock, SnapshotAdmin, TlsEtcdTransport},
    ha_config::{id, Config},
    Rule,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use bifrost_policy::policy::{devices::PrivateHaGuard, Center};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    io::{self, Write},
    net::{IpAddr, Ipv4Addr},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
};

struct Installed {
    policy: u64,
    device: PrivateHaGuard,
    revision: u64,
}
type Authority = EtcdAuthority<Arc<TlsEtcdTransport>>;
type Reader = SnapshotAdmin<Arc<TlsEtcdTransport>>;
struct Runtime {
    center: Arc<Center>,
    rules: Vec<Rule>,
    network: NetworkMetadata,
    network_id: u128,
    key: [u8; 32],
    fence: GatewayFence<LinuxBootClock>,
    authority: Authority,
    reader: Reader,
    state: Mutex<Option<Installed>>,
    stop: AtomicBool,
}
pub(super) struct HaNetwork {
    config: Config,
    transport: Arc<TlsEtcdTransport>,
    key: [u8; 32],
    runtime: OnceLock<Arc<Runtime>>,
}
pub(in super::super) struct Supervisor {
    runtime: Arc<Runtime>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Drop for Supervisor {
    fn drop(&mut self) {
        self.runtime.stop.store(true, Ordering::Release);
        self.runtime.invalidate();
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark(); /* Don't block async shutdown; stop and fence prevents late authority response. */
        }
    }
}
fn err(e: FenceError) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("Private HA configuration or authority: {e:?}"),
    )
}
#[derive(Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct CanonicalRule {
    from: String,
    to: String,
    tcp: Vec<u16>,
    udp: Vec<u16>,
}
fn canonical_rules(rules: &[Rule]) -> Vec<CanonicalRule> {
    let mut rules: Vec<_> = rules
        .iter()
        .map(|r| {
            let mut tcp = r.tcp.clone();
            let mut udp = r.udp.clone();
            tcp.sort_unstable();
            tcp.dedup();
            udp.sort_unstable();
            udp.dedup();
            CanonicalRule {
                from: r.from.clone(),
                to: r.to.clone(),
                tcp,
                udp,
            }
        })
        .collect();
    rules.sort();
    rules.dedup();
    rules
}
impl Runtime {
    fn capture(&self) -> Result<(Vec<u8>, Vec<Device>, Installed), FenceError> {
        let (policy, mut p) = self
            .center
            .private_ha_projection(self.network_id, &self.key)
            .ok_or(FenceError::StaleSnapshot)?;
        let service = STANDARD
            .decode(&p.gateway_public_key)
            .map_err(|_| FenceError::InvalidSnapshot)?;
        if service.len() != 32
            || service == [0; 32]
            || STANDARD.encode(service) != p.gateway_public_key
            || p.rows.len() > 4096
            || p.bindings.len() > 4096
        {
            return Err(FenceError::InvalidSnapshot);
        }
        p.reserved.sort();
        p.reserved.dedup();
        p.rows.sort_by(|a, b| a.id.cmp(&b.id));
        let mut members = Vec::new();
        let mut ids = std::collections::BTreeMap::new();
        let mut addresses = std::collections::BTreeSet::new();
        for row in &p.rows {
            let uid = id(&row.id).ok_or(FenceError::InvalidSnapshot)?;
            if ids.insert(row.id.clone(), row.protocol.clone()).is_some()
                || row.name.len() > 256
                || row.target.is_empty()
                || row.target.len() > 128
            {
                return Err(FenceError::InvalidSnapshot);
            }
            if row.protocol == "wireguard" {
                let Some(IpAddr::V4(address)) = row.address else {
                    return Err(FenceError::InvalidSnapshot);
                };
                if address.octets()[..3] != [10, 77, 0]
                    || !(2..=254).contains(&address.octets()[3])
                    || p.reserved.contains(&address.into())
                    || !addresses.insert(address)
                {
                    return Err(FenceError::InvalidSnapshot);
                }
                members.push(Device {
                    id: uid,
                    address,
                    credential_generation: p.revision,
                    enabled: row.enabled && row.target != "deny",
                });
            } else if row.address.is_some() {
                return Err(FenceError::InvalidSnapshot);
            }
        }
        for (source, dest) in &p.bindings {
            if !ids
                .get(source)
                .is_some_and(|x| matches!(x.as_str(), "hysteria2" | "tuic" | "ss" | "trojan"))
                || ids.get(dest).map(String::as_str) != Some("wireguard")
            {
                return Err(FenceError::InvalidSnapshot);
            }
        }
        for r in &self.rules {
            if ids.get(&r.from).map(String::as_str) != Some("wireguard")
                || ids.get(&r.to).map(String::as_str) != Some("wireguard")
            {
                return Err(FenceError::InvalidSnapshot);
            }
        }
        let bytes=serde_json::to_vec(&serde_json::json!({"schema":2,"network_id":uuid::Uuid::from_u128(self.network_id).to_string(),"address_pool":"10.77.0.0/24","default_access":"deny","private_dns_suffix":"bifrost.internal","device_revision":p.revision,"policy_revision":policy,"credential_commitment":STANDARD.encode(p.credential_commitment),"gateway_public_key":p.gateway_public_key,"reserved":p.reserved,"rows":p.rows,"bindings":p.bindings,"acl":canonical_rules(&self.rules)})).map_err(|_|FenceError::InvalidSnapshot)?;
        if bytes.len() > 512 * 1024 {
            return Err(FenceError::InvalidSnapshot);
        }
        Ok((
            bytes,
            members,
            Installed {
                policy,
                device: p.guard,
                revision: p.revision,
            },
        ))
    }
    fn invalidate(&self) {
        if let Ok(mut s) = self.state.lock() {
            *s = None;
            self.fence.invalidate();
        } else {
            self.fence.invalidate();
        }
    }
    fn refresh(&self) -> Result<(), FenceError> {
        let (bytes, members, local) = self.capture()?;
        let (version, remote, draining) = self.reader.read()?;
        if draining
            || bytes != remote
            || version.fingerprint != <[u8; 32]>::from(Sha256::digest(&bytes))
        {
            return Err(FenceError::StaleSnapshot);
        }
        let snapshot = Snapshot::new(self.network, version, members)?;
        {
            let mut s = self.state.lock().map_err(|_| FenceError::Unhealthy)?;
            if self.stop.load(Ordering::Acquire) {
                return Err(FenceError::Unavailable);
            }
            if s.as_ref().is_none_or(|old| {
                self.center
                    .with_private_ha_guard(old.policy, &old.device, || ())
                    .is_none()
            }) {
                self.fence.invalidate();
            }
            self.center
                .with_private_ha_guard(local.policy, &local.device, || self.fence.install(snapshot))
                .ok_or(FenceError::StaleSnapshot)??;
            *s = Some(local);
        }
        self.fence.refresh(&self.authority)?;
        if self.stop.load(Ordering::Acquire) || !self.ready() {
            return Err(FenceError::StaleSnapshot);
        }
        Ok(())
    }
    fn ready(&self) -> bool {
        if self.stop.load(Ordering::Acquire) {
            return false;
        }
        self.state
            .lock()
            .ok()
            .and_then(|s| {
                let i = s.as_ref()?;
                self.center
                    .with_private_ha_guard(i.policy, &i.device, || self.fence.ready())
            })
            .unwrap_or(false)
    }
}
impl HaNetwork {
    pub(super) fn new(json: &str) -> io::Result<Self> {
        let config = Config::parse(json).map_err(err)?;
        let transport = Arc::new(config.transport().map_err(err)?);
        let key = config.credential_key().map_err(err)?;
        Ok(Self {
            config,
            transport,
            key,
            runtime: OnceLock::new(),
        })
    }
    pub(super) fn start(
        &self,
        center: Arc<Center>,
        rules: &[Rule],
        export: Option<&Path>,
    ) -> io::Result<Supervisor> {
        let network_id = self.config.network();
        let network =
            NetworkMetadata::new(network_id, Ipv4Addr::new(10, 77, 0, 0), 24).map_err(err)?;
        let runtime = Arc::new(Runtime {
            center,
            rules: rules.to_vec(),
            network,
            network_id,
            key: self.key,
            fence: GatewayFence::new(
                network,
                self.config.gateway(),
                self.config.local_ttl(),
                LinuxBootClock,
            )
            .map_err(err)?,
            authority: EtcdAuthority::new(
                self.transport.clone(),
                network_id,
                self.config.gateway(),
                self.config.ttl(),
            )
            .map_err(err)?,
            reader: SnapshotAdmin::new(self.transport.clone(), network_id).map_err(err)?,
            state: Mutex::new(None),
            stop: AtomicBool::new(false),
        });
        if let Some(path) = export {
            let (bytes, _, _) = runtime.capture().map_err(err)?;
            write_export(path, &bytes)?;
        }
        self.runtime
            .set(runtime.clone())
            .map_err(|_| err(FenceError::Superseded))?;
        let interval = self.config.interval();
        let r = runtime.clone();
        let worker = std::thread::Builder::new()
            .name("private-ha-authority".into())
            .spawn(move || {
                while !r.stop.load(Ordering::Acquire) {
                    if r.refresh().is_err() {
                        r.invalidate();
                    }
                    std::thread::park_timeout(interval);
                }
                r.invalidate();
            })?;
        Ok(Supervisor {
            runtime,
            worker: Some(worker),
        })
    }
    pub(super) fn ready(&self) -> bool {
        self.runtime.get().is_some_and(|r| r.ready())
    }
    pub(super) fn mint(
        &self,
        source: &str,
        source_ip: Ipv4Addr,
        dest: &str,
        dest_ip: Ipv4Addr,
    ) -> Option<FenceStamp> {
        let r = self.runtime.get()?;
        if r.stop.load(Ordering::Acquire) {
            return None;
        }
        let s = r.state.lock().ok()?;
        let i = s.as_ref()?;
        r.center
            .with_private_ha_guard(i.policy, &i.device, || {
                r.fence.stamp(
                    DeviceIdentity {
                        id: id(source)?,
                        address: source_ip,
                        credential_generation: i.revision,
                    },
                    DeviceIdentity {
                        id: id(dest)?,
                        address: dest_ip,
                        credential_generation: i.revision,
                    },
                )
            })
            .flatten()
    }
    pub(super) fn with_send<R>(&self, stamp: &FenceStamp, action: impl FnOnce() -> R) -> Option<R> {
        let r = self.runtime.get()?;
        if r.stop.load(Ordering::Acquire) {
            return None;
        }
        let s = r.state.lock().ok()?;
        let i = s.as_ref()?;
        r.center
            .with_private_ha_guard(i.policy, &i.device, || r.fence.with_stamp(stamp, action))
            .flatten()
    }
    pub(super) fn member(&self, source: &str, source_ip: Ipv4Addr) -> Option<MemberStamp> {
        let r = self.runtime.get()?;
        if r.stop.load(Ordering::Acquire) {
            return None;
        }
        let s = r.state.lock().ok()?;
        let i = s.as_ref()?;
        r.center
            .with_private_ha_guard(i.policy, &i.device, || {
                r.fence.member_stamp(DeviceIdentity {
                    id: id(source)?,
                    address: source_ip,
                    credential_generation: i.revision,
                })
            })
            .flatten()
    }
    pub(super) fn with_member<R>(
        &self,
        stamp: &MemberStamp,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let r = self.runtime.get()?;
        if r.stop.load(Ordering::Acquire) {
            return None;
        }
        let s = r.state.lock().ok()?;
        let i = s.as_ref()?;
        r.center
            .with_private_ha_guard(i.policy, &i.device, || {
                r.fence.with_member_stamp(stamp, action)
            })
            .flatten()
    }
    pub(super) fn check(&self, stamp: &FenceStamp) -> bool {
        self.with_send(stamp, || ()).is_some()
    }
}
fn write_export(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if !path.is_absolute() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_policy::policy::devices::Endpoint;
    const A: &str = "00000000-0000-0000-0000-000000000001";
    const B: &str = "00000000-0000-0000-0000-000000000002";
    fn center(dir: &Path, divergent: bool) -> Arc<Center> {
        let row = |address: &str, secret: &str| serde_json::json!({"protocol":"wireguard","name":"fixture","target":"auto","enabled":true,"address":address,"secret":secret,"feed_secret":null});
        let rows = serde_json::json!({(A):row("10.77.0.3",if divergent{"other-secret"}else{"same-secret"}),(B):row("10.77.0.4","target-secret")});
        std::fs::write(
            dir.join("devices.json"),
            serde_json::to_vec(
                &serde_json::json!({"revision":1,"rows":rows,"private_namespace_reserved":true}),
            )
            .unwrap(),
        )
        .unwrap();
        let center = Arc::new(Center::open(dir));
        center.reserve_private_network_namespace().unwrap();
        center.devices.attach(
            "wireguard",
            51820,
            Endpoint::Wireguard {
                public_key: STANDARD.encode([7; 32]),
                reserved: vec![],
                private_network: true,
            },
            vec![],
        );
        center
    }
    #[test]
    #[ignore = "requires isolated loopback etcd and generated TLS/commitment-key fixture"]
    fn real_etcd_runtime_gate() {
        let endpoint = std::env::var("BIFROST_HA_TEST_URL").unwrap();
        assert_eq!(
            url::Url::parse(&endpoint).unwrap().host_str(),
            Some("127.0.0.1")
        );
        let network = uuid::Uuid::new_v4();
        let config = |gateway: uuid::Uuid| {
            serde_json::json!({
          "mode":"active_standby","network_id":network.to_string(),"gateway_id":gateway.to_string(),
          "etcd_origin":endpoint,"etcd_cluster_id":std::env::var("BIFROST_HA_TEST_CLUSTER_ID").unwrap(),
          "etcd_ca_file":std::env::var("BIFROST_HA_TEST_CA").unwrap(),
          "etcd_client_cert_file":std::env::var("BIFROST_HA_TEST_CERT").unwrap(),
          "etcd_client_key_file":std::env::var("BIFROST_HA_TEST_KEY").unwrap(),
          "etcd_auth_token_file":std::env::var("BIFROST_HA_TEST_TOKEN_FILE").unwrap(),
          "credential_commitment_key_file":std::env::var("BIFROST_HA_TEST_COMMITMENT_KEY_FILE").unwrap(),
          "lease_ttl_seconds":12,"renewal_interval_seconds":1,"request_timeout_ms":500}).to_string()
        };
        let d0 = tempfile::tempdir().unwrap();
        let d1 = tempfile::tempdir().unwrap();
        let d2 = tempfile::tempdir().unwrap();
        let acl = [Rule {
            from: A.into(),
            to: B.into(),
            tcp: vec![7455],
            udp: vec![7455],
        }];
        let p0 = d0.path().join("snapshot.json");
        let p1 = d1.path().join("snapshot.json");
        let p2 = d2.path().join("snapshot.json");
        let g0 = HaNetwork::new(&config(uuid::Uuid::new_v4())).unwrap();
        let g1 = HaNetwork::new(&config(uuid::Uuid::new_v4())).unwrap();
        let divergent = HaNetwork::new(&config(uuid::Uuid::new_v4())).unwrap();
        let s0 = g0.start(center(d0.path(), false), &acl, Some(&p0)).unwrap();
        assert!(!g0.ready());
        let snapshot = std::fs::read(&p0).unwrap();
        let admin = SnapshotAdmin::new(g0.transport.clone(), network.as_u128()).unwrap();
        let v = admin.initialize(&snapshot).unwrap();
        let wait = |f: &dyn Fn() -> bool| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(35);
            while !f() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(f());
        };
        wait(&|| g0.ready());
        let s1 = g1.start(center(d1.path(), false), &acl, Some(&p1)).unwrap();
        let s2 = divergent
            .start(center(d2.path(), true), &acl, Some(&p2))
            .unwrap();
        assert_eq!(snapshot, std::fs::read(&p1).unwrap());
        assert_ne!(snapshot, std::fs::read(&p2).unwrap());
        assert!(!g1.ready() && !divergent.ready());
        let a = Ipv4Addr::new(10, 77, 0, 3);
        let b = Ipv4Addr::new(10, 77, 0, 4);
        let stamp = g0.mint(A, a, B, b).unwrap();
        let member = g0.member(A, a).unwrap();
        assert_eq!(g0.with_send(&stamp, || 5), Some(5));
        drop(s0);
        assert!(g0.with_send(&stamp, || panic!("stale flow")).is_none());
        assert!(g0.with_member(&member, || panic!("stale member")).is_none());
        wait(&|| g1.ready()); // natural expiration; no forced revoke
        assert!(!g0.ready() && !divergent.ready());
        let fresh = g1.mint(A, a, B, b).unwrap();
        assert!(!g1.check(&stamp));
        assert!(g1.check(&fresh));
        admin.drain(v).unwrap();
        wait(&|| !g1.ready());
        assert!(!g1.check(&fresh));
        drop(s1);
        drop(s2);
    }
}
