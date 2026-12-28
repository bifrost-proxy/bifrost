//! DNS packets are sent through BoringTun itself. No host DNS configuration or fallback.
use super::*;
use hickory_proto::{
    op::{Message, MessageType, OpCode, Query, ResponseCode},
    rr::{Name, RData, RecordType},
};
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Service {
    pub kind: String,
    pub ip: Ipv4Addr,
    pub port: u16,
}

// At most 42 initial questions (8 types with 4 addresses each, label,
// peer list). Reserve the single peer query's retries independently.
const MAX_RETRIES: u8 = 3;
const LOOKUP_RETRY_BUDGET: u8 = 20;

struct Pending {
    sent_at: Instant,
    packet: Vec<u8>,
    retry_at: Instant,
    retries: u8,
    query: Query,
    kind: String,
    port: Option<u16>,
}
// A versioned, authenticated gateway response. Entries are final octets
// within the fixed managed /24, never arbitrary addresses or routes.
#[derive(Clone, Default)]
pub struct Peers {
    pub full: BTreeSet<Ipv4Addr>,
    pub scoped: BTreeSet<Ipv4Addr>,
    expires: Option<Instant>,
}
impl Peers {
    pub(crate) fn decode(
        txt: &hickory_proto::rr::rdata::TXT,
        own: Ipv4Addr,
        ttl: u32,
        sent_at: Instant,
    ) -> Option<Self> {
        let [version, full, scoped] = txt.txt_data.as_ref() else {
            return None;
        };
        if &**version != b"BF1" || !(1..=8).contains(&ttl) || full.len() + scoped.len() > 252 {
            return None;
        }
        let mut peers = Self {
            expires: Some(sent_at + Duration::from_secs(ttl.into())),
            ..Self::default()
        };
        for (list, ids) in [(&mut peers.full, full), (&mut peers.scoped, scoped)] {
            for &id in ids.iter() {
                let ip = Ipv4Addr::new(10, 77, 0, id);
                if !device(ip) || ip == own || !list.insert(ip) {
                    return None;
                }
            }
        }
        peers.full.is_disjoint(&peers.scoped).then_some(peers)
    }
    pub fn current(&self, now: Instant) -> bool {
        self.expires.is_some_and(|until| now < until)
    }
}

pub struct Directory {
    pub peers: Peers,
    own: Ipv4Addr,
    source: u16,
    pending: HashMap<u16, Pending>,
    service_retries_left: u8,
    pub services: BTreeSet<Service>,
    pub resolved: BTreeSet<Ipv4Addr>,
    pub responded: bool,
}

pub fn valid_label(label: &str) -> bool {
    (1..=32).contains(&label.len())
        && label.as_bytes()[0].is_ascii_lowercase()
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
pub fn validate_type(s: &str) -> Result<String, String> {
    if s.split_once(':')
        .is_some_and(|(label, t)| valid_label(label) && matches!(t, "tcp" | "udp"))
    {
        Ok(s.into())
    } else {
        Err("Expected a service type such as http:tcp".into())
    }
}
impl Directory {
    pub fn new(own: Ipv4Addr) -> Self {
        Self {
            own,
            peers: Peers::default(),
            source: 49152 + (rand::random::<u16>() % 16384),
            pending: HashMap::new(),
            service_retries_left: LOOKUP_RETRY_BUDGET - MAX_RETRIES,
            services: BTreeSet::new(),
            resolved: BTreeSet::new(),
            responded: false,
        }
    }
    fn ask(
        &mut self,
        kind: &str,
        name: Name,
        record: RecordType,
        port: Option<u16>,
    ) -> io::Result<Vec<u8>> {
        let mut message = Message::query();
        let query = Query::query(name, record);
        message.add_query(query.clone());
        let mut id = rand::random();
        while self.pending.contains_key(&id) {
            id = rand::random()
        }
        message.metadata.id = id;
        let payload = message.to_vec().map_err(io::Error::other)?;
        let mut bytes = vec![];
        etherparse::PacketBuilder::ipv4(self.own.octets(), DNS.octets(), 64)
            .udp(self.source, 53)
            .write(&mut bytes, &payload)
            .map_err(io::Error::other)?;
        let sent_at = Instant::now();
        self.pending.insert(
            id,
            Pending {
                sent_at,
                packet: bytes.clone(),
                retry_at: sent_at + Duration::from_millis(500),
                retries: 0,
                query,
                kind: kind.to_string(),
                port,
            },
        );
        Ok(bytes)
    }
    pub fn start(&mut self, options: &Options) -> io::Result<Vec<Vec<u8>>> {
        let mut packets = vec![];
        for service in &options.service {
            let (label, proto) = service
                .split_once(':')
                .ok_or_else(|| invalid("Invalid type"))?;
            let name = Name::from_ascii(format!("_{label}._{proto}.services.bifrost.internal."))
                .map_err(io::Error::other)?;
            packets.push(self.ask(service, name, RecordType::SRV, None)?);
        }
        if let Some(label) = &options.resolve {
            let name =
                Name::from_ascii(format!("{label}.bifrost.internal.")).map_err(io::Error::other)?;
            packets.push(self.ask("", name, RecordType::A, None)?);
        }
        packets.push(self.ask(
            "",
            Name::from_ascii("_peers.bifrost.internal.").map_err(io::Error::other)?,
            RecordType::TXT,
            None,
        )?);
        Ok(packets)
    }
    // Resend only unanswered questions within this lookup. A new round
    // drops all pending IDs and the first accepted reply consumes its ID.
    pub fn retry(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut packets = Vec::new();
        for pending in self.pending.values_mut() {
            if pending.retries < MAX_RETRIES && now >= pending.retry_at {
                if pending.query.query_type() != RecordType::TXT {
                    if self.service_retries_left == 0 {
                        continue;
                    }
                    self.service_retries_left -= 1;
                }
                packets.push(pending.packet.clone());
                pending.retries += 1;
                pending.retry_at =
                    now + Duration::from_millis(500 * (1 + u64::from(pending.retries)));
            }
        }
        packets
    }

    pub fn done(&self) -> bool {
        self.responded && self.pending.is_empty()
    }
    pub fn owns(&self, flow: &packets::Flow) -> bool {
        flow.peer == DNS && flow.local == self.source
    }
    pub fn answer(&mut self, data: &[u8]) -> io::Result<Vec<Vec<u8>>> {
        let mut requests = vec![];
        let Ok(r) = Message::from_vec(data) else {
            return Ok(requests);
        };
        let id = r.metadata.id;
        if r.metadata.message_type != MessageType::Response
            || r.metadata.op_code != OpCode::Query
            || r.metadata.truncation
            || !matches!(
                r.metadata.response_code,
                ResponseCode::NoError | ResponseCode::NXDomain
            )
            || !self
                .pending
                .get(&id)
                .is_some_and(|p| r.queries == [p.query.clone()])
        {
            return Ok(requests);
        }
        let Some(p) = self.pending.remove(&id) else {
            return Ok(requests);
        };
        self.responded = true;
        if p.query.query_type() == RecordType::TXT {
            self.peers = Peers::default();
            if r.metadata.authoritative && r.metadata.response_code == ResponseCode::NoError {
                if let [a] = r.answers.as_slice() {
                    if a.name == *p.query.name() && a.dns_class == p.query.query_class() {
                        if let RData::TXT(data) = &a.data {
                            self.peers =
                                Peers::decode(data, self.own, a.ttl, p.sent_at).unwrap_or_default();
                        }
                    }
                }
            }
            return Ok(requests);
        }
        if r.metadata.response_code == ResponseCode::NXDomain {
            return Ok(requests);
        }
        for a in r
            .answers
            .iter()
            .take(4)
            .filter(|a| a.name == *p.query.name() && a.ttl > 0)
        {
            match &a.data {
                RData::SRV(s) if p.query.query_type() == RecordType::SRV && s.port != 0 => {
                    let name = s.target.to_ascii();
                    if name
                        .strip_prefix("device-")
                        .and_then(|x| x.strip_suffix(".bifrost.internal."))
                        .is_some_and(|id| {
                            uuid::Uuid::parse_str(id).is_ok_and(|v| v.to_string() == id)
                        })
                    {
                        requests.push(self.ask(
                            &p.kind,
                            s.target.clone(),
                            RecordType::A,
                            Some(s.port),
                        )?);
                    }
                }
                RData::A(ip) if p.query.query_type() == RecordType::A && device(ip.0) => {
                    if let Some(port) = p.port {
                        self.services.insert(Service {
                            kind: p.kind.clone(),
                            ip: ip.0,
                            port,
                        });
                    } else {
                        self.resolved.insert(ip.0);
                    }
                }
                _ => {}
            }
        }
        Ok(requests)
    }
}
