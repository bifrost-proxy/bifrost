//! Reflect TCP into a listener on the TUN address. The kernel owns sequence
//! numbers, retransmission, congestion control and half-close. The spare peer
//! address is never assigned locally, so replies come back through the TUN.
mod listener;
use super::*;
use etherparse::{Ipv4Header, TcpHeader};
use listener::Listener;
use std::sync::atomic::Ordering::Relaxed;

type Pair = (SocketAddr, SocketAddr);
struct Mapping {
    original: Pair,
    touched: Instant,
    accepted: bool,
    active: Arc<()>,
}
pub(super) struct Stack {
    pub listener: Listener,
    local: SocketAddr,
    peer: Ipv4Addr,
    next: u16,
    by_pair: HashMap<Pair, u16>,
    slots: HashMap<u16, Mapping>,
    tasks: JoinSet<()>,
}
impl Stack {
    pub async fn open(plan: Option<&policy::adapters::Adapter>) -> io::Result<Option<Self>> {
        let Some((ip, peer)) = plan.and_then(|a| Some((a.v4.addr(), a.system_peer?))) else {
            return Ok(None);
        };
        Ok(Some(Self::bind(ip, peer).await?))
    }
    async fn bind(ip: Ipv4Addr, peer: Ipv4Addr) -> io::Result<Self> {
        let listener = Listener::bind(ip, peer).await?;
        let local = listener.addr()?;
        Ok(Self {
            local,
            listener,
            peer,
            next: 1024,
            by_pair: HashMap::new(),
            slots: HashMap::new(),
            tasks: JoinSet::new(),
        })
    }
    fn sweep(&mut self) {
        while self.tasks.try_join_next().is_some() {}
        self.slots.retain(|_, entry| {
            if Arc::strong_count(&entry.active) > 1
                || entry.touched.elapsed() < Duration::from_secs(120)
            {
                return true;
            }
            self.by_pair.remove(&entry.original);
            false
        });
    }
    fn reflect(&mut self, pair: Pair, syn: bool) -> Option<Pair> {
        let (src, dst) = pair;
        if src == self.local && dst.ip() == self.peer {
            let entry = self.slots.get_mut(&dst.port())?;
            entry.touched = Instant::now();
            return Some((entry.original.1, entry.original.0));
        }
        if src.ip() != self.local.ip() || dst.ip() == self.peer || dst.ip() == self.local.ip() {
            return None;
        }
        // A closed four-tuple may be reused before the idle sweep. Never
        // attach its new SYN to the prior kernel connection.
        if syn {
            if let Some(port) = self.by_pair.get(&pair).copied() {
                let m = self.slots.get(&port)?;
                if m.accepted && Arc::strong_count(&m.active) == 1 {
                    self.slots.remove(&port);
                    self.by_pair.remove(&pair);
                }
            }
        }
        let port = if let Some(port) = self.by_pair.get(&pair) {
            self.slots.get_mut(port)?.touched = Instant::now();
            *port
        } else {
            if !syn {
                return None;
            }
            if self.slots.len() >= 1024 {
                self.sweep();
                if self.slots.len() >= 1024 {
                    return None;
                }
            }
            while self.slots.contains_key(&self.next) {
                self.next = self.next.wrapping_add(1).max(1024);
            }
            let port = self.next;
            self.next = self.next.wrapping_add(1).max(1024);
            self.by_pair.insert(pair, port);
            self.slots.insert(
                port,
                Mapping {
                    original: pair,
                    touched: Instant::now(),
                    accepted: false,
                    active: Arc::new(()),
                },
            );
            port
        };
        Some((SocketAddr::new(self.peer.into(), port), self.local))
    }
    pub fn translate(
        &mut self,
        pair: Pair,
        syn: bool,
        packet: &[u8],
        mut output: Vec<u8>,
    ) -> Option<Vec<u8>> {
        let (mut ip, body) = Ipv4Header::from_slice(packet).ok()?;
        if ip.is_fragmenting_payload()
            || usize::from(ip.total_len) != packet.len()
            || ip.protocol != etherparse::IpNumber::TCP
        {
            return None;
        }
        let (mut tcp, payload) = TcpHeader::from_slice(body).ok()?;
        let (SocketAddr::V4(src), SocketAddr::V4(dst)) = self.reflect(pair, syn)? else {
            return None;
        };
        ip.source = src.ip().octets();
        ip.destination = dst.ip().octets();
        ip.header_checksum = ip.calc_header_checksum();
        tcp.source_port = src.port();
        tcp.destination_port = dst.port();
        tcp.checksum = tcp.calc_checksum_ipv4(&ip, payload).ok()?;
        output.clear();
        output.reserve(packet.len());
        output.extend_from_slice(&ip.to_bytes());
        output.extend_from_slice(&tcp.to_bytes());
        output.extend_from_slice(payload);
        Some(output)
    }
    pub fn accept(&mut self, (socket, addr): (TcpStream, SocketAddr), exit: &Arc<Exit>) {
        while self.tasks.try_join_next().is_some() {}
        let Some(m) = self.slots.get_mut(&addr.port()) else {
            return;
        };
        if addr.ip() != self.peer || m.accepted {
            return;
        }
        m.accepted = true;
        let guard = m.active.clone();
        let (src, dst) = m.original;
        let exit = exit.clone();
        exit.plane.tcp_admitted.fetch_add(1, Relaxed);
        let meter = flows::Meter::start(src, dst, "TCP", exit.protocol);
        self.tasks.spawn(async move {
            let _active = guard;
            let _active_tcp = exit.plane.enter_tcp();
            meter.attach_plane(exit.plane.clone());
            if exit.tcp_from(Some(src), socket, dst, &meter).await.is_err() {
                exit.plane.relay_errors.fetch_add(1, Relaxed);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etherparse::PacketBuilder;
    use serde_json::json;

    fn packet((src, dst): Pair) -> Vec<u8> {
        let (SocketAddr::V4(s), SocketAddr::V4(d)) = (src, dst) else {
            unreachable!()
        };
        let mut data = vec![];
        PacketBuilder::ipv4(s.ip().octets(), d.ip().octets(), 64)
            .tcp(s.port(), d.port(), 123, 1000)
            .syn()
            .write(&mut data, b"abc")
            .unwrap();
        data
    }
    #[tokio::test]
    async fn system_reflection_preserves_data_and_separates_destinations() {
        let tun = json!({"type":"tun","stack":"system","auto_route":true,"strict_route":true,"address":"172.29.241.1/30"});
        let plan = policy::adapters::compile(&tun).unwrap().remove(0);
        assert!(plan.strict);
        assert_eq!(plan.routes.len(), 4);
        assert_eq!(plan.system_peer.unwrap().to_string(), "172.29.241.2");
        for (key, value) in [
            ("stack", json!("other")),
            ("address", json!("172.29.241.1/32")),
            ("auto_route", json!(false)),
            ("strict_route", json!("true")),
        ] {
            let mut bad = tun.clone();
            bad[key] = value;
            assert!(policy::adapters::compile(&bad).is_err());
        }
        assert!(Stack::bind(Ipv4Addr::LOCALHOST, Ipv4Addr::LOCALHOST)
            .await
            .is_err());
        let mut stack = Stack::bind(Ipv4Addr::LOCALHOST, Ipv4Addr::new(127, 0, 0, 2))
            .await
            .unwrap();
        let orig = (
            "127.0.0.1:51000".parse().unwrap(),
            "192.0.2.1:443".parse().unwrap(),
        );
        let other = (orig.0, "192.0.2.2:443".parse().unwrap());
        assert!(stack.reflect(orig, false).is_none());
        assert!(stack.reflect((orig.1, orig.0), true).is_none());
        let outgoing = stack
            .translate(orig, true, &packet(orig), vec![255; 1500])
            .unwrap();
        let mapped = stack.reflect(orig, true).unwrap();
        assert_eq!(outgoing, packet(mapped));
        stack.next = mapped.0.port();
        let previous = stack.reflect(other, true).unwrap();
        assert_ne!(mapped, previous);
        stack.slots.get_mut(&previous.0.port()).unwrap().accepted = true;
        let replacement = stack.reflect(other, true).unwrap();
        assert_ne!(previous, replacement);
        assert!(stack.reflect((previous.1, previous.0), false).is_none());
        let reply = (mapped.1, mapped.0);
        assert_eq!(
            stack
                .translate(reply, false, &packet(reply), vec![])
                .unwrap(),
            packet((orig.1, orig.0))
        );
        let mut short = packet(orig);
        short.pop();
        assert!(stack.translate(orig, false, &short, vec![]).is_none());
        for i in 1..=1022 {
            assert!(stack
                .reflect((SocketAddr::new(orig.0.ip(), i), orig.1), true)
                .is_some())
        }
        assert!(stack
            .reflect((orig.0, "192.0.2.3:22".parse().unwrap()), true)
            .is_none());
        let slot = stack.slots.get_mut(&mapped.0.port()).unwrap();
        slot.touched -= Duration::from_secs(130);
        let hold = slot.active.clone();
        stack.sweep();
        assert!(stack.by_pair.contains_key(&orig));
        drop(hold);
        stack.sweep();
        assert!(!stack.by_pair.contains_key(&orig));
        assert!(stack.reflect(reply, false).is_none());
    }
}
