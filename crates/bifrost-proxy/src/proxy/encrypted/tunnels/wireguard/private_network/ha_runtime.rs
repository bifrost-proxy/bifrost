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
use bifrost_admin::policy::{devices::PrivateHaGuard, Center};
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
    time::Duration,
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
