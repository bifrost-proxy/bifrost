//! Opt-in, IPv4-only device network. Never send private destinations into the
//! internet proxy; authorization is tied to managed account identities, not IPs.
// The fence is exercised independently until a real shared authority is
// connected to the runtime. Single-gateway operation does not claim HA.
#[cfg(any(test, target_os = "linux"))]
mod authority;
mod bridge_registry;
#[cfg(any(test, target_os = "linux"))]
mod etcd;
#[cfg(target_os = "linux")]
mod ha_config;
#[cfg(target_os = "linux")]
mod ha_runtime;
use bifrost_admin::policy::{devices::Account, Center};
pub(crate) use bridge_registry::{BridgeProtocol, BridgeRegistration};
use parking_lot::Mutex;
use serde::Deserialize;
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
const QUEUE: usize = 128;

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

fn checksum(bytes: &[u8]) -> u16 {
    let mut sum = bytes
        .chunks_exact(2)
        .map(|c| u32::from(u16::from_be_bytes([c[0], c[1]])))
        .sum::<u32>();
    while sum > 0xffff {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

struct Online {
    generation: u64,
    account: Account,
    sender: mpsc::Sender<Forwarded>,
}

#[cfg(target_os = "linux")]
type HaStamp = authority::FenceStamp;
#[cfg(not(target_os = "linux"))]
type HaStamp = ();
#[cfg(target_os = "linux")]
pub(super) type MemberStamp = authority::MemberStamp;
#[cfg(not(target_os = "linux"))]
pub(super) type MemberStamp = ();

struct Flow {
    ha: Option<HaStamp>,
    from: u64,
    to: u64,
    last: Instant,
    fin: u8,
}
impl Flow {
    fn live(&self, tuple: Tuple, now: Instant) -> bool {
        now.duration_since(self.last)
            < if self.fin == 3 {
                Duration::from_secs(30)
            } else {
                tuple.idle()
            }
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
        source: Account,
        source_ip: Ipv4Addr,
        source_generation: u64,
        target_generation: u64,
    },
    Bridge {
        port: u16,
        generation: u64,
    },
}

pub(super) struct Forwarded {
    ha: Option<HaStamp>,
    pub(super) bytes: Vec<u8>,
    origin: ForwardOrigin,
}

pub(crate) struct Network {
    #[cfg(target_os = "linux")]
    ha: Option<ha_runtime::HaNetwork>,
    ha_enabled: bool,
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

pub(super) struct Registration {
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
    pub(super) fn new(json: &str) -> io::Result<Arc<Self>> {
        Self::configured(json, None)
    }
    pub(super) fn configured(json: &str, ha_json: Option<&str>) -> io::Result<Arc<Self>> {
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
            rules: config.rules,
            dns_rate: config.dns_queries_per_second,
            dns_max_associations: config.dns_max_associations,
            dns_max_associations_per_device: config.dns_max_associations_per_device,
            state: Mutex::default(),
        }))
    }

    pub(super) fn open_dns_association(
        self: &Arc<Self>,
        canonical_id: &str,
    ) -> Option<Arc<DnsLease>> {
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
    pub(super) fn register(
        self: &Arc<Self>,
        account: &Account,
    ) -> Option<(Registration, mpsc::Receiver<Forwarded>)> {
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
        let (sender, receiver) = mpsc::channel(QUEUE);
        state.online.insert(
            ip,
            Online {
                generation,
                account: account.clone(),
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

    /// The reserved gateway address offers a non-recursive, ACL-filtered
    /// private DNS service over an already authenticated WireGuard session.
    /// Unrecognized or unauthorized names never reach public DNS.
    pub(super) fn dns_reply(
        &self,
        source: &Account,
        packet: &[u8],
        policies: &Center,
    ) -> Option<Vec<u8>> {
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
        let payload = self.private_dns_payload(&source.id, &packet[28..], policies)?;
        if source.is_revoked() {
            return None;
        }
        let mut bytes = Vec::new();
        etherparse::PacketBuilder::ipv4(t.dst.octets(), t.src.octets(), 64)
            .udp(t.dport, t.sport)
            .write(&mut bytes, &payload)
            .ok()?;
        Some(bytes)
    }

    /// Caller must have already authenticated and validated the canonical
    /// identity. DNS visibility never grants a destination port.
    pub(super) fn private_dns_payload(
        &self,
        canonical_id: &str,
        query_bytes: &[u8],
        policies: &Center,
    ) -> Option<Vec<u8>> {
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
        {
            let now = Instant::now();
            let mut state = self.state.lock();
            if !state.dns_limits.contains_key(canonical_id) {
                state.dns_limits.retain(|_, (last, _)| {
                    now.saturating_duration_since(*last) < Duration::from_secs(60)
                });
                if state.dns_limits.len() >= 1024 {
                    return None;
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
                return None;
            }
            limit.1 += 1;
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
            .filter(|(id, _)| {
                id == canonical_id
                    || self
                        .rules
                        .iter()
                        .any(|rule| rule.from == canonical_id && rule.to == *id)
            });
        let mut response = Message::response(request.metadata.id, request.metadata.op_code);
        response.metadata.authoritative = true;
        response.metadata.recursion_desired = request.metadata.recursion_desired;
        response.queries = request.queries.clone();
        if query.query_class() != DNSClass::IN {
            response.metadata.response_code = ResponseCode::Refused;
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
        Some(payload)
    }

    /// Return true for *all* private destinations, including denied, offline,
    /// or malformed packets. Never fall through to the regular proxy.
    #[cfg(test)]
    pub(super) fn consume(&self, source: &Account, packet: &[u8], policies: &Center) -> bool {
        self.consume_member(source, packet, policies, &None)
    }
    pub(super) fn consume_member(
        &self,
        source: &Account,
        packet: &[u8],
        policies: &Center,
        member: &Option<MemberStamp>,
    ) -> bool {
        if !reserved_destination(packet) {
            return false;
        }
        if policies.view().broken {
            return true;
        }
        let Some(parsed) = parse(packet) else {
            return true;
        };
        let t = parsed.tuple;
        if source.is_revoked() || source.address != Some(t.src.into()) || t.src == t.dst {
            return true;
        }
        if t.dst == bridge_registry::GATEWAY {
            // The gateway IP is a terminal private namespace, not an ordinary
            // proxy target. DNS replies are handled separately before consume.
            if self.private_bridge_enabled() {
                self.bridge_response(source, packet, &parsed, policies);
            }
            return true;
        }
        let now = Instant::now();
        let mut state = self.state.lock();
        let (Some(from), Some(to)) = (state.online.get(&t.src), state.online.get(&t.dst)) else {
            return true;
        };
        if from.account.id != source.id || from.account.is_revoked() || to.account.is_revoked() {
            return true;
        }
        let from_generation = from.generation;
        let to_generation = to.generation;
        let dest_id = to.account.id.clone();
        if policies
            .devices
            .target("wireguard", &source.id)
            .as_deref()
            .is_none_or(|target| target == "deny")
            || policies
                .devices
                .target("wireguard", &dest_id)
                .as_deref()
                .is_none_or(|target| target == "deny")
        {
            return true;
        }
        let sender = to.sender.clone();
        let permitted = self.rules.iter().any(|r| {
            r.from == source.id
                && r.to == dest_id
                && (if t.proto == 6 { &r.tcp } else { &r.udp }).contains(&t.dport)
        });
        let valid =
            |f: &Flow, a, b| f.from == a && f.to == b && f.live(t, now) && self.valid_ha(&f.ha);
        let existing_forward = state
            .flows
            .get(&t)
            .is_some_and(|f| valid(f, from_generation, to_generation));
        let existing_reverse = state
            .flows
            .get(&t.reverse())
            .is_some_and(|f| valid(f, to_generation, from_generation));
        // A new TCP association can only start with an authorized SYN.
        if !existing_forward && !existing_reverse && !(permitted && (t.proto == 17 || parsed.syn)) {
            return true;
        }
        if existing_reverse && parsed.syn && !permitted {
            return true;
        }
        if !existing_forward && !existing_reverse {
            state
                .flows
                .retain(|key, flow| flow.live(*key, now) && self.valid_ha(&flow.ha));
            if state.flows.len() >= MAX_FLOWS
                || state
                    .flows
                    .values()
                    .filter(|flow| flow.from == from_generation)
                    .count()
                    >= MAX_FLOWS_PER_PEER
            {
                return true;
            }
        }
        if source.is_revoked() {
            return true;
        }
        // Reverse traffic retains the initiating stamp; it must never mint
        // authority again on lease reacquisition or epoch change.
        let ha = if existing_reverse {
            state.flows.get(&t.reverse()).map(|f| f.ha)
        } else if existing_forward {
            state.flows.get(&t).map(|f| f.ha)
        } else {
            self.mint_flow(&source.id, t.src, &dest_id, t.dst)
        };
        let Some(ha) = ha else {
            return true;
        };
        if !self.member_matches_flow(member, &ha) {
            return true;
        }
        let mut bytes = packet.to_vec();
        bytes[8] -= 1;
        bytes[10] = 0;
        bytes[11] = 0;
        let sum = checksum(&bytes[..20]);
        bytes[10..12].copy_from_slice(&sum.to_be_bytes());
        let output = Forwarded {
            ha,
            bytes,
            origin: ForwardOrigin::Wireguard {
                source: source.clone(),
                source_ip: t.src,
                source_generation: from_generation,
                target_generation: to_generation,
            },
        };
        let send = || sender.try_send(output).is_ok();
        #[cfg(target_os = "linux")]
        let queued = if let Some(runtime) = &self.ha {
            ha.as_ref()
                .and_then(|stamp| runtime.with_send(stamp, send))
                .unwrap_or(false)
        } else {
            send()
        };
        #[cfg(not(target_os = "linux"))]
        let queued = send();
        if queued {
            let key = if existing_reverse { t.reverse() } else { t };
            if parsed.rst {
                state.flows.remove(&key);
            } else if existing_forward || existing_reverse {
                if let Some(flow) = state.flows.get_mut(&key) {
                    flow.last = now;
                    if parsed.fin {
                        flow.fin |= if existing_reverse { 2 } else { 1 };
                    }
                }
            } else {
                state.flows.insert(
                    t,
                    Flow {
                        ha,
                        from: from_generation,
                        to: to_generation,
                        last: now,
                        fin: 0,
                    },
                );
            }
        }
        true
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
            || !self.member_matches_flow(member, &packet.ha)
        {
            return None;
        }
        match &packet.origin {
            ForwardOrigin::Bridge { port, generation } => (!self.ha_enabled
                && packet.ha.is_none()
                && self.bridge_still_allowed(dest, &packet.bytes, *port, *generation, policies))
            .then(action),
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
                let Some(ip) = dest.address.and_then(managed) else {
                    return None;
                };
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
                Some(action())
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
    fn registered_identity_and_queue_lifetime() {
        use bifrost_admin::policy::{devices::Endpoint, Center};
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
        assert!(network.consume(a, &extra, &center));
        assert!(b_rx.try_recv().is_err());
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
