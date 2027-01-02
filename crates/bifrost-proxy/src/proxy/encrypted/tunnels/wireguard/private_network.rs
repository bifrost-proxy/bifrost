//! Opt-in, IPv4-only device network. Never send private destinations into the
//! internet proxy; authorization is tied to managed account identities, not IPs.
// The fence is exercised independently until a real shared authority is
// connected to the runtime. Single-gateway operation does not claim HA.
#[cfg(any(test, target_os = "linux"))]
mod authority;
mod bridge_registry;
#[cfg(any(test, target_os = "linux"))]
mod etcd;
#[cfg(test)]
mod flow_tests;
#[cfg(target_os = "linux")]
mod ha_config;
#[cfg(target_os = "linux")]
mod ha_runtime;
mod reject_rst;
pub(crate) mod scheduler;
mod slot;
use bifrost_policy::policy::{
    devices::{
        Account, PrivateIdentity, PrivateNetworkPolicy, PrivateNetworkPolicySpec, PrivateRule,
        PrivateServiceTransport,
    },
    Center,
};
pub(crate) use bridge_registry::{BridgeProtocol, BridgeRegistration};
use parking_lot::Mutex;
use reject_rst::tcp_reject_reset;
pub(super) use reject_rst::ConsumeOutcome;
use serde::Deserialize;
pub(crate) use slot::NetworkSlot;
use std::{
    collections::HashMap,
    io,
    net::{IpAddr, Ipv4Addr},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

const MAX_RULES: usize = 1024;
const MAX_FLOWS: usize = 4096;
const MAX_FLOWS_PER_PEER: usize = 256;
const MTU: usize = 1280;
// Match the private ingress burst budget. A smaller second queue loses
// contiguous TCP segments while the destination encrypts a previous burst.
// At the enforced 1280-byte MTU this bounds queued IP data to 2.5 MiB.
pub(super) const QUEUE: usize = 2048;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    from: String,
    to: String,
    #[serde(default)]
    tcp: Vec<u16>,
    #[serde(default)]
    udp: Vec<u16>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    rules: Vec<Rule>,
    #[serde(default = "default_dns_rate")]
    dns_queries_per_second: u16,
    #[serde(default = "default_dns_associations")]
    dns_max_associations: usize,
    #[serde(default = "default_dns_associations_per_device")]
    dns_max_associations_per_device: usize,
}
fn default_dns_associations() -> usize {
    256
}
fn default_dns_associations_per_device() -> usize {
    8
}
fn default_dns_rate() -> u16 {
    64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Tuple {
    src: Ipv4Addr,
    dst: Ipv4Addr,
    sport: u16,
    dport: u16,
    proto: u8,
}
impl Tuple {
    fn reverse(self) -> Self {
        Self {
            src: self.dst,
            dst: self.src,
            sport: self.dport,
            dport: self.sport,
            proto: self.proto,
        }
    }

    fn idle(self) -> Duration {
        Duration::from_secs(if self.proto == 6 { 7200 } else { 60 })
    }
}

fn pool(ip: Ipv4Addr) -> bool {
    ip.octets()[..3] == [10, 77, 0]
}

fn managed(ip: IpAddr) -> Option<Ipv4Addr> {
    match ip {
        IpAddr::V4(ip) if pool(ip) && (2..=254).contains(&ip.octets()[3]) => Some(ip),
        _ => None,
    }
}

fn destination(packet: &[u8]) -> Option<Ipv4Addr> {
    if packet.len() < 20 || packet[0] >> 4 != 4 {
        return None;
    }
    Some(Ipv4Addr::new(
        packet[16], packet[17], packet[18], packet[19],
    ))
}

fn reserved_destination(packet: &[u8]) -> bool {
    if destination(packet).is_some_and(pool) {
        return true;
    }
    // Do not let IPv4-mapped private destinations reach an OS dial through
    // the IPv6 proxy path either.
    packet.len() >= 40
        && packet[0] >> 4 == 6
        && packet[24..34] == [0; 10]
        && packet[34..36] == [0xff; 2]
        && pool(Ipv4Addr::new(
            packet[36], packet[37], packet[38], packet[39],
        ))
}

struct Packet {
    tuple: Tuple,
    syn: bool,
    rst: bool,
    fin: bool,
}
fn parse(packet: &[u8]) -> Option<Packet> {
    let dst = destination(packet)?;
    // Reject options and fragments: every forwarded datagram must carry its
    // full transport header. The client endpoint MTU is already bounded.
    if packet[0] != 0x45
        || usize::from(u16::from_be_bytes([packet[2], packet[3]])) != packet.len()
        || packet.len() > MTU
        || packet[6] & 0xbf != 0
        || packet[7] != 0
        || packet[8] <= 1
        || packet.len() < 28
        || checksum(&packet[..20]) != 0
    {
        return None;
    }
    let proto = packet[9];
    let header = &packet[20..];
    // For Echo the two tuple fields hold identifier and sequence instead
    // of ports. Reverse them on replies, including valid zero values.
    if proto == 1 {
        let (sport, dport) = echo_key(header)?;
        return Some(Packet {
            tuple: Tuple {
                src: Ipv4Addr::new(packet[12], packet[13], packet[14], packet[15]),
                dst,
                sport,
                dport,
                proto,
            },
            syn: false,
            rst: false,
            fin: false,
        });
    }
    let (syn, rst, fin) = match proto {
        6 if header.len() >= 20 => {
            let offset = usize::from(header[12] >> 4) * 4;
            if offset < 20 || offset > header.len() {
                return None;
            }
            let flags = header[13];
            (flags & 0x17 == 0x02, flags & 0x04 != 0, flags & 0x01 != 0)
        }
        17 if usize::from(u16::from_be_bytes([header[4], header[5]])) == header.len() => {
            (false, false, false)
        }
        _ => return None,
    };
    let src = Ipv4Addr::new(packet[12], packet[13], packet[14], packet[15]);
    let sport = u16::from_be_bytes([header[0], header[1]]);
    let dport = u16::from_be_bytes([header[2], header[3]]);
    if sport == 0 || dport == 0 {
        return None;
    }
    Some(Packet {
        tuple: Tuple {
            src,
            dst,
            sport,
            dport,
            proto,
        },
        syn,
        rst,
        fin,
    })
}

fn echo_key(header: &[u8]) -> Option<(u16, u16)> {
    if header[1] != 0 || checksum(header) != 0 {
        return None;
    }
    let id = u16::from_be_bytes([header[4], header[5]]);
    let seq = u16::from_be_bytes([header[6], header[7]]);
    match header[0] {
        8 => Some((id, seq)),
        0 => Some((seq, id)),
        _ => None,
    }
}

fn checksum(bytes: &[u8]) -> u16 {
    let (pairs, tail) = bytes.as_chunks::<2>();
    let mut sum = pairs
        .iter()
        .map(|&pair| u32::from(u16::from_be_bytes(pair)))
        .sum::<u32>();
    if let Some(&last) = tail.first() {
        sum += u32::from(last) << 8;
    }
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

struct Online {
    generation: u64,
    account: Arc<Account>,
    sender: scheduler::Sender,
}

#[cfg(target_os = "linux")]
type HaStamp = authority::FenceStamp;
#[cfg(not(target_os = "linux"))]
type HaStamp = ();
#[cfg(target_os = "linux")]
pub(super) type MemberStamp = authority::MemberStamp;
#[cfg(not(target_os = "linux"))]
pub(super) type MemberStamp = ();

const TCP_UNCONFIRMED_IDLE: Duration = Duration::from_secs(30);

struct Flow {
    policy_revision: u64,
    ha: Option<HaStamp>,
    from: u64,
    to: u64,
    last: Instant,
    fin: u8,
    seen_reply: bool,
}
impl Flow {
    fn idle(&self, tuple: Tuple) -> Duration {
        if self.fin == 3 || (tuple.proto == 6 && !self.seen_reply) {
            TCP_UNCONFIRMED_IDLE
        } else {
            tuple.idle()
        }
    }

    fn live(&self, tuple: Tuple, now: Instant) -> bool {
        now.duration_since(self.last) < self.idle(tuple)
    }
}

#[derive(Default)]
struct State {
    next: u64,
    online: HashMap<Ipv4Addr, Online>,
    flows: HashMap<Tuple, Flow>,
    dns_limits: HashMap<String, (Instant, u16)>,
    dns_associations: HashMap<String, usize>,
    dns_associations_total: usize,
    bridge: bridge_registry::BridgeState,
}

enum ForwardOrigin {
    Wireguard {
        source: Arc<Account>,
        source_ip: Ipv4Addr,
        source_generation: u64,
        target_generation: u64,
    },
    Bridge {
        port: u16,
        generation: u64,
    },
}

pub(crate) struct Forwarded {
    policy_revision: u64,
    ha: Option<HaStamp>,
    pub(crate) bytes: Vec<u8>,
    origin: ForwardOrigin,
}

pub(crate) struct Network {
    #[cfg(target_os = "linux")]
    ha: Option<ha_runtime::HaNetwork>,
    ha_enabled: bool,
    // Static constructor is retained for isolated legacy tests. Production
    // always seeds/delivers through the durable Center policy.
    dynamic: bool,
    seed_enabled: bool,
    rules: Vec<Rule>,
    dns_rate: u16,
    dns_max_associations: usize,
    dns_max_associations_per_device: usize,
    state: Mutex<State>,
}

/// Holds one per-device/global private DNS association slot for the
/// lifetime of the connection and all pending response permits.
pub(super) struct DnsLease {
    network: Arc<Network>,
    device: String,
}
impl Drop for DnsLease {
    fn drop(&mut self) {
        let mut state = self.network.state.lock();
        if let Some(count) = state.dns_associations.get_mut(&self.device) {
            *count -= 1;
            if *count == 0 {
                state.dns_associations.remove(&self.device);
            }
            state.dns_associations_total -= 1;
        }
    }
}

pub(crate) struct Registration {
    network: Arc<Network>,
    ip: Ipv4Addr,
    generation: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut state = self.network.state.lock();
        if state
            .online
            .get(&self.ip)
            .is_some_and(|p| p.generation == self.generation)
        {
            state.online.remove(&self.ip);
        }
        state
            .flows
            .retain(|_, f| f.from != self.generation && f.to != self.generation);
        state.bridge.retire_target(self.generation);
    }
}

impl Network {
    #[cfg(test)]
    pub(super) fn new(json: &str) -> io::Result<Arc<Self>> {
        Self::build(json, None, false, true)
    }
    pub(super) fn production(json: Option<&str>, ha_json: Option<&str>) -> io::Result<Arc<Self>> {
        Self::build(
            json.unwrap_or(r#"{"rules":[]}"#),
            ha_json,
            true,
            json.is_some(),
        )
    }
    fn build(
        json: &str,
        ha_json: Option<&str>,
        dynamic: bool,
        seed_enabled: bool,
    ) -> io::Result<Arc<Self>> {
        #[cfg(not(target_os = "linux"))]
        if ha_json.is_some() {
            return Err(super::invalid());
        }
        #[cfg(target_os = "linux")]
        let ha = ha_json.map(ha_runtime::HaNetwork::new).transpose()?;
        if json.len() > 256 * 1024 {
            return Err(super::invalid());
        }
        let config: Config = serde_json::from_str(json).map_err(|_| super::invalid())?;
        if config.dns_queries_per_second == 0
            || config.dns_queries_per_second > 1024
            || !(1..=512).contains(&config.dns_max_associations)
            || !(1..=64).contains(&config.dns_max_associations_per_device)
            || config.dns_max_associations_per_device > config.dns_max_associations
            || config.rules.len() > MAX_RULES
            || config.rules.iter().any(|r| {
                uuid::Uuid::parse_str(&r.from).is_err()
                    || uuid::Uuid::parse_str(&r.to).is_err()
                    || r.from == r.to
                    || r.tcp.len() + r.udp.len() > 128
                    || r.tcp.contains(&0)
                    || r.udp.contains(&0)
                    || r.tcp.is_empty() && r.udp.is_empty()
            })
        {
            return Err(super::invalid());
        }
        if ha_json.is_some()
            && config.rules.iter().any(|r| {
                uuid::Uuid::parse_str(&r.from)
                    .ok()
                    .is_none_or(|u| u.is_nil() || u.to_string() != r.from)
                    || uuid::Uuid::parse_str(&r.to)
                        .ok()
                        .is_none_or(|u| u.is_nil() || u.to_string() != r.to)
            })
        {
            return Err(super::invalid());
        }
        Ok(Arc::new(Self {
            #[cfg(target_os = "linux")]
            ha,
            ha_enabled: ha_json.is_some(),
            dynamic,
            seed_enabled,
            rules: config.rules,
            dns_rate: config.dns_queries_per_second,
            dns_max_associations: config.dns_max_associations,
            dns_max_associations_per_device: config.dns_max_associations_per_device,
            state: Mutex::default(),
        }))
    }

    fn legacy_rules(&self) -> Vec<PrivateRule> {
        self.rules
            .iter()
            .map(|r| {
                // Legacy ACL accepted repeated ports; canonicalize without
                // changing allow semantics before strict durable validation.
                let mut tcp = r.tcp.clone();
                tcp.sort_unstable();
                tcp.dedup();
                let mut udp = r.udp.clone();
                udp.sort_unstable();
                udp.dedup();
                PrivateRule {
                    full: false,
                    from: r.from.clone(),
                    to: r.to.clone(),
                    tcp,
                    udp,
                }
            })
            .collect()
    }
    /// Called before any ingress accepts traffic. Even disabled pool is
    /// durably reserved; environment is a seed, not a subsequent override.
    pub(crate) fn startup_seed_present(&self) -> bool {
        self.seed_enabled
    }
    pub(crate) fn initialize(&self, policies: &Center) -> io::Result<()> {
        if self.dynamic {
            let seed = self.seed_enabled.then(|| PrivateNetworkPolicySpec {
                enabled: true,
                rules: self.legacy_rules(),
                groups: vec![],
            });
            policies
                .seed_private_network_policy(seed, self.ha_enabled)
                .map_err(io::Error::other)?;
            policies.devices.set_private_policy_runtime(true);
        }
        Ok(())
    }
    pub(super) fn snapshot(&self, policies: &Center) -> Arc<PrivateNetworkPolicy> {
        if self.dynamic {
            policies.private_network_policy()
        } else {
            Arc::new(PrivateNetworkPolicy {
                revision: 0,
                enabled: true,
                rules: self.legacy_rules(),
                groups: vec![],
            })
        }
    }
    pub(super) fn policy_valid(&self, policies: &Center, revision: u64) -> bool {
        let p = self.snapshot(policies);
        p.enabled && p.revision == revision
    }
    pub(super) fn with_policy<R>(
        &self,
        policies: &Center,
        revision: u64,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        if self.dynamic {
            policies.with_private_network_policy(revision, action)
        } else if revision == 0 {
            Some(action())
        } else {
            None
        }
    }
    pub(super) fn with_identity<R>(
        &self,
        policies: &Center,
        revision: u64,
        source: &PrivateIdentity,
        target: Option<&PrivateIdentity>,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        if self.dynamic {
            policies.with_private_network_identity_delivery(revision, source, target, action)
        } else if revision == 0 {
            policies.with_private_identity_delivery(source, target, action)
        } else {
            None
        }
    }
    pub(super) async fn policy_revoked(&self, policies: &Center, revision: u64) {
        if !self.dynamic {
            std::future::pending::<()>().await;
            return;
        }
        let mut rx = policies.subscribe_private_network_policy();
        if !self.policy_valid(policies, revision) {
            return;
        }
        // Durability uncertainty can notify the same revision while
        // invalidating authorization. Observe every transition and recheck
        // the actual snapshot, not only the numeric watch value.
        loop {
            if rx.changed().await.is_err() || !self.policy_valid(policies, revision) {
                return;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn open_dns_association(
        self: &Arc<Self>,
        canonical_id: &str,
    ) -> Option<Arc<DnsLease>> {
        self.allocate_dns_association(canonical_id)
    }
    pub(super) fn open_dns_association_at(
        self: &Arc<Self>,
        canonical_id: &str,
        policies: &Center,
        revision: u64,
    ) -> Option<Arc<DnsLease>> {
        // Budget reservation does not emit data; recheck at DNS query and
        // response publication. Don't acquire registry lock under policy lock.
        if !self.policy_valid(policies, revision) {
            return None;
        }
        let lease = self.allocate_dns_association(canonical_id)?;
        self.policy_valid(policies, revision).then_some(lease)
    }
    fn allocate_dns_association(self: &Arc<Self>, canonical_id: &str) -> Option<Arc<DnsLease>> {
        if !self.private_bridge_enabled() {
            return None;
        }
        let mut state = self.state.lock();
        if state.dns_associations_total >= self.dns_max_associations
            || state
                .dns_associations
                .get(canonical_id)
                .copied()
                .unwrap_or(0)
                >= self.dns_max_associations_per_device
        {
            return None;
        }
        *state
            .dns_associations
            .entry(canonical_id.to_owned())
            .or_default() += 1;
        state.dns_associations_total += 1;
        Some(Arc::new(DnsLease {
            network: self.clone(),
            device: canonical_id.to_owned(),
        }))
    }

    pub(crate) fn private_bridge_enabled(&self) -> bool {
        !self.ha_enabled
    }
    pub(super) fn ha_enabled(&self) -> bool {
        self.ha_enabled
    }
    pub(super) fn wg_ready(&self) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(ha) = &self.ha {
            return ha.ready();
        }
        !self.ha_enabled
    }
    #[cfg(target_os = "linux")]
    pub(super) fn start_ha(
        &self,
        center: Arc<Center>,
        export: Option<&std::path::Path>,
    ) -> io::Result<Option<ha_runtime::Supervisor>> {
        self.ha
            .as_ref()
            .map(|h| h.start(center, &self.rules, export))
            .transpose()
    }
    pub(super) fn member_stamp(&self, a: &Account) -> Option<Option<MemberStamp>> {
        #[cfg(target_os = "linux")]
        if let Some(ha) = &self.ha {
            return Some(Some(ha.member(&a.id, managed(a.address?)?)?));
        }
        let _ = a;
        (!self.ha_enabled).then_some(None)
    }
    pub(super) fn with_member<R>(
        &self,
        stamp: &Option<MemberStamp>,
        a: &Account,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        if a.is_revoked() {
            return None;
        }
        #[cfg(target_os = "linux")]
        if let Some(ha) = &self.ha {
            return ha
                .with_member(stamp.as_ref()?, || (!a.is_revoked()).then(action))
                .flatten();
        }
        if self.ha_enabled || stamp.is_some() {
            return None;
        }
        Some(action())
    }
    fn member_matches_flow(&self, member: &Option<MemberStamp>, stamp: &Option<HaStamp>) -> bool {
        #[cfg(target_os = "linux")]
        if self.ha_enabled {
            return member
                .as_ref()
                .zip(stamp.as_ref())
                .is_some_and(|(m, s)| m.matches_flow(s));
        }
        !self.ha_enabled && member.is_none() && stamp.is_none()
    }
    fn valid_ha(&self, stamp: &Option<HaStamp>) -> bool {
        #[cfg(target_os = "linux")]
        if let Some(ha) = &self.ha {
            return stamp.as_ref().is_some_and(|s| ha.check(s));
        }
        !self.ha_enabled && stamp.is_none()
    }
    fn mint_flow(&self, a: &str, src: Ipv4Addr, b: &str, dst: Ipv4Addr) -> Option<Option<HaStamp>> {
        #[cfg(target_os = "linux")]
        if let Some(ha) = &self.ha {
            return Some(Some(ha.mint(a, src, b, dst)?));
        }
        let _ = (a, src, b, dst);
        (!self.ha_enabled).then_some(None)
    }
    pub(crate) fn register(
        self: &Arc<Self>,
        account: &Account,
    ) -> Option<(Registration, scheduler::Receiver)> {
        let ip = managed(account.address?)?;
        if account.is_revoked() {
            return None;
        }
        let mut state = self.state.lock();
        if let Some(old) = state.online.get(&ip) {
            // A duplicate address must never replace a live identity.
            if !old.account.is_revoked() && !old.sender.is_closed() {
                return None;
            }
            let old = old.generation;
            state
                .flows
                .retain(|_, flow| flow.from != old && flow.to != old);
            state.bridge.retire_target(old);
        }
        state.next = state.next.checked_add(1)?;
        let generation = state.next;
        let (sender, receiver) = scheduler::channel(account.wireguard_plane().clone());
        state.online.insert(
            ip,
            Online {
                generation,
                account: Arc::new(account.clone()),
                sender,
            },
        );
        Some((
            Registration {
                network: self.clone(),
                ip,
                generation,
            },
            receiver,
        ))
    }

    /// Direct authenticated WireGuard only. Build and immediately send
    /// exact service SRV records while the identity/ACL guard is held; no
    /// cross-protocol queued directory responses or public DNS recursion.
    pub(super) fn service_dns_reply(
        &self,
        source: &Account,
        packet: &[u8],
        policies: &Center,
        send: impl FnOnce(&[u8]),
    ) -> bool {
        use hickory_resolver::proto::{
            op::{Message, MessageType, OpCode, ResponseCode},
            rr::{
                rdata::{PTR, SRV, TXT},
                DNSClass, Name, RData, Record, RecordType,
            },
        };
        // Avoid parsing ordinary forwarded traffic twice.
        if !self.dynamic
            || self.ha_enabled
            || packet.len() < 28
            || packet.len() > 28 + 512
            || packet[0] != 0x45
            || packet[9] != 17
            || packet[16..20] != [10, 77, 0, 1]
            || packet[22..24] != [0, 53]
        {
            return false;
        }
        let Some(parsed) = parse(packet) else {
            return false;
        };
        let t = parsed.tuple;
        if t.dst != Ipv4Addr::new(10, 77, 0, 1) || t.proto != 17 || t.dport != 53 {
            return false;
        }
        let Ok(request) = Message::from_vec(&packet[28..]) else {
            return false;
        };
        if request.metadata.message_type != MessageType::Query
            || request.metadata.op_code != OpCode::Query
            || request.queries.len() != 1
        {
            return false;
        }
        let query = &request.queries[0];
        let name = query.name().to_ascii().to_ascii_lowercase();
        let Some(label) = name.strip_suffix(".services.bifrost.internal.") else {
            return false;
        };
        // Keep the original type-level SRV lookup. DNS-SD clients browse
        // PTR first and then resolve the selected instance's SRV and TXT.
        let (instance, label) = match label.split_once('.') {
            Some((owner, rest)) if owner.starts_with("device-") => (Some(&owner[7..]), rest),
            _ => (None, label),
        };
        if !matches!(
            (query.query_type(), instance),
            (RecordType::SRV, _) | (RecordType::PTR, None) | (RecordType::TXT, Some(_))
        ) {
            return false;
        }
        let Some((service, transport)) = label
            .strip_prefix('_')
            .and_then(|label| label.rsplit_once("._"))
        else {
            return false;
        };
        let transport = match transport {
            "tcp" => PrivateServiceTransport::Tcp,
            "udp" => PrivateServiceTransport::Udp,
            _ => return false,
        };
        let policy = self.snapshot(policies);
        if !policy.enabled
            || source.address != Some(t.src.into())
            || source.is_revoked()
            || query.query_class() != DNSClass::IN
            || !self.take_dns_budget(&source.id)
        {
            return true;
        }
        let _ = policies.with_private_service_records(
            policy.revision,
            source,
            service,
            transport,
            |records| {
                let mut response = Message::response(request.metadata.id, request.metadata.op_code);
                response.metadata.authoritative = true;
                response.metadata.recursion_desired = request.metadata.recursion_desired;
                response.queries = request.queries.clone();
                for record in records
                    .iter()
                    .filter(|r| instance.is_none_or(|id| id == r.device_id))
                {
                    let owner = format!("device-{}", record.device_id);
                    let data = match query.query_type() {
                        RecordType::PTR => {
                            let Ok(target) = Name::from_ascii(format!("{owner}.{name}")) else {
                                return;
                            };
                            RData::PTR(PTR(target))
                        }
                        RecordType::TXT => {
                            RData::TXT(TXT::try_from(String::new()).expect("empty TXT record"))
                        }
                        _ => {
                            let Ok(target) = Name::from_ascii(format!("{owner}.bifrost.internal."))
                            else {
                                return;
                            };
                            RData::SRV(SRV::new(0, 0, record.port, target))
                        }
                    };
                    response.add_answer(Record::from_rdata(
                        query.name().clone(),
                        u32::from(record.ttl_seconds.min(5)),
                        data,
                    ));
                }
                if response.answers.is_empty() {
                    response.metadata.response_code = ResponseCode::NXDomain;
                }
                let Ok(payload) = response.to_vec() else {
                    return;
                };
                if payload.len() > 512 {
                    return;
                }
                let mut bytes = Vec::new();
                if etherparse::PacketBuilder::ipv4(t.dst.octets(), t.src.octets(), 64)
                    .udp(t.dport, t.sport)
                    .write(&mut bytes, &payload)
                    .is_ok()
                {
                    send(&bytes);
                }
            },
        );
        // Never fall through for a recognized directory query.
        true
    }

    fn take_dns_budget(&self, canonical_id: &str) -> bool {
        let now = Instant::now();
        let mut state = self.state.lock();
        if !state.dns_limits.contains_key(canonical_id) {
            state.dns_limits.retain(|_, (last, _)| {
                now.saturating_duration_since(*last) < Duration::from_secs(60)
            });
            if state.dns_limits.len() >= 1024 {
                return false;
            }
        }
        let limit = state
            .dns_limits
            .entry(canonical_id.to_owned())
            .or_insert((now, 0));
        if now.saturating_duration_since(limit.0) >= Duration::from_secs(1) {
            *limit = (now, 0);
        }
        if limit.1 >= self.dns_rate {
            return false;
        }
        limit.1 += 1;
        true
    }

    /// The reserved gateway address offers a non-recursive, ACL-filtered
    /// private DNS service over an already authenticated WireGuard session.
    /// Unrecognized or unauthorized names never reach public DNS.
    pub(super) fn dns_reply(
        &self,
        source: &Account,
        packet: &[u8],
        policies: &Center,
    ) -> Option<(u64, Vec<u8>)> {
        let policy = self.snapshot(policies);
        if !policy.enabled {
            return None;
        }
        let parsed = parse(packet)?;
        let t = parsed.tuple;
        if t.dst != Ipv4Addr::new(10, 77, 0, 1)
            || t.proto != 17
            || t.dport != 53
            || source.is_revoked()
            || source.address != Some(t.src.into())
            || policies.view().broken
            || policies
                .devices
                .target("wireguard", &source.id)
                .as_deref()
                .is_none_or(|target| target == "deny")
            || packet.len() > 28 + 512
        {
            return None;
        }
        let payload =
            self.private_dns_payload(&source.id, &packet[28..], policies, policy.revision)?;
        if source.is_revoked() {
            return None;
        }
        let mut bytes = Vec::new();
        etherparse::PacketBuilder::ipv4(t.dst.octets(), t.src.octets(), 64)
            .udp(t.dport, t.sport)
            .write(&mut bytes, &payload)
            .ok()?;
        Some((policy.revision, bytes))
    }

    pub(super) fn with_dns_reply<R>(
        &self,
        policies: &Center,
        revision: u64,
        member: &Option<MemberStamp>,
        source: &Account,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        if self.ha_enabled {
            if !self.policy_valid(policies, revision) {
                return None;
            }
            return self.with_member(member, source, action);
        }
        if self.dynamic {
            let identity = policies.devices.private_identity("wireguard", source)?;
            return self.with_identity(policies, revision, &identity, None, action);
        }
        self.with_policy(policies, revision, || (!source.is_revoked()).then(action))
            .flatten()
    }

    /// Caller must have already authenticated and validated the canonical
    /// identity. DNS visibility never grants a destination port.
    pub(super) fn private_dns_payload(
        &self,
        canonical_id: &str,
        query_bytes: &[u8],
        policies: &Center,
        revision: u64,
    ) -> Option<Vec<u8>> {
        let policy = self.snapshot(policies);
        if !policy.enabled || policy.revision != revision {
            return None;
        }
        use hickory_resolver::proto::{
            op::{Message, MessageType, OpCode, ResponseCode},
            rr::{rdata::A, DNSClass, RData, Record, RecordType},
        };
        if query_bytes.len() > 512
            || policies.view().broken
            || policies
                .devices
                .target("wireguard", canonical_id)
                .as_deref()
                .is_none_or(|target| target == "deny")
        {
            return None;
        }
        if !self.take_dns_budget(canonical_id) {
            return None;
        }
        let request = Message::from_vec(query_bytes).ok()?;
        if request.metadata.message_type != MessageType::Query
            || request.metadata.op_code != OpCode::Query
            || request.queries.len() != 1
        {
            return None;
        }
        let query = &request.queries[0];
        let name = query.name().to_ascii().to_ascii_lowercase();
        let label = name.strip_suffix(".bifrost.internal.").filter(|s| {
            !s.is_empty()
                && s.len() <= 63
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        let target = label
            .and_then(|label| policies.devices.private_dns_lookup(label))
            .filter(|(id, _)| id == canonical_id || policy.visible(canonical_id, id));
        let mut response = Message::response(request.metadata.id, request.metadata.op_code);
        response.metadata.authoritative = true;
        response.metadata.recursion_desired = request.metadata.recursion_desired;
        response.queries = request.queries.clone();
        if query.query_class() != DNSClass::IN {
            response.metadata.response_code = ResponseCode::Refused;
        } else if name == "_peers.bifrost.internal."
            && query.query_type() == RecordType::TXT
            && self.dynamic
            && !self.ha_enabled
        {
            // One octet per online device, at most 252 other addresses in
            // this /24. Never publish the full membership list to a client.
            let mut full = Vec::new();
            let mut scoped = Vec::new();
            let online: Vec<_> = self
                .state
                .lock()
                .online
                .iter()
                .map(|(addr, p)| (*addr, p.account.clone()))
                .collect();
            for (addr, account) in online {
                let id = &account.id;
                if id == canonical_id
                    || account.is_revoked()
                    || !policy.visible(canonical_id, id)
                    || policies
                        .devices
                        .target("wireguard", id)
                        .as_deref()
                        .is_none_or(|v| v == "deny")
                {
                    continue;
                }
                let list = if policy.full_access(canonical_id, id) {
                    &mut full
                } else {
                    &mut scoped
                };
                list.push(addr.octets()[3]);
            }
            response.add_answer(Record::from_rdata(
                query.name().clone(),
                8,
                RData::TXT(
                    hickory_resolver::proto::rr::rdata::TXT::try_new(
                        [b"BF1".to_vec(), full, scoped].into_iter(),
                    )
                    .ok()?,
                ),
            ));
        } else if let Some((_, ip)) = target {
            if query.query_type() == RecordType::A {
                response.add_answer(Record::from_rdata(
                    query.name().clone(),
                    15,
                    RData::A(A(ip)),
                ));
            }
        } else {
            response.metadata.response_code = ResponseCode::NXDomain;
        }
        let payload = response.to_vec().ok()?;
        if payload.len() > 512 {
            return None;
        }
        self.policy_valid(policies, revision).then_some(payload)
    }

    /// Return true for *all* private destinations, including denied, offline,
    /// or malformed packets. Never fall through to the regular proxy.
    #[cfg(test)]
    pub(super) fn consume(&self, source: &Account, packet: &[u8], policies: &Center) -> bool {
        self.consume_member(source, packet, policies, &None)
            .is_consumed()
    }
    pub(super) fn consume_member(
        &self,
        source: &Account,
        packet: &[u8],
        policies: &Center,
        member: &Option<MemberStamp>,
    ) -> ConsumeOutcome {
        if !reserved_destination(packet)
            || (self.dynamic && !policies.devices.private_network_reserved())
        {
            return ConsumeOutcome::NotPrivate;
        }
        let Some(parsed) = parse(packet) else {
            return ConsumeOutcome::Consumed;
        };
        let t = parsed.tuple;
        if source.is_revoked() || source.address != Some(t.src.into()) || t.src == t.dst {
            return ConsumeOutcome::Consumed;
        }
        let policy = self.snapshot(policies);
        if t.dst == bridge_registry::GATEWAY {
            // The gateway IP is a terminal private namespace, not an ordinary
            // proxy target. DNS replies are handled separately before consume.
            if policy.enabled && !policies.view().broken && self.private_bridge_enabled() {
                self.bridge_response(source, packet, &parsed, policies, policy.revision);
            }
            return ConsumeOutcome::Consumed;
        }
        if policies
            .devices
            .target("wireguard", &source.id)
            .as_deref()
            .is_none_or(|target| target == "deny")
        {
            return ConsumeOutcome::Consumed;
        }
        let reject = || {
            tcp_reject_reset(packet, &parsed)
                .map_or(ConsumeOutcome::Consumed, ConsumeOutcome::RejectedTcp)
        };
        if !policy.enabled || policies.view().broken {
            return reject();
        }
        let now = Instant::now();
        let mut state = self.state.lock();
        // A snapshot fetched before the registry lock may be outdated.
        // Do not let a stale admission reap newly authorized flow entries.
        if !self.policy_valid(policies, policy.revision) {
            return reject();
        }
        let Some(from) = state
            .online
            .get(&t.src)
            .filter(|p| p.account.id == source.id && !p.account.is_revoked())
        else {
            return ConsumeOutcome::Consumed;
        };
        let Some(to) = state.online.get(&t.dst).filter(|p| !p.account.is_revoked()) else {
            return reject();
        };
        let from_generation = from.generation;
        let to_generation = to.generation;
        let target = to.account.clone();
        let dest_id = &target.id;
        if policies
            .devices
            .target("wireguard", dest_id)
            .as_deref()
            .is_none_or(|target| target == "deny")
        {
            return reject();
        }
        let sender = to.sender.clone();
        let registered = from.account.clone();
        let echo = t.proto == 1;
        let reply = echo && packet[20] == 0;
        let permitted = if echo {
            policy.full_access(&source.id, dest_id)
        } else {
            policy.allows(&source.id, dest_id, t.proto, t.dport)
        };
        let valid = |f: &Flow, a, b| {
            f.policy_revision == policy.revision
                && f.from == a
                && f.to == b
                && f.live(t, now)
                && self.valid_ha(&f.ha)
        };
        let existing_forward = !reply
            && state
                .flows
                .get(&t)
                .is_some_and(|f| valid(f, from_generation, to_generation));
        let existing_reverse = (!echo || reply)
            && state
                .flows
                .get(&t.reverse())
                .is_some_and(|f| valid(f, to_generation, from_generation));
        // An Echo reply must match an outstanding request. Full access
        // does not authorize ICMP errors, redirects or unsolicited replies.
        if echo && (!permitted || (reply && !existing_reverse)) {
            return reject();
        }
        // A new TCP association can only start with an authorized SYN.
        if !existing_forward
            && !existing_reverse
            && !(permitted && (echo || t.proto == 17 || parsed.syn))
        {
            return reject();
        }
        if existing_reverse && parsed.syn && !permitted {
            return reject();
        }
        // Reusing a local port can produce the same tuple within the FIN
        // grace period. Treat the authorized SYN as a fresh admission. Keep
        // the old mapping intact until the replacement has actually queued.
        let reopen = parsed.syn && existing_forward && state.flows[&t].fin != 0;
        if reopen && !permitted {
            return reject();
        }
        let mut retire = None;
        if (!existing_forward || reopen) && !existing_reverse {
            state.flows.retain(|key, flow| {
                flow.policy_revision == policy.revision
                    && flow.live(*key, now)
                    && self.valid_ha(&flow.ha)
            });
            if state.flows.len() >= MAX_FLOWS_PER_PEER {
                let mut active = 0;
                let mut pending = 0;
                let mut closed = None;
                let mut own_closed = None;
                for (key, flow) in &state.flows {
                    if reopen && *key == t {
                        continue;
                    }
                    if flow.fin == 3 && closed.is_none_or(|(_, at)| flow.last < at) {
                        closed = Some((*key, flow.last));
                    }
                    if flow.from != from_generation {
                        continue;
                    }
                    if flow.fin == 3 && own_closed.is_none_or(|(_, at)| flow.last < at) {
                        own_closed = Some((*key, flow.last));
                    }
                    if key.proto == 6 && flow.seen_reply {
                        active += 1;
                    } else {
                        pending += 1;
                    }
                }
                let stats = source.wireguard_plane();
                let own = active + pending;
                // Borrow unused capacity only for peers with confirmed TCP.
                // Keep one quarter of the global table for other devices.
                // Reclaim a both-FIN slot only after a successful enqueue.
                let full = if reopen {
                    false
                } else if own >= MAX_FLOWS_PER_PEER {
                    retire = own_closed.map(|(k, _)| k);
                    own >= MAX_FLOWS / 4 + MAX_FLOWS_PER_PEER
                        || state.flows.len() >= MAX_FLOWS * 3 / 4
                } else if state.flows.len() >= MAX_FLOWS {
                    retire = closed.map(|(k, _)| k);
                    true
                } else {
                    false
                };
                // UDP, ICMP and outstanding opens still share the original
                // allowance, even if there is a closed TCP slot to recycle.
                // A burst can hit either limit. A reset at the confirmed
                // limit would permanently fail otherwise retryable opens.
                if pending >= MAX_FLOWS_PER_PEER || (full && retire.is_none()) {
                    if parsed.syn && active > 0 {
                        // Leave retry to TCP. No mapping or reverse permission
                        // is created for a deferred SYN.
                        stats
                            .syn_backpressure
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        return ConsumeOutcome::Consumed;
                    }
                    stats
                        .peer_limit
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return reject();
                }
            }
        }
        if source.is_revoked() {
            return ConsumeOutcome::Consumed;
        }
        // Reverse traffic retains the initiating stamp; it must never mint
        // authority again on lease reacquisition or epoch change.
        let ha = if existing_reverse {
            state.flows.get(&t.reverse()).map(|f| f.ha)
        } else if existing_forward {
            state.flows.get(&t).map(|f| f.ha)
        } else {
            self.mint_flow(&source.id, t.src, dest_id, t.dst)
        };
        let Some(ha) = ha else {
            return ConsumeOutcome::Consumed;
        };
        if !self.member_matches_flow(member, &ha) {
            return ConsumeOutcome::Consumed;
        }
        let mut bytes = packet.to_vec();
        bytes[8] -= 1;
        bytes[10] = 0;
        bytes[11] = 0;
        let sum = checksum(&bytes[..20]);
        bytes[10..12].copy_from_slice(&sum.to_be_bytes());
        let output = Forwarded {
            policy_revision: policy.revision,
            ha,
            bytes,
            origin: ForwardOrigin::Wireguard {
                source: registered,
                source_ip: t.src,
                source_generation: from_generation,
                target_generation: to_generation,
            },
        };
        let send = || {
            if source.is_revoked() {
                return false;
            }
            sender.enqueue(t, output).is_ok()
        };
        #[cfg(target_os = "linux")]
        let queued = if let Some(runtime) = &self.ha {
            ha.as_ref()
                .and_then(|stamp| runtime.with_send(stamp, send))
                .unwrap_or(false)
        } else {
            self.with_policy(policies, policy.revision, send)
                .unwrap_or(false)
        };
        #[cfg(not(target_os = "linux"))]
        let queued = self
            .with_policy(policies, policy.revision, send)
            .unwrap_or(false);
        if queued {
            let key = if existing_reverse { t.reverse() } else { t };
            if parsed.rst || reply {
                state.flows.remove(&key);
            } else if (existing_forward && !reopen) || existing_reverse {
                if let Some(flow) = state.flows.get_mut(&key) {
                    flow.last = now;
                    if existing_reverse {
                        flow.seen_reply = true;
                    }
                    if parsed.fin {
                        flow.fin |= if existing_reverse { 2 } else { 1 };
                    }
                }
            } else {
                // Only reclaim after the replacement passed policy and queued.
                if let Some(old) = retire {
                    state.flows.remove(&old);
                }
                state.flows.insert(
                    t,
                    Flow {
                        policy_revision: policy.revision,
                        ha,
                        from: from_generation,
                        to: to_generation,
                        last: now,
                        fin: 0,
                        seen_reply: false,
                    },
                );
            }
        }
        ConsumeOutcome::Consumed
    }

    /// Recheck queued data after revocation or peer replacement, before encryption.
    pub(super) fn with_forwarded_send<R>(
        &self,
        dest: &Account,
        packet: &Forwarded,
        policies: &Center,
        member: &Option<MemberStamp>,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        if dest.is_revoked()
            || policies.view().broken
            || !self.policy_valid(policies, packet.policy_revision)
            || !self.member_matches_flow(member, &packet.ha)
        {
            return None;
        }
        match &packet.origin {
            ForwardOrigin::Bridge { port, generation } => {
                if self.ha_enabled || packet.ha.is_some() {
                    return None;
                }
                self.bridge_with_send(
                    dest,
                    &packet.bytes,
                    (*port, *generation, packet.policy_revision),
                    policies,
                    action,
                )
            }
            ForwardOrigin::Wireguard {
                source,
                source_ip,
                source_generation,
                target_generation,
            } => {
                if source.is_revoked()
                    || policies
                        .devices
                        .target("wireguard", &dest.id)
                        .as_deref()
                        .is_none_or(|target| target == "deny")
                    || policies
                        .devices
                        .target("wireguard", &source.id)
                        .as_deref()
                        .is_none_or(|target| target == "deny")
                {
                    return None;
                }
                let ip = dest.address.and_then(managed)?;
                let state = self.state.lock();
                let valid =
                    state.online.get(source_ip).is_some_and(|p| {
                        p.generation == *source_generation && !p.account.is_revoked()
                    }) && state.online.get(&ip).is_some_and(|p| {
                        p.generation == *target_generation
                            && p.account.id == dest.id
                            && !p.account.is_revoked()
                    });
                if !valid {
                    return None;
                }
                #[cfg(target_os = "linux")]
                if let Some(ha) = &self.ha {
                    return ha
                        .with_send(packet.ha.as_ref()?, || {
                            if source.is_revoked() || dest.is_revoked() {
                                None
                            } else {
                                Some(action())
                            }
                        })
                        .flatten();
                }
                if self.ha_enabled || packet.ha.is_some() {
                    return None;
                }
                if self.dynamic {
                    policies.with_wireguard_delivery(packet.policy_revision, source, dest, action)
                } else {
                    self.with_policy(policies, packet.policy_revision, || {
                        if source.is_revoked() || dest.is_revoked() {
                            None
                        } else {
                            Some(action())
                        }
                    })
                    .flatten()
                }
            }
        }
    }

    #[cfg(test)]
    pub(super) fn still_allowed(
        &self,
        dest: &Account,
        packet: &Forwarded,
        policies: &Center,
    ) -> bool {
        self.with_forwarded_send(dest, packet, policies, &None, || ())
            .is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etherparse::PacketBuilder;

    const A: [u8; 4] = [10, 77, 0, 2];
    const B: [u8; 4] = [10, 77, 0, 3];

    #[test]
    fn checksum_pads_only_the_final_odd_byte_and_folds_carry() {
        assert_eq!(checksum(&[]), 0xffff);
        assert_eq!(checksum(&[0x12, 0x34]), 0xedcb);
        assert_eq!(checksum(&[0x12, 0x34, 0x56]), 0x97cb);
        assert_eq!(checksum(&[0xff, 0xff, 0, 1]), 0xfffe);
    }

    #[test]
    fn packet_checks() {
        let mut p = Vec::new();
        PacketBuilder::ipv4(A, B, 64)
            .tcp(1234, 7455, 10, 8192)
            .syn()
            .write(&mut p, &[])
            .unwrap();
        let parsed = parse(&p).unwrap();
        assert_eq!(parsed.tuple.src, Ipv4Addr::from(A));
        assert_eq!(parsed.tuple.dst, Ipv4Addr::from(B));
        assert_eq!(parsed.tuple.dport, 7455);
        assert!(parsed.syn);
        assert!(pool(destination(&p).unwrap()));
        let mut udp = Vec::new();
        PacketBuilder::ipv4(A, B, 64)
            .udp(1111, 2222)
            .write(&mut udp, b"data")
            .unwrap();
        assert_eq!(parse(&udp).unwrap().tuple.proto, 17);
        for (index, value) in [(0, 0x46), (3, 0), (6, 0x20), (7, 1), (8, 1), (9, 1)] {
            let mut invalid = p.clone();
            invalid[index] = value;
            assert!(parse(&invalid).is_none());
        }
        p[10] ^= 1;
        assert!(parse(&p[..19]).is_none());
        assert!(parse(&p).is_none());
        assert!(managed(IpAddr::from([10, 77, 0, 1])).is_none());
        assert!(managed(IpAddr::from([10, 77, 0, 254])).is_some());
        assert!(managed(IpAddr::from([10, 31, 0, 2])).is_none());
        let mut mapped = vec![0u8; 40];
        mapped[0] = 0x60;
        mapped[34..36].copy_from_slice(&[0xff, 0xff]);
        mapped[36..40].copy_from_slice(&B);
        assert!(reserved_destination(&mapped));
        assert!(parse(&mapped).is_none());
        mapped[36] = 8;
        assert!(!reserved_destination(&mapped));
    }

    #[test]
    fn unreserved_default_disabled_preserves_ordinary_path() {
        use bifrost_policy::policy::devices::Endpoint;
        let dir = tempfile::tempdir().unwrap();
        let id = "00000000-0000-0000-0000-000000000001";
        let row = serde_json::json!({"protocol":"wireguard","name":"fixture","target":"auto","enabled":true,"secret":"test","feed_secret":null,"address":Ipv4Addr::from(A).to_string()});
        std::fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(&serde_json::json!({"revision":1,"rows":{(id):row}})).unwrap(),
        )
        .unwrap();
        let center = Center::open(dir.path());
        let network = Network::production(None, None).unwrap();
        network.initialize(&center).unwrap();
        center.devices.attach(
            "wireguard",
            51820,
            Endpoint::Wireguard {
                public_key: "test".into(),
                reserved: vec![],
                private_network: true,
            },
            vec![],
        );
        assert!(!center.devices.private_network_reserved());
        let a = center
            .devices
            .accounts("wireguard")
            .into_iter()
            .find(|a| a.id == id)
            .unwrap();
        let mut packet = Vec::new();
        PacketBuilder::ipv4(A, B, 64)
            .udp(1234, 7455)
            .write(&mut packet, b"ordinary")
            .unwrap();
        assert!(!network.consume(&a, &packet, &center));
        // Runtime capability alone is not permission to reserve midflight.
        let policy = network.snapshot(&center);
        let mut proposed = policy.spec();
        proposed.enabled = true;
        assert!(center
            .set_private_network_policy(policy.revision, proposed)
            .is_err());
        assert!(!center.devices.private_network_reserved());
    }

    #[test]
    fn service_dns_only_lists_current_explicit_port_authorizations() {
        use bifrost_policy::policy::devices::{Endpoint, PrivateServiceTransport};
        use hickory_resolver::proto::{
            op::{Message, ResponseCode},
            rr::RData,
        };
        const A_ID: &str = "00000000-0000-0000-0000-000000000001";
        const B_ID: &str = "00000000-0000-0000-0000-000000000002";
        let dir = tempfile::tempdir().unwrap();
        let row = |ip: [u8; 4]| serde_json::json!({"protocol":"wireguard","name":"fixture","target":"auto","enabled":true,"secret":"test","feed_secret":null,"address":Ipv4Addr::from(ip).to_string()});
        std::fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(
                &serde_json::json!({"revision":1,"rows":{(A_ID):row(A),(B_ID):row(B)}}),
            )
            .unwrap(),
        )
        .unwrap();
        let center = Center::open(dir.path());
        let acl = serde_json::json!({"rules":[{"from":A_ID,"to":B_ID,"tcp":[7455]}]}).to_string();
        let network = Network::production(Some(&acl), None).unwrap();
        network.initialize(&center).unwrap();
        center.devices.attach(
            "wireguard",
            51820,
            Endpoint::Wireguard {
                public_key: "test".into(),
                reserved: vec![],
                private_network: true,
            },
            vec![],
        );
        let accounts = center.devices.accounts("wireguard");
        let a = accounts.iter().find(|a| a.id == A_ID).unwrap();
        let b = accounts.iter().find(|a| a.id == B_ID).unwrap();
        let make_query = |name: &str, typ: u8, src: [u8; 4]| {
            let mut query = vec![0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
            for label in name.split('.') {
                query.push(label.len() as u8);
                query.extend_from_slice(label.as_bytes());
            }
            query.extend_from_slice(&[0, 0, typ, 0, 1]);
            let mut packet = Vec::new();
            PacketBuilder::ipv4(src, [10, 77, 0, 1], 64)
                .udp(1234, 53)
                .write(&mut packet, &query)
                .unwrap();
            packet
        };
        let query = make_query("_sill._tcp.services.bifrost.internal", 33, A);
        let resolve = |source: &Account, packet: &[u8]| {
            let mut reply = None;
            assert!(
                network.service_dns_reply(source, packet, &center, |packet| {
                    reply = Some(Message::from_vec(&packet[28..]).unwrap());
                })
            );
            reply
        };
        let unknown = resolve(a, &query).unwrap();
        assert_eq!(unknown.metadata.response_code, ResponseCode::NXDomain);
        center
            .approve_private_service(
                B_ID.into(),
                "sill".into(),
                PrivateServiceTransport::Tcp,
                443,
                60,
            )
            .unwrap();
        assert_eq!(
            resolve(a, &query).unwrap().to_vec().unwrap(),
            unknown.to_vec().unwrap()
        );
        center
            .approve_private_service(
                B_ID.into(),
                "sill".into(),
                PrivateServiceTransport::Tcp,
                7455,
                60,
            )
            .unwrap();
        center
            .approve_private_service(
                B_ID.into(),
                "sill".into(),
                PrivateServiceTransport::Udp,
                7455,
                60,
            )
            .unwrap();
        let answer = resolve(a, &query).unwrap();
        assert_eq!(answer.answers.len(), 1);
        assert!(matches!(&answer.answers[0].data,RData::SRV(srv) if srv.port==7455));
        let ty = "_sill._tcp.services.bifrost.internal";
        let ptr = make_query(ty, 12, A);
        let answer = resolve(a, &ptr).unwrap();
        let instance = format!("device-{B_ID}.{ty}");
        assert!(
            matches!(&answer.answers[0].data,RData::PTR(value) if value.0.to_ascii()==format!("{instance}."))
        );
        let srv = make_query(&instance, 33, A);
        let txt = make_query(&instance, 16, A);
        assert!(
            matches!(&resolve(a,&srv).unwrap().answers[0].data,RData::SRV(value) if value.port==7455)
        );
        assert!(matches!(
            &resolve(a, &txt).unwrap().answers[0].data,
            RData::TXT(_)
        ));
        assert_eq!(
            resolve(a, &make_query(&format!("device-{A_ID}.{ty}"), 33, A))
                .unwrap()
                .metadata
                .response_code,
            ResponseCode::NXDomain
        );
        assert_eq!(
            resolve(
                a,
                &make_query("_sill._udp.services.bifrost.internal", 12, A)
            )
            .unwrap()
            .metadata
            .response_code,
            ResponseCode::NXDomain
        );
        let wrong = make_query("_sill._udp.services.bifrost.internal", 33, A);
        assert_eq!(
            resolve(a, &wrong).unwrap().metadata.response_code,
            ResponseCode::NXDomain
        );
        assert!(resolve(b, &query).is_none());
        let self_query = make_query("_sill._tcp.services.bifrost.internal", 33, B);
        assert_eq!(
            resolve(b, &self_query).unwrap().metadata.response_code,
            ResponseCode::NXDomain
        );
        let policy = network.snapshot(&center);
        let bridge = network
            .private_dns_payload(A_ID, &query[28..], &center, policy.revision)
            .unwrap();
        assert_eq!(
            Message::from_vec(&bridge).unwrap().metadata.response_code,
            ResponseCode::NXDomain
        );
        let ordinary = make_query(&format!("device-{B_ID}.bifrost.internal"), 1, A);
        assert!(
            !network.service_dns_reply(a, &ordinary, &center, |_| panic!(
                "ordinary A misclassified"
            ))
        );
        assert!(network.dns_reply(a, &ordinary, &center).is_some());
        let mut deny = policy.spec();
        deny.rules.clear();
        center
            .set_private_network_policy(policy.revision, deny)
            .unwrap();
        assert_eq!(
            resolve(a, &query).unwrap().to_vec().unwrap(),
            unknown.to_vec().unwrap()
        );
        for q in [&ptr, &srv, &txt] {
            assert_eq!(
                resolve(a, q).unwrap().metadata.response_code,
                ResponseCode::NXDomain
            );
        }
        let mut bad_ip = query.clone();
        bad_ip[10] ^= 0xff;
        assert!(!network.service_dns_reply(a, &bad_ip, &center, |_| panic!("invalid ipv4")));
        let mut response_packet = Vec::new();
        let mut qr_payload = query[28..].to_vec();
        qr_payload[2] |= 0x80;
        PacketBuilder::ipv4(A, [10, 77, 0, 1], 64)
            .udp(1234, 53)
            .write(&mut response_packet, &qr_payload)
            .unwrap();
        assert!(
            !network.service_dns_reply(a, &response_packet, &center, |_| panic!("dns response"))
        );
        for ignored in [
            make_query("_sill._tcp.example.com", 33, A),
            make_query(ty, 16, A),
            make_query(&instance, 12, A),
            make_query("plain.services.bifrost.internal", 33, A),
            make_query("_sill._sctp.services.bifrost.internal", 33, A),
        ] {
            assert!(
                !network.service_dns_reply(a, &ignored, &center, |_| panic!("non-directory srv"))
            );
        }
        {
            let mut state = network.state.lock();
            state
                .dns_limits
                .insert(A_ID.to_owned(), (Instant::now(), network.dns_rate));
        }
        assert!(resolve(a, &query).is_none());
        assert!(network.dns_reply(a, &ordinary, &center).is_none());
        {
            let mut state = network.state.lock();
            state.dns_limits.clear();
            let now = Instant::now();
            for i in 0..1024 {
                state.dns_limits.insert(format!("peer-{i}"), (now, 1));
            }
        }
        assert!(!network.take_dns_budget("overflow-peer"));
        network.state.lock().dns_limits.clear();
        center.devices.detach("wireguard");
        assert!(resolve(a, &query).is_none());
    }

    #[tokio::test]
    async fn hot_policy_revision_fences_wg_queues_reverse_and_dns() {
        use bifrost_policy::policy::devices::Endpoint;
        const A_ID: &str = "00000000-0000-0000-0000-000000000001";
        const B_ID: &str = "00000000-0000-0000-0000-000000000002";
        let dir = tempfile::tempdir().unwrap();
        let row = |ip: [u8; 4]| serde_json::json!({"protocol":"wireguard","name":"fixture","target":"auto","enabled":true,"secret":"test","feed_secret":null,"address":Ipv4Addr::from(ip).to_string()});
        std::fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(
                &serde_json::json!({"revision":1,"rows":{(A_ID):row(A),(B_ID):row(B)}}),
            )
            .unwrap(),
        )
        .unwrap();
        let center = Center::open(dir.path());
        let acl = serde_json::json!({"rules":[{"from":A_ID,"to":B_ID,"udp":[7455]}]}).to_string();
        let network = Network::production(Some(&acl), None).unwrap();
        network.initialize(&center).unwrap();
        center.devices.attach(
            "wireguard",
            51820,
            Endpoint::Wireguard {
                public_key: "test".into(),
                reserved: vec![],
                private_network: true,
            },
            vec![],
        );
        let accounts = center.devices.accounts("wireguard");
        let a = accounts.iter().find(|a| a.id == A_ID).unwrap();
        let b = accounts.iter().find(|a| a.id == B_ID).unwrap();
        let (_ar, mut a_rx) = network.register(a).unwrap();
        let (_br, mut b_rx) = network.register(b).unwrap();
        let mut packet = Vec::new();
        PacketBuilder::ipv4(A, B, 64)
            .udp(1234, 7455)
            .write(&mut packet, b"old")
            .unwrap();
        let mut reverse = Vec::new();
        PacketBuilder::ipv4(B, A, 64)
            .udp(7455, 1234)
            .write(&mut reverse, b"reply")
            .unwrap();
        let policy = network.snapshot(&center);
        let spec = policy.spec();
        // Actual wire DNS query to the permitted canonical destination.
        let domain = format!("device-{B_ID}.bifrost.internal");
        let mut query = vec![0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for label in domain.split('.') {
            query.push(label.len() as u8);
            query.extend_from_slice(label.as_bytes());
        }
        query.extend_from_slice(&[0, 0, 1, 0, 1]);
        let response = network
            .private_dns_payload(A_ID, &query, &center, policy.revision)
            .unwrap();
        assert_eq!(&response[6..8], &[0, 1]);
        assert!(network.consume(a, &packet, &center));
        let queued = b_rx.try_recv().unwrap();
        assert_eq!(queued.policy_revision, policy.revision);
        assert!(network.still_allowed(b, &queued, &center));
        assert!(network
            .with_dns_reply(&center, policy.revision, &None, a, || ())
            .is_some());
        // Existing reservation is retained even after disabling; no ordinary
        // proxy fallback, no reverse state or queued reply resurrection.
        let mut disabled = spec.clone();
        disabled.enabled = false;
        let disabled = center
            .set_private_network_policy(policy.revision, disabled)
            .unwrap();
        assert!(!network.still_allowed(b, &queued, &center));
        assert!(network
            .private_dns_payload(A_ID, &query, &center, policy.revision)
            .is_none());

        assert!(network
            .with_dns_reply(&center, policy.revision, &None, a, || panic!(
                "stale DNS response"
            ))
            .is_none());
        assert!(network.consume(a, &packet, &center));
        assert!(b_rx.try_recv().is_err());
        assert!(center.devices.private_network_reserved());
        let current = center
            .set_private_network_policy(disabled.revision, spec)
            .unwrap();
        assert!(current.revision > policy.revision);
        assert!(network.consume(b, &reverse, &center));
        assert!(a_rx.try_recv().is_err());
        assert!(!network.still_allowed(b, &queued, &center));
        assert!(network.consume(a, &packet, &center));
        let fresh = b_rx.try_recv().unwrap();
        assert_eq!(fresh.policy_revision, current.revision);
        assert!(network.still_allowed(b, &fresh, &center));
        assert!(network.consume(b, &reverse, &center));
        assert!(a_rx.try_recv().is_ok());
        assert!(network
            .with_dns_reply(&center, current.revision, &None, a, || ())
            .is_some());
        // Exact revision watch cancels transports already blocked on I/O.
        tokio::time::timeout(
            Duration::from_millis(100),
            network.policy_revoked(&center, policy.revision),
        )
        .await
        .unwrap();
    }

    #[test]
    fn registered_identity_and_queue_lifetime() {
        use bifrost_policy::policy::{devices::Endpoint, Center};
        let dir = tempfile::tempdir().unwrap();
        let a_id = "00000000-0000-0000-0000-000000000001";
        let b_id = "00000000-0000-0000-0000-000000000002";
        let row = |address: [u8; 4]| {
            serde_json::json!({
                "protocol":"wireguard", "name":"test", "target":"auto", "enabled":true,
                "secret":"test", "feed_secret":null, "address":Ipv4Addr::from(address).to_string()
            })
        };
        let rows = HashMap::from([(a_id, row(A)), (b_id, row(B))]);
        std::fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(&serde_json::json!({"revision":1,"rows":rows})).unwrap(),
        )
        .unwrap();
        let center = Center::open(dir.path());
        center.devices.attach(
            "wireguard",
            51820,
            Endpoint::Wireguard {
                public_key: "test".into(),
                reserved: vec![],
                private_network: true,
            },
            vec![],
        );
        let accounts = center.devices.accounts("wireguard");
        let a = &accounts[0];
        let b = &accounts[1];
        let network = Network::new(
            &serde_json::json!({"rules":[{"from":a_id,"to":b_id,"udp":[7455]}]}).to_string(),
        )
        .unwrap();
        let (ar, _a_rx) = network.register(a).unwrap();
        let (br, mut b_rx) = network.register(b).unwrap();
        assert!(network.register(a).is_none());
        let mut packet = Vec::new();
        PacketBuilder::ipv4(A, B, 64)
            .udp(1234, 7455)
            .write(&mut packet, b"mesh")
            .unwrap();
        assert!(network.consume(a, &packet, &center));
        let queued = b_rx.try_recv().unwrap();
        assert!(network.still_allowed(b, &queued, &center));
        assert_eq!(queued.bytes[8], 63);
        assert_eq!(checksum(&queued.bytes[..20]), 0);
        drop(ar);
        assert!(!network.still_allowed(b, &queued, &center));
        let (ar, _a_rx) = network.register(a).unwrap();
        assert!(!network.still_allowed(b, &queued, &center));
        assert!(network.consume(b, &packet, &center));
        assert!(b_rx.try_recv().is_err());
        drop(br);
        assert!(network.consume(a, &packet, &center)); // offline, never proxy
        let (_br, mut b_rx) = network.register(b).unwrap();
        assert!(network.consume(a, &packet, &center));
        assert!(b_rx.try_recv().is_ok());
        // Fill a stalled destination without consuming extra flow slots.
        // The last datagram must be dropped, then delivery must resume.
        for seq in 0u32..=2048 {
            let mut burst = Vec::new();
            PacketBuilder::ipv4(A, B, 64)
                .udp(1234, 7455)
                .write(&mut burst, &seq.to_be_bytes())
                .unwrap();
            assert!(network.consume(a, &burst, &center));
        }
        assert_eq!(b_rx.len(), 2048);
        for seq in 0u32..2048 {
            let queued = b_rx.try_recv().unwrap();
            assert_eq!(&queued.bytes[28..], &seq.to_be_bytes());
        }
        assert!(b_rx.is_empty());
        // Saturate the per-account flow allowance without retaining queue data.
        for port in 40000..40000 + MAX_FLOWS_PER_PEER as u16 - 1 {
            let mut packet = Vec::new();
            PacketBuilder::ipv4(A, B, 64)
                .udp(port, 7455)
                .write(&mut packet, b"x")
                .unwrap();
            assert!(network.consume(a, &packet, &center));
            assert!(b_rx.try_recv().is_ok());
        }
        let mut extra = Vec::new();
        PacketBuilder::ipv4(A, B, 64)
            .udp(49999, 7455)
            .write(&mut extra, b"x")
            .unwrap();
        let limit = a.wireguard_status().data_plane["peer_limit"]
            .as_u64()
            .unwrap();
        assert!(network.consume(a, &extra, &center));
        assert!(b_rx.try_recv().is_err());
        assert_eq!(a.wireguard_status().data_plane["peer_limit"], limit + 1);
        for flow in network.state.lock().flows.values_mut() {
            flow.last = Instant::now() - Duration::from_secs(61);
        }
        assert!(network.consume(a, &extra, &center));
        assert!(b_rx.try_recv().is_ok());
        let deny = Network::new(r#"{"rules":[]}"#).unwrap();
        let (_da, _a_rx) = deny.register(a).unwrap();
        let (_db, mut deny_rx) = deny.register(b).unwrap();
        assert!(deny.consume(a, &packet, &center));
        assert!(deny_rx.try_recv().is_err());
        packet[16] = 8;
        assert!(!network.consume(a, &packet, &center));
        drop(ar);
    }

    #[test]
    fn private_dns_associations_are_bounded_and_release_on_last_permit() {
        let network = Network::new(
            r#"{"rules":[],"dns_max_associations":2,"dns_max_associations_per_device":1}"#,
        )
        .unwrap();
        let a = network.open_dns_association("device-a").unwrap();
        assert!(network.open_dns_association("device-a").is_none());
        let a_permit = a.clone();
        drop(a);
        assert!(network.open_dns_association("device-a").is_none());
        let b = network.open_dns_association("device-b").unwrap();
        assert!(network.open_dns_association("device-c").is_none());
        drop(a_permit);
        assert!(network.open_dns_association("device-a").is_some());
        drop(b);
        assert_eq!(network.state.lock().dns_associations_total, 0);
        for json in [
            r#"{"rules":[],"dns_max_associations":0}"#,
            r#"{"rules":[],"dns_max_associations":513}"#,
            r#"{"rules":[],"dns_max_associations_per_device":0}"#,
            r#"{"rules":[],"dns_max_associations_per_device":65}"#,
            r#"{"rules":[],"dns_max_associations":1,"dns_max_associations_per_device":2}"#,
        ] {
            assert!(Network::new(json).is_err());
        }
    }

    #[test]
    fn strict_config() {
        assert!(Network::new(r#"{"rules":[]}"#).is_ok());
        assert!(Network::new(r#"{"rules":[],"allow_all":true}"#).is_err());
        assert!(Network::new(r#"{"rules":[{"from":"*", "to":"*", "tcp":[7455]}]}"#).is_err());
        assert!(Network::new(r#"{"rules":[{"from":"00000000-0000-0000-0000-000000000001", "to":"00000000-0000-0000-0000-000000000002", "tcp":[0]}]}"#).is_err());
    }
}
