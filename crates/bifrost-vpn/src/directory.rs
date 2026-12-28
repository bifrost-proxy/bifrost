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

struct Pending {
    query: Query,
    kind: String,
    port: Option<u16>,
}
pub struct Directory {
    own: Ipv4Addr,
    source: u16,
    pending: HashMap<u16, Pending>,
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
            source: 49152 + (rand::random::<u16>() % 16384),
            pending: HashMap::new(),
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
        self.pending.insert(
            id,
            Pending {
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
        Ok(packets)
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
