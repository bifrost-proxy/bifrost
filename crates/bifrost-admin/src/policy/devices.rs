//! Private, non-versioned device credentials. Never embed these in a policy snapshot.
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};
use tokio::sync::watch;
mod export;
mod managed;
mod private_ha;
mod private_identity;
mod private_policy;
mod private_services;
mod sync;
pub use private_ha::{PrivateHaGuard, PrivateHaProjection, PrivateHaRow};
pub use private_identity::PrivateIdentity;
pub(crate) use private_policy::handle_private_network_policy;
pub use private_policy::{
    PrivateGroup, PrivateNetworkPolicy, PrivateNetworkPolicySpec, PrivateRule,
};
pub(crate) use private_services::handle_private_services;
pub use private_services::{PrivateServiceRecord, PrivateServiceTransport};

/// Per-account forwarding diagnostics. Counters share the traffic lifetime,
/// including across reconnects, but are never saved with credentials.
#[derive(Debug, Default, Serialize)]
pub struct WireguardPlane {
    pub ingress_full: AtomicU64,
    pub peer_limit: AtomicU64,
    pub queue_full: AtomicU64,
    pub sources_peak: AtomicU64,
    pub delayed_packets: AtomicU64,
    pub queue_peak: AtomicU64,
    pub bytes_peak: AtomicU64,
    pub max_delay_us: AtomicU64,
    pub delay_drops: AtomicU64,
    pub syn_backpressure: AtomicU64,
    pub socket_errors: AtomicU64,
}

#[derive(Default)]
struct Traffic {
    plane: Arc<WireguardPlane>,
    up: AtomicU64,
    down: AtomicU64,
    active: AtomicU64,
    last: Mutex<Option<(IpAddr, u64)>>,
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

// The exported profile sends a persistent keepalive every 25 seconds.
// A 90-second window tolerates several missed keepalives. Use monotonic
// time for freshness; wall time is used only for display.
const WIREGUARD_FRESHNESS: Duration = Duration::from_secs(90);

#[derive(Default)]
struct WireguardStatus {
    generation: u64,
    active: bool,
    last: Option<(SocketAddr, u64, Instant)>,
    last_handshake: Option<u64>,
    rtt: Option<(u32, Instant)>,
    reconnects: u64,
    endpoint_changes: u64,
}

#[derive(Debug, Serialize)]
pub struct WireguardStatusView {
    pub data_plane: serde_json::Value,
    pub online: bool,
    pub last: Option<u64>,
    pub ip: Option<IpAddr>,
    pub last_handshake: Option<u64>,
    pub handshake_rtt_ms: Option<u32>,
    pub reconnects: u64,
    pub endpoint_changes: u64,
}

/// A generation-fenced observation handle owned by one WireGuard worker.
/// Rule downloads and transmitted bytes do not prove peer liveness.
pub struct WireguardPresence {
    status: Arc<Mutex<WireguardStatus>>,
    generation: u64,
}
impl WireguardPresence {
    pub fn handshake(&self, rtt_ms: Option<u32>) {
        let mut status = self.status.lock();
        if status.generation == self.generation {
            status.last_handshake = Some(now());
            status.rtt = rtt_ms.map(|rtt| (rtt, Instant::now()));
        }
    }
    pub fn authenticated(&self, peer: SocketAddr) {
        let mut status = self.status.lock();
        if status.generation != self.generation {
            return;
        }
        let observed = Instant::now();
        if let Some((old, _, last)) = status.last {
            if !status.active || observed.saturating_duration_since(last) >= WIREGUARD_FRESHNESS {
                status.reconnects = status.reconnects.saturating_add(1);
                status.rtt = None;
            }
            if old != peer {
                status.endpoint_changes = status.endpoint_changes.saturating_add(1);
            }
        }
        status.active = true;
        status.last = Some((peer, now(), observed));
    }
    pub fn disconnected(&self) {
        let mut status = self.status.lock();
        if status.generation == self.generation {
            status.active = false;
            status.rtt = None;
        }
    }
}
impl Drop for WireguardPresence {
    fn drop(&mut self) {
        self.disconnected();
    }
}

#[derive(Clone)]
pub struct Account {
    pub id: String,
    pub secret: String,
    pub address: Option<IpAddr>,
    pub rules_only: bool,
    private_only: bool,
    revoked: watch::Sender<bool>,
    traffic: Arc<Traffic>,
    wireguard: Arc<Mutex<WireguardStatus>>,
}
impl Account {
    fn new(id: String, secret: String, address: Option<IpAddr>) -> Self {
        Self {
            id,
            secret,
            address,
            rules_only: false,
            private_only: false,
            revoked: watch::channel(false).0,
            traffic: Default::default(),
            wireguard: Default::default(),
        }
    }
    fn from_record(id: String, row: &Record) -> Option<Self> {
        let key = if row.private_only {
            row.private_only_key()?.to_owned()
        } else {
            if row.secret.starts_with(PRIVATE_ONLY_KEY_PREFIX) {
                return None;
            }
            row.secret.clone()
        };
        let mut account = Self::new(id, key, row.address);
        account.private_only = row.private_only;
        Some(account)
    }
    pub fn private_only(&self) -> bool {
        self.private_only
    }
    pub fn connect(&self, peer: SocketAddr) -> Connection {
        *self.traffic.last.lock() = Some((peer.ip(), now()));
        self.traffic.active.fetch_add(1, Relaxed);
        Connection(self.traffic.clone())
    }
    pub fn wireguard_plane(&self) -> &Arc<WireguardPlane> {
        &self.traffic.plane
    }
    pub fn wireguard_session(&self) -> WireguardPresence {
        let mut status = self.wireguard.lock();
        status.generation = status.generation.wrapping_add(1);
        status.active = false;
        status.rtt = None;
        WireguardPresence {
            status: self.wireguard.clone(),
            generation: status.generation,
        }
    }
    pub fn wireguard_status(&self) -> WireguardStatusView {
        let status = self.wireguard.lock();
        let online = !self.is_revoked()
            && status.active
            && status
                .last
                .is_some_and(|(_, _, at)| at.elapsed() < WIREGUARD_FRESHNESS);
        WireguardStatusView {
            data_plane: json!(&**self.wireguard_plane()),
            online,
            last: status.last.map(|(_, at, _)| at),
            ip: status.last.map(|(peer, _, _)| peer.ip()),
            last_handshake: status.last_handshake,
            handshake_rtt_ms: status
                .rtt
                .filter(|(_, at)| online && at.elapsed() < WIREGUARD_FRESHNESS)
                .map(|(rtt, _)| rtt),
            reconnects: status.reconnects,
            endpoint_changes: status.endpoint_changes,
        }
    }
    pub fn is_revoked(&self) -> bool {
        *self.revoked.borrow()
    }
    pub async fn revoked(&self) {
        let _ = self.revoked.subscribe().wait_for(|b| *b).await;
    }
}
pub struct Connection(Arc<Traffic>);
impl Connection {
    pub fn record(&self, up: u64, down: u64) {
        self.0.up.fetch_add(up, Relaxed);
        self.0.down.fetch_add(down, Relaxed);
        if let Some((_, time)) = self.0.last.lock().as_mut() {
            *time = now();
        }
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Relaxed);
    }
}

pub enum Endpoint {
    Tls {
        name: String,
        ca: String,
    },
    Shadowsocks {
        method: String,
        identity: String,
    },
    Wireguard {
        public_key: String,
        reserved: Vec<IpAddr>,
        private_network: bool,
    },
    ReadOnly,
}
struct Listener {
    epoch: watch::Sender<bool>,
    port: u16,
    endpoint: Endpoint,
    bootstrap: Vec<Account>,
}

fn is_preferred_default_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.is_empty() || export::is_unresolvable_sing_box_host(trimmed) {
        return false;
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast();
    }
    host_valid(trimmed)
}

impl Listener {
    fn default_host<'a>(&'a self, local_ips: &'a [String]) -> &'a str {
        if let Endpoint::Tls { name, .. } = &self.endpoint {
            let trimmed = name.trim();
            if is_preferred_default_host(trimmed) {
                return trimmed;
            }
            if let Some(local_ip) = local_ips.first() {
                return local_ip.as_str();
            }
            if trimmed.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()) {
                return trimmed;
            }
            return "";
        }
        local_ips.first().map(String::as_str).unwrap_or("")
    }
    fn has_startup(&self, id: &str) -> bool {
        self.bootstrap.iter().any(|a| a.id == id)
    }
    fn supported(&self) -> bool {
        !matches!(self.endpoint, Endpoint::ReadOnly)
    }
    fn generate(&self) -> String {
        let bytes = rand::random::<[u8; 32]>();
        if matches!(&self.endpoint,Endpoint::Shadowsocks{method,..} if method.contains("128")) {
            STANDARD.encode(&bytes[..16])
        } else {
            STANDARD.encode(bytes)
        }
    }
    fn accepts(&self, row: &Record) -> bool {
        match &self.endpoint {
            Endpoint::ReadOnly => false,
            Endpoint::Shadowsocks { method, .. } => {
                row.secret.len() == if method.contains("128") { 24 } else { 44 }
            }
            Endpoint::Wireguard { reserved, .. } => {
                row.address.is_some_and(|a| !reserved.contains(&a))
            }
            Endpoint::Tls { .. } => true,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
struct Record {
    protocol: String,
    name: String,
    target: String,
    enabled: bool,
    secret: String,
    feed_secret: Option<String>,
    address: Option<IpAddr>,
    #[serde(default, skip_serializing_if = "is_false")]
    private_only: bool,
}
fn is_false(value: &bool) -> bool {
    !*value
}
const PRIVATE_ONLY_KEY_PREFIX: &str = "private-only:";
impl Record {
    fn private_only_key(&self) -> Option<&str> {
        if !self.private_only || self.protocol != "wireguard" || self.feed_secret.is_some() {
            return None;
        }
        let key = self.secret.strip_prefix(PRIVATE_ONLY_KEY_PREFIX)?;
        let bytes = STANDARD.decode(key).ok()?;
        (bytes.len() == 32 && bytes != [0; 32] && STANDARD.encode(bytes) == key).then_some(key)
    }
    fn wireguard_public_identity(&self) -> Option<[u8; 32]> {
        if self.protocol != "wireguard" {
            return None;
        }
        let key = if self.private_only {
            self.private_only_key()?
        } else {
            &self.secret
        };
        let bytes: [u8; 32] = STANDARD.decode(key).ok()?.try_into().ok()?;
        Some(x25519_dalek::x25519(
            bytes,
            x25519_dalek::X25519_BASEPOINT_BYTES,
        ))
    }
}
#[derive(Clone, Default, Deserialize, Serialize)]
struct Store {
    revision: u64,
    rows: BTreeMap<String, Record>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pairs: BTreeMap<String, managed::Pair>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    auto_services: BTreeMap<String, Vec<private_services::Advertisement>>,
    // Explicit administrator-owned credential UUID -> canonical WireGuard
    // device UUID. An existing device database has no cross-protocol grants.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    private_bindings: BTreeMap<String, String>,
    // Old exported proxy-only profiles must never dial the host LAN after
    // an identity is unbound or the listener is disabled and restarted.
    #[serde(default)]
    private_namespace_reserved: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    private_network_policy: Option<PrivateNetworkPolicy>,
}
impl Store {
    fn valid_private_only(&self) -> bool {
        self.rows.iter().all(|(id, row)| {
            if !row.private_only {
                return !row.secret.starts_with(PRIVATE_ONLY_KEY_PREFIX);
            }
            let Some(IpAddr::V4(ip)) = row.address else {
                return false;
            };
            self.private_namespace_reserved
                && row.target == "auto"
                && uuid::Uuid::parse_str(id).is_ok_and(|u| !u.is_nil() && u.to_string() == *id)
                && ip.octets()[..3] == [10, 77, 0]
                && (2..=254).contains(&ip.octets()[3])
                && row.wireguard_public_identity().is_some_and(|key| {
                    self.rows
                        .values()
                        .filter(|r| r.wireguard_public_identity() == Some(key))
                        .count()
                        == 1
                })
                && self
                    .rows
                    .values()
                    .filter(|r| r.address == row.address)
                    .count()
                    == 1
                && !self.private_bindings.contains_key(id)
                && !self.private_bindings.values().any(|x| x == id)
        })
    }
}
#[derive(Default)]
struct State {
    store: Store,
    broken: bool,
    listeners: BTreeMap<String, Listener>,
    accounts: BTreeMap<String, Account>,
    private_policy_snapshot: Arc<PrivateNetworkPolicy>,
    private_services: BTreeMap<private_services::ServiceKey, private_services::ServiceLease>,
}
#[derive(Default)]
pub struct Devices {
    state: RwLock<State>,
    changes: watch::Sender<u64>,
    // Latch the reserved private namespace until process restart. Losing
    // the WireGuard listener must not cause ordinary proxy fallback.
    private_network_reserved: AtomicBool,
    private_ha_mode: AtomicBool,
    private_policy_runtime: AtomicBool,
    private_policy_changes: watch::Sender<u64>,
}
impl Devices {
    pub(super) fn open(dir: &Path) -> Self {
        let devices = Self::default();
        let mut state = devices.state.write();
        match std::fs::read(dir.join("devices.json")) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            bytes => match bytes
                .ok()
                .and_then(|b| serde_json::from_slice::<Store>(&b).ok())
            {
                Some(store)
                    if store.valid_pairs()
                        && store.valid_advertisements()
                        && store.valid_private_only()
                        && store
                            .private_network_policy
                            .as_ref()
                            .is_none_or(|p| p.valid_persisted()) =>
                {
                    if store.private_namespace_reserved
                        || !store.pairs.is_empty()
                        || !store.private_bindings.is_empty()
                        || store
                            .private_network_policy
                            .as_ref()
                            .is_some_and(|p| p.enabled)
                    {
                        devices.reserve_private_network();
                    }
                    if let Some(policy) = &store.private_network_policy {
                        state.private_policy_snapshot = Arc::new(policy.clone());
                        devices.private_policy_changes.send_replace(policy.revision);
                    }
                    for (id, r) in &store.rows {
                        if let Some(account) = Account::from_record(id.clone(), r) {
                            state.accounts.insert(id.clone(), account);
                        } else {
                            state.broken = true;
                            devices.reserve_private_network();
                            break;
                        }
                    }
                    state.store = store;
                }
                _ => {
                    // Corrupted private policy/account storage must never
                    // reopen a previously reserved namespace as host-LAN.
                    devices.reserve_private_network();
                    state.broken = true;
                }
            },
        }
        drop(state);
        devices
    }
    pub fn attach(
        &self,
        protocol: &str,
        port: u16,
        endpoint: Endpoint,
        users: Vec<(String, String)>,
    ) {
        let private_capable = matches!(
            &endpoint,
            Endpoint::Wireguard {
                private_network: true,
                ..
            }
        );
        let bootstrap = users
            .into_iter()
            .map(|(id, s)| Account::new(id, s, None))
            .collect();
        let mut state = self.state.write();
        // A dynamic WG listener is mesh-capable even while disabled. Merely
        // starting a never-enabled listener must not alter ordinary routing.
        // Legacy static callers retain their original reservation semantics.
        if private_capable
            && (!self.private_policy_runtime()
                || state.store.private_namespace_reserved
                || state.private_policy_snapshot.enabled
                || !state.store.pairs.is_empty()
                || !state.store.private_bindings.is_empty())
        {
            self.reserve_private_network();
        }
        if let Some(old) = state.listeners.insert(
            protocol.into(),
            Listener {
                epoch: watch::channel(false).0,
                port,
                endpoint,
                bootstrap,
            },
        ) {
            old.epoch.send_replace(true);
        }
    }
    /// Reserve before encrypted listeners start accepting requests. This is
    /// intentionally one-way for the lifetime of this Devices instance.
    pub fn reserve_private_network(&self) {
        self.private_network_reserved
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn enable_private_ha_mode(&self) {
        self.private_ha_mode.store(true, Relaxed);
    }

    pub fn private_ha_mode(&self) -> bool {
        self.private_ha_mode.load(Relaxed)
    }

    pub fn private_network_reserved(&self) -> bool {
        self.private_network_reserved
            .load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn detach(&self, protocol: &str) {
        let mut state = self.state.write();
        if let Some(old) = state.listeners.remove(protocol) {
            old.epoch.send_replace(true);
            if protocol == "wireguard" {
                self.private_policy_runtime
                    .store(false, std::sync::atomic::Ordering::Release);
            }
        }
    }
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }
    pub fn private_only_wireguard_identity_exists(&self, identity: &[u8; 32]) -> bool {
        self.state
            .read()
            .store
            .rows
            .values()
            .any(|r| r.private_only && r.wireguard_public_identity().as_ref() == Some(identity))
    }
    pub fn accounts(&self, protocol: &str) -> Vec<Account> {
        let state = self.state.read();
        if state.broken {
            return vec![];
        }
        let Some(l) = state.listeners.get(protocol) else {
            return vec![];
        };
        let mut result = l.bootstrap.clone();
        for (id, row) in &state.store.rows {
            if !row.enabled || l.has_startup(id) {
                continue;
            }
            if protocol == "tuic"
                && row.protocol == "wireguard"
                && !row.private_only
                && !state.store.is_paired_peer(id)
                && state
                    .listeners
                    .get("wireguard")
                    .is_some_and(|w| w.accepts(row))
            {
                if let Some(secret) = &row.feed_secret {
                    let mut account = state.accounts[id].clone();
                    account.secret = secret.clone();
                    account.rules_only = true;
                    result.push(account);
                }
            } else if row.protocol == protocol && l.accepts(row) {
                result.push(state.accounts[id].clone());
            }
        }
        result
    }
    /// Display label for a known, authenticated account. No credential view
    /// or device-list serialization is needed on the forwarding path.
    pub fn device_name(&self, protocol: &str, user: &str) -> Option<String> {
        self.state
            .read()
            .store
            .rows
            .get(user)
            .filter(|r| r.protocol == protocol)
            .map(|r| r.name.clone())
    }

    /// Resolve one private DNS label without revealing credentials. An
    /// administrator-provided name is accepted only when unambiguous; the
    /// stable UUID label is independent of display-name changes.
    pub fn private_dns_lookup(&self, label: &str) -> Option<(String, std::net::Ipv4Addr)> {
        let state = self.state.read();
        let listener = state.listeners.get("wireguard")?;
        if state.broken
            || !matches!(
                listener.endpoint,
                Endpoint::Wireguard {
                    private_network: true,
                    ..
                }
            )
        {
            return None;
        }
        let mut matches = state.store.rows.iter().filter_map(|(id, record)| {
            if record.protocol != "wireguard"
                || !record.enabled
                || record.target == "deny"
                || !listener.accepts(record)
                || listener.has_startup(id)
            {
                return None;
            }
            let IpAddr::V4(ip) = record.address? else {
                return None;
            };
            if ip.octets()[..3] != [10, 77, 0]
                || !(2..=254).contains(&ip.octets()[3])
                || state
                    .store
                    .rows
                    .values()
                    .filter(|row| row.address == Some(ip.into()))
                    .count()
                    != 1
            {
                return None;
            }
            let stable = label
                .strip_prefix("device-")
                .is_some_and(|value| value == id);
            let by_name = !label.starts_with("device-") && record.name.eq_ignore_ascii_case(label);
            (stable || by_name).then(|| (id.clone(), ip))
        });
        let first = matches.next()?;
        matches.next().is_none().then_some(first)
    }

    pub fn target(&self, protocol: &str, user: &str) -> Option<String> {
        let state = self.state.read();
        state
            .store
            .rows
            .get(user)
            .filter(|r| r.protocol == protocol)
            .map(|r| {
                if r.enabled {
                    r.target.clone()
                } else {
                    "deny".into()
                }
            })
    }
}
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Create {
        protocol: String,
        name: String,
        target: String,
        network: Option<managed::Network>,
    },
    SetServices {
        id: String,
        services: Vec<private_services::Advertisement>,
    },
    CreatePrivateWireguard {
        name: String,
    },
    Edit {
        id: String,
        name: String,
        target: String,
        network: Option<managed::Network>,
    },
    Enable {
        id: String,
        enabled: bool,
    },
    Rotate {
        id: String,
    },
    Delete {
        id: String,
    },
    BindPrivate {
        id: String,
        private_id: String,
    },
    UnbindPrivate {
        id: String,
    },
    ExportStartup {
        protocol: String,
        id: String,
        host: String,
    },
    ExportPrivateWireguard {
        id: String,
        host: String,
    },
    Export {
        id: String,
        host: String,
    },
    /// Explicitly select the two managed credentials for a single client profile.
    ExportMixed {
        id: String,
        private_id: String,
        host: String,
    },
}
#[derive(Deserialize)]
struct Change {
    revision: u64,
    #[serde(flatten)]
    command: Command,
}

fn checked(name: String, target: String, doc: &Document) -> Result<(String, String), String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 100 || name.chars().any(char::is_control) {
        return Err("Invalid device name".into());
    }
    if !matches!(target.as_str(), "auto" | "direct") && !doc.nodes.iter().any(|n| n.id == target) {
        return Err("Unknown exit".into());
    }
    Ok((name.into(), target))
}
impl Document {
    // A startup credential alone does not grant access to policy downloads.
    pub(super) fn startup_feed(&self, protocol: &str, user: &str) -> Option<&Binding> {
        self.bindings.iter().find(|b| {
            b.protocol == protocol
                && b.user == user
                && b.target == "auto"
                && matches!(protocol, "tuic" | "trojan" | "ss" | "hysteria2")
        })
    }
}

impl State {
    fn startup_export<'a>(
        &self,
        doc: &'a Document,
        p: &str,
        l: &Listener,
        a: &Account,
    ) -> Result<&'a Binding, &'static str> {
        if !l.supported() || a.secret.is_empty() || p == "wireguard" {
            return Err("missing_credentials");
        }
        if self.store.rows.get(&a.id).is_some_and(|r| r.protocol == p) {
            return Err("conflict");
        }
        doc.startup_feed(p, &a.id).ok_or("requires_auto")
    }

    fn list(&self, doc: &Document) -> Value {
        let local_ips: Vec<String> = crate::network::get_effective_local_ips()
            .into_iter()
            .map(|info| info.ip)
            .collect();
        self.list_with_local_ips(doc, &local_ips)
    }

    fn list_with_local_ips(&self, doc: &Document, local_ips: &[String]) -> Value {
        let mut rows = vec![];
        let mut listeners = vec![];
        let mut add = |protocol: &str,
                       a: &Account,
                       name: &str,
                       target: &str,
                       enabled: bool,
                       managed: bool,
                       available: bool,
                       private_endpoint_available: bool,
                       export_blocked: Option<&str>| {
            let t = &a.traffic;
            let wg = (protocol == "wireguard").then(|| a.wireguard_status());
            let (ip, last, online) = match &wg {
                Some(status) => (status.ip, status.last, status.online && enabled),
                None => {
                    let (ip, last) = t.last.lock().unzip();
                    (ip, last, t.active.load(Relaxed) > 0)
                }
            };
            rows.push(json!({"id":a.id,"protocol":protocol,"name":name,"managed":managed,"private_only":a.private_only(),"target":target,"enabled":enabled,"available":available,"private_endpoint_available":private_endpoint_available,"export_blocked":export_blocked,"ip":ip,"last":last,"online":online,"up":t.up.load(Relaxed),"down":t.down.load(Relaxed),"private_ip":a.address,"wireguard_status":wg,"private_device_id":if managed { self.store.private_bindings.get(&a.id) } else { None }}));
        };
        for (p, l) in &self.listeners {
            listeners.push(
                json!({"protocol":p,"host":l.default_host(local_ips),"port":l.port,"supported":self.account_listener(p).is_ok(),"private_network":matches!(&l.endpoint, Endpoint::Wireguard { private_network: true, .. })}),
            );
            for a in &l.bootstrap {
                let b = doc
                    .bindings
                    .iter()
                    .find(|b| b.protocol == *p && b.user == a.id);
                let target = b.map_or("inherit", |b| &b.target);
                add(
                    p,
                    a,
                    b.map_or("", |b| &b.device),
                    target,
                    target != "deny",
                    false,
                    true,
                    false,
                    self.startup_export(doc, p, l, a).err(),
                );
            }
        }
        for (id, r) in &self.store.rows {
            let listener = self.listener(&r.protocol).ok();
            let available = !r.private_only && listener.is_some_and(|l| l.accepts(r));
            let account_listener = self.account_listener(&r.protocol).ok();
            let conflict = account_listener.is_some_and(|l| l.has_startup(id));
            let private_endpoint_available = self.private_endpoint(id, r).is_some();
            add(
                &r.protocol,
                &self.accounts[id],
                &r.name,
                &r.target,
                r.enabled,
                true,
                available,
                private_endpoint_available,
                if r.private_only {
                    Some("private_only_export")
                } else {
                    conflict.then_some("conflict")
                },
            );
        }
        self.store.present(&mut rows, &self.accounts);
        json!({"auto_services":self.store.auto_services,"private_enabled":self.private_policy_snapshot.enabled,"revision":self.store.revision,"local_ips":local_ips,"listeners":listeners,"rows":rows})
    }
    // Mixed profiles use their authenticated proxy to fetch rules; the
    // WireGuard device endpoint does not require a separate TUIC listener.
    fn private_endpoint(&self, id: &str, row: &Record) -> Option<&Listener> {
        if row.protocol != "wireguard" || !row.enabled || row.target == "deny" {
            return None;
        }
        self.listeners.get("wireguard").filter(|listener| {
            matches!(
                &listener.endpoint,
                Endpoint::Wireguard {
                    private_network: true,
                    ..
                }
            ) && !listener.has_startup(id)
                && listener.accepts(row)
        })
    }

    fn account_listener(&self, p: &str) -> Result<&Listener, String> {
        if let Some(listener) = self.listeners.get(p).filter(|listener| {
            p == "wireguard"
                && matches!(
                    &listener.endpoint,
                    Endpoint::Wireguard {
                        private_network: true,
                        ..
                    }
                )
        }) {
            return Ok(listener);
        }
        self.listener(p)
    }

    fn listener(&self, p: &str) -> Result<&Listener, String> {
        if p == "wireguard" && !self.listeners.contains_key("tuic") {
            return Err("WireGuard profiles need TUIC for rule downloads".into());
        }
        self.listeners
            .get(p)
            .filter(|l| l.supported())
            .ok_or("No compatible active listener".into())
    }
}
impl Center {
    /// Persist the one-way namespace reservation before the listener is
    /// allowed to accept private traffic. A later restart without WireGuard
    /// must not turn old exported private routes into host-LAN routes.
    pub fn reserve_private_network_namespace(&self) -> Result<(), String> {
        let _lock = self.writer.lock();
        let view = self.view();
        let mut state = self.devices.state.write();
        // The in-memory guard remains on even if persisting fails.
        self.devices.reserve_private_network();
        if state.broken || view.broken {
            return Err("Damaged account or policy storage".into());
        }
        if state.store.private_namespace_reserved {
            return Ok(());
        }
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or("Private network requires persistent account storage")?;
        let path = parent.join("devices.json");
        let mut next = state.store.clone();
        next.private_namespace_reserved = true;
        next.revision = next.revision.checked_add(1).ok_or("Revision overflow")?;
        let save = || -> std::io::Result<()> {
            let mut f = tempfile::NamedTempFile::new_in(parent)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.as_file()
                    .set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            f.write_all(&serde_json::to_vec(&next)?)?;
            f.as_file().sync_all()?;
            f.persist(&path)?;
            // The new directory entry must survive a crash as well.
            #[cfg(unix)]
            std::fs::File::open(parent)?.sync_all()?;
            Ok(())
        };
        save().map_err(|_| "Cannot persist private namespace reservation")?;
        state.store = next;
        self.devices.changes.send_replace(state.store.revision);
        Ok(())
    }

    fn devices_api(&self, request: Option<Change>) -> Result<Value, String> {
        let _lock = self.writer.lock();
        let view = self.view();
        let doc = &view.document;
        let mut state = self.devices.state.write();
        if state.broken || view.broken {
            return Err("Damaged account or policy storage".into());
        }
        let Some(change) = request else {
            let mut result = state.list(doc);
            result["private_ha_mode"] = json!(self.devices.private_ha_mode());
            return Ok(result);
        };
        if change.revision != state.store.revision {
            return Err("Revision conflict. Reload accounts.".into());
        }
        let mut next = state.store.clone();
        next.check_action(&change.command)?;
        let mut refresh = true;
        let configure = match &change.command {
            Command::Create { network, .. } | Command::Edit { network, .. } => network.clone(),
            _ => None,
        };
        let rotate = matches!(change.command, Command::Rotate { .. });
        let creating = matches!(change.command, Command::Create { .. });
        let id = match change.command {
            Command::SetServices { id, services } => {
                refresh = false;
                if !services.is_empty() && !self.private_services_available(&state) {
                    return Err("Private service directory unavailable".into());
                }
                next.set_advertisements(&state, &id, services)?;
                id
            }
            Command::Create {
                protocol,
                name,
                target,
                ..
            } => {
                let (name, target) = checked(name, target, doc)?;
                let l = state.account_listener(&protocol)?;
                let address = if let Endpoint::Wireguard { reserved, .. } = &l.endpoint {
                    Some(
                        (2..=254)
                            .map(|i| IpAddr::from([10, 77, 0, i]))
                            .find(|ip| {
                                !reserved.contains(ip)
                                    && !next.rows.values().any(|r| r.address == Some(*ip))
                            })
                            .ok_or("WireGuard address pool full")?,
                    )
                } else {
                    None
                };
                let id = uuid::Uuid::new_v4().to_string();
                next.rows.insert(
                    id.clone(),
                    Record {
                        protocol,
                        name,
                        target,
                        enabled: true,
                        secret: l.generate(),
                        feed_secret: address.map(|_| l.generate()),
                        address,
                        private_only: false,
                    },
                );
                id
            }
            Command::CreatePrivateWireguard { name } => {
                if self.devices.private_ha_mode()
                    || !self.devices.private_policy_runtime()
                    || !state.private_policy_snapshot.enabled
                    || !state.store.private_namespace_reserved
                {
                    return Err("Private network unavailable or not initialized".into());
                }
                let (name, target) = checked(name, "auto".into(), doc)?;
                let l = state.account_listener("wireguard")?;
                let Endpoint::Wireguard {
                    reserved,
                    private_network: true,
                    ..
                } = &l.endpoint
                else {
                    return Err("Private WireGuard listener unavailable".into());
                };
                let address = (2..=254)
                    .map(|i| IpAddr::from([10, 77, 0, i]))
                    .find(|ip| {
                        !reserved.contains(ip)
                            && !next.rows.values().any(|r| r.address == Some(*ip))
                    })
                    .ok_or("WireGuard address pool full")?;
                let id = uuid::Uuid::new_v4().to_string();
                next.rows.insert(
                    id.clone(),
                    Record {
                        protocol: "wireguard".into(),
                        name,
                        target,
                        enabled: true,
                        secret: format!("{PRIVATE_ONLY_KEY_PREFIX}{}", l.generate()),
                        feed_secret: None,
                        address: Some(address),
                        private_only: true,
                    },
                );
                id
            }
            Command::Edit {
                id, name, target, ..
            } => {
                let row = next.rows.get_mut(&id).ok_or("Unknown device")?;
                if row.private_only && target != "auto" {
                    return Err("Private-only scope is immutable".into());
                }
                let was_denied = row.target == "deny";
                (row.name, row.target) = checked(name, target, doc)?;
                refresh = was_denied != (row.target == "deny");
                id
            }
            Command::Enable { id, enabled } => {
                next.rows.get_mut(&id).ok_or("Unknown device")?.enabled = enabled;
                id
            }
            Command::Rotate { id } => {
                let row = next.rows.get_mut(&id).ok_or("Unknown device")?;
                let l = state.account_listener(&row.protocol)?;
                if row.private_only {
                    row.secret = format!("{PRIVATE_ONLY_KEY_PREFIX}{}", l.generate());
                    row.feed_secret = None;
                } else {
                    row.secret = l.generate();
                    row.feed_secret = row.address.map(|_| l.generate());
                }
                id
            }
            Command::Delete { id } => {
                next.rows.remove(&id).ok_or("Unknown device")?;
                next.remove_pair(&id, self.devices.private_ha_mode())?;
                next.auto_services
                    .retain(|key, _| next.rows.contains_key(key));
                // Never transfer a stale grant to a replacement at the same
                // address or with the same display name.
                next.private_bindings.remove(&id);
                next.private_bindings.retain(|_, device| device != &id);
                id
            }
            Command::BindPrivate { id, private_id } => {
                if self.devices.private_policy_runtime() && !state.store.private_namespace_reserved
                {
                    return Err("Private network startup initialization required; restart with an explicit private ACL".into());
                }
                if self.devices.private_ha_mode() {
                    return Err("Private proxy-only binding is unavailable in HA mode; export a mixed WireGuard profile".into());
                }
                if [&id, &private_id]
                    .iter()
                    .any(|id| next.rows.get(*id).is_some_and(|r| r.private_only))
                {
                    return Err("Scoped credential cannot bind to another protocol".into());
                }
                state.check_private_binding(&id, &private_id)?;
                refresh = next.private_bindings.get(&id) != Some(&private_id);
                next.private_bindings.insert(id.clone(), private_id);
                next.private_namespace_reserved = true;
                id
            }
            Command::UnbindPrivate { id } => {
                state.check_private_source(&id)?;
                // Unbinding remains possible while the listener/device is
                // unavailable. Refreshing the credential revokes old sessions.
                refresh = next.private_bindings.remove(&id).is_some();
                id
            }
            Command::ExportStartup { protocol, id, host } => {
                let l = state.listener(&protocol)?;
                let a = l
                    .bootstrap
                    .iter()
                    .find(|a| a.id == id)
                    .ok_or("Unknown startup account")?;
                let binding = state.startup_export(doc, &protocol, l, a)?;
                let record = Record {
                    name: if binding.device.is_empty() {
                        format!("Bifrost {protocol}")
                    } else {
                        binding.device.clone()
                    },
                    protocol,
                    target: binding.target.clone(),
                    enabled: true,
                    secret: a.secret.clone(),
                    address: None,
                    feed_secret: None,
                    private_only: false,
                };
                if !l.accepts(&record) {
                    return Err("Device unavailable".into());
                }
                return export::profile(&id, &record, l, &host, None);
            }
            Command::ExportMixed {
                id,
                private_id,
                host,
            } => {
                if self.devices.private_policy_runtime() && !state.private_policy_snapshot.enabled {
                    return Err("Private network policy is disabled".into());
                }
                let r = next.rows.get(&id).ok_or("Unknown proxy device")?;
                let device = next.rows.get(&private_id).ok_or("Unknown private device")?;
                if r.private_only || device.private_only {
                    return Err("Private-only credential cannot export mixed profile".into());
                }
                let l = state.listener(&r.protocol)?;
                // The private endpoint does not need a separate TUIC rules-only
                // listener: the existing authenticated proxy handles rule fetch.
                let private_listener = state
                    .private_endpoint(&private_id, device)
                    .ok_or("Private device unavailable")?;
                if !r.enabled || l.has_startup(&id) || !l.accepts(r) || r.target == "deny" {
                    return Err("Device unavailable".into());
                }
                return export::profile_with_private(
                    &id,
                    r,
                    l,
                    &host,
                    None,
                    Some((&private_id, device, private_listener, None)),
                );
            }
            Command::ExportPrivateWireguard { id, host } => {
                if self.devices.private_ha_mode()
                    || !self.devices.private_policy_runtime()
                    || !state.private_policy_snapshot.enabled
                    || !state.store.private_namespace_reserved
                {
                    return Err("Private network unavailable".into());
                }
                let r = next.rows.get(&id).ok_or("Unknown device")?;
                if r.private_only_key().is_none() || !next.valid_private_only() {
                    return Err("Private-only credential unavailable".into());
                }
                let l = state
                    .private_endpoint(&id, r)
                    .ok_or("Private device unavailable")?;
                return export::private_only_profile(r, l, &host);
            }
            Command::Export { id, host } => {
                let r = next.rows.get(&id).ok_or("Unknown device")?;
                if r.private_only {
                    return Err("Use private-only export".into());
                }
                let l = state.listener(&r.protocol)?;
                if !r.enabled || l.has_startup(&id) || !l.accepts(r) {
                    return Err("Device unavailable".into());
                }
                if let Some(pair) = next.pairs.get(&id) {
                    if !state.private_policy_snapshot.enabled
                        || !self.devices.private_policy_runtime()
                        || !state.store.private_namespace_reserved
                    {
                        return Err("Private network policy is disabled".into());
                    }
                    if r.target == "deny" {
                        return Err("Device unavailable".into());
                    }
                    let peer = &next.rows[&pair.id];
                    let wg = state
                        .private_endpoint(&pair.id, peer)
                        .ok_or("Private device unavailable")?;
                    return export::profile_with_private(
                        &id,
                        r,
                        l,
                        &host,
                        None,
                        Some((&pair.id, peer, wg, Some(&pair.network))),
                    );
                }
                if let Some(private_id) = state.store.private_bindings.get(&id) {
                    if self.devices.private_ha_mode() {
                        return Err("Private proxy-only export is unavailable in HA mode; export a mixed WireGuard profile".into());
                    }
                    state.check_private_binding(&id, private_id)?;
                    return export::profile_bound_private(&id, r, l, &host);
                }
                if self.devices.private_policy_runtime() && !self.devices.private_network_reserved()
                {
                    if let Endpoint::Wireguard {
                        public_key,
                        reserved,
                        ..
                    } = &l.endpoint
                    {
                        let ordinary_listener = Listener {
                            epoch: l.epoch.clone(),
                            port: l.port,
                            endpoint: Endpoint::Wireguard {
                                public_key: public_key.clone(),
                                reserved: reserved.clone(),
                                private_network: false,
                            },
                            bootstrap: Vec::new(),
                        };
                        return export::profile(
                            &id,
                            r,
                            &ordinary_listener,
                            &host,
                            state.listeners.get("tuic"),
                        );
                    }
                }
                return export::profile(&id, r, l, &host, state.listeners.get("tuic"));
            }
        };
        if let Some(network) = configure {
            if !state.private_policy_snapshot.enabled
                || !self.devices.private_policy_runtime()
                || !state.store.private_namespace_reserved
            {
                return Err("Enable private networking before pairing devices".into());
            }
            refresh |= !next.pairs.contains_key(&id);
            next.configure(&state, &id, network)?;
        }
        let peer_id = next
            .pairs
            .get(&id)
            .or_else(|| state.store.pairs.get(&id))
            .map(|pair| pair.id.clone());
        if let Some(pair) = next.pairs.get(&id) {
            let owner = &next.rows[&id];
            let (name, enabled) = (owner.name.clone(), owner.enabled);
            let peer = next.rows.get_mut(&pair.id).unwrap();
            peer.name = name;
            peer.enabled = enabled;
            if rotate {
                let listener = state.account_listener("wireguard")?;
                peer.secret = listener.generate();
                peer.feed_secret = None;
            }
        }
        if !next.valid_advertisements() {
            return Err("Check service names, duplicates, limits and receiving ports".into());
        }
        if !next.valid_private_only() || !next.valid_pairs() {
            return Err("Invalid private credential scope".into());
        }
        let mut replacements = Vec::new();
        if refresh {
            for key in std::iter::once(id.clone()).chain(peer_id) {
                let replacement = next
                    .rows
                    .get(&key)
                    .map(|r| {
                        Account::from_record(key.clone(), r).ok_or("Invalid private credential")
                    })
                    .transpose()?;
                replacements.push((key, replacement));
            }
        }
        next.revision = next.revision.checked_add(1).ok_or("Revision overflow")?;
        let path = self.path.with_file_name("devices.json");
        let mut renamed = false;
        let mut save = || -> std::io::Result<()> {
            let mut f = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                f.as_file()
                    .set_permissions(std::fs::Permissions::from_mode(0o600))?;
            }
            f.write_all(&serde_json::to_vec(&next)?)?;
            f.as_file().sync_all()?;
            f.persist(&path)?;
            renamed = true;
            #[cfg(unix)]
            std::fs::File::open(path.parent().unwrap())?.sync_all()?;
            Ok(())
        };
        // A failure after rename is ambiguous. Keep the current account
        // snapshot inaccessible and reserved rather than allowing stale
        // credentials or an old ACL to authorize traffic.
        if save().is_err() {
            if renamed {
                self.invalidate_private_policy_storage(&mut state);
            }
            return Err("Cannot persist accounts".into());
        }
        for (key, replacement) in replacements {
            let old = state.accounts.remove(&key);
            if let Some(mut account) = replacement {
                if let Some(previous) = &old {
                    account.traffic = previous.traffic.clone();
                }
                state.accounts.insert(key, account);
            }
            if let Some(previous) = old {
                previous.revoked.send_replace(true);
            }
        }
        let next_policy_revision =
            (next.private_network_policy != state.store.private_network_policy).then(|| {
                let policy = next.private_network_policy.clone().unwrap();
                let revision = policy.revision;
                state.private_policy_snapshot = Arc::new(policy);
                revision
            });
        if next.private_namespace_reserved {
            self.devices.reserve_private_network();
        }
        state.store = next;
        self.devices.changes.send_replace(state.store.revision);
        if let Some(revision) = next_policy_revision {
            self.devices.private_policy_changes.send_replace(revision);
        }
        let mut result = state.list(doc);
        result["private_ha_mode"] = json!(self.devices.private_ha_mode());
        if creating {
            result["created_id"] = json!(id);
        }
        Ok(result)
    }
}

pub(crate) async fn handle(
    req: Request<
        impl hyper::body::Body<
            Data = hyper::body::Bytes,
            Error: Into<Box<dyn std::error::Error + Send + Sync>>,
        >,
    >,
    center: Arc<Center>,
) -> Response<BoxBody> {
    let request = match *req.method() {
        Method::GET => None,
        Method::POST => {
            let Ok(body) = Limited::new(req.into_body(), 4096).collect().await else {
                return error_response(StatusCode::PAYLOAD_TOO_LARGE, "Request too large");
            };
            let Ok(change) = serde_json::from_slice(&body.to_bytes()) else {
                return error_response(StatusCode::BAD_REQUEST, "Invalid account request");
            };
            Some(change)
        }
        _ => return error_response(StatusCode::METHOD_NOT_ALLOWED, "Expected GET or POST"),
    };
    let mut response = match tokio::task::spawn_blocking(move || center.devices_api(request)).await
    {
        Ok(Ok(value)) => json_response(&value),
        Ok(Err(msg)) => error_response(
            if msg.starts_with("Revision conflict") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            },
            &msg,
        ),
        Err(_) => error_response(StatusCode::INTERNAL_SERVER_ERROR, "Account task failed"),
    };
    response.headers_mut().insert(
        hyper::header::CACHE_CONTROL,
        hyper::header::HeaderValue::from_static("no-store"),
    );
    response
}

fn single_header<'a>(
    headers: &'a hyper::HeaderMap,
    name: &str,
) -> std::result::Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    first.to_str().map(Some).map_err(|_| ())
}

fn parse_host_authority(host: &str) -> Option<hyper::http::uri::Authority> {
    let trimmed = host.trim();
    if trimmed.is_empty() || trimmed.contains('@') {
        return None;
    }
    trimmed.parse::<hyper::http::uri::Authority>().ok()
}

fn is_loopback_host(authority: &hyper::http::uri::Authority) -> bool {
    matches!(authority.host(), "127.0.0.1" | "[::1]" | "localhost")
}

fn is_json_content_type<B>(req: &Request<B>) -> bool {
    req.method() != Method::POST
        || req
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
            })
}

pub(crate) fn is_same_origin_for_host(origin: &str, host: &str) -> bool {
    let Some((scheme, rest)) = origin.trim().split_once("://") else {
        return false;
    };
    let default_port = if scheme.eq_ignore_ascii_case("http") {
        80u16
    } else if scheme.eq_ignore_ascii_case("https") {
        443u16
    } else {
        return false;
    };
    let (Some(host_authority), Some(origin_authority)) =
        (parse_host_authority(host), parse_host_authority(rest))
    else {
        return false;
    };
    if !origin_authority
        .host()
        .eq_ignore_ascii_case(host_authority.host())
    {
        return false;
    }
    let origin_port = origin_authority.port_u16().unwrap_or(default_port);
    match host_authority.port_u16() {
        Some(host_port) => origin_port == host_port,
        None => origin_port == default_port,
    }
}

pub(crate) fn is_allowed_origin_for_local_request(origin: &str, host: &str) -> bool {
    let origin_trimmed = origin.trim();
    if origin_trimmed.is_empty() {
        return false;
    }
    if origin_trimmed.eq_ignore_ascii_case("tauri://localhost")
        || origin_trimmed.eq_ignore_ascii_case("http://tauri.localhost")
        || origin_trimmed.eq_ignore_ascii_case("https://tauri.localhost")
    {
        return true;
    }
    let Some(authority) = parse_host_authority(host) else {
        return false;
    };
    is_loopback_host(&authority) && is_same_origin_for_host(origin_trimmed, host)
}

pub(crate) fn local_request<B>(req: &Request<B>) -> bool {
    let headers = req.headers();
    let Ok(Some(host)) = single_header(headers, "host") else {
        return false;
    };
    let Some(authority) = parse_host_authority(host) else {
        return false;
    };
    let (Ok(origin), Ok(site)) = (
        single_header(headers, "origin"),
        single_header(headers, "sec-fetch-site"),
    ) else {
        return false;
    };
    if site.is_some_and(|s| s.trim().eq_ignore_ascii_case("cross-site")) && origin.is_none() {
        return false;
    }
    is_loopback_host(&authority)
        && origin.is_none_or(|value| is_allowed_origin_for_local_request(value, host))
        && is_json_content_type(req)
}

pub(crate) fn remote_request<B>(req: &Request<B>) -> bool {
    let headers = req.headers();
    let Ok(Some(host)) = single_header(headers, "host") else {
        return false;
    };
    if parse_host_authority(host).is_none() {
        return false;
    }
    let (Ok(origin), Ok(site)) = (
        single_header(headers, "origin"),
        single_header(headers, "sec-fetch-site"),
    ) else {
        return false;
    };
    if site.is_some_and(|s| s.trim().eq_ignore_ascii_case("cross-site")) {
        return false;
    }
    origin.is_none_or(|value| is_same_origin_for_host(value, host)) && is_json_content_type(req)
}

#[cfg(test)]
mod tests;
