use super::*;
use etherparse::{Ipv4HeaderSlice, TcpHeaderSlice, UdpHeaderSlice};
use std::collections::HashMap;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub struct Flow {
    pub peer: Ipv4Addr,
    pub local: u16,
    pub remote: u16,
    pub udp: bool,
}
pub struct Packet {
    pub flow: Flow,
    new_syn: bool,
}

impl Packet {
    pub fn parse(bytes: &[u8], own: Ipv4Addr, inbound: bool) -> Option<Self> {
        let h = Ipv4HeaderSlice::from_slice(bytes).ok()?;
        if h.ihl() != 5
            || h.is_fragmenting_payload()
            || bytes.len() != usize::from(h.total_len())
            || bytes.len() > MTU as usize
        {
            return None;
        }
        let (src, dst) = (h.source_addr(), h.destination_addr());
        let peer = if inbound { src } else { dst };
        if (if inbound { dst } else { src }) != own || own == peer || !(device(peer) || peer == DNS)
        {
            return None;
        }
        let data = &bytes[20..];
        let (from, to, new_syn) = match h.protocol().0 {
            6 => {
                let t = TcpHeaderSlice::from_slice(data).ok()?;
                (t.source_port(), t.destination_port(), t.syn() && !t.ack())
            }
            17 => {
                let u = UdpHeaderSlice::from_slice(data).ok()?;
                if usize::from(u.length()) != data.len() {
                    return None;
                }
                (u.source_port(), u.destination_port(), false)
            }
            _ => return None,
        };
        let (local, remote) = if inbound { (to, from) } else { (from, to) };
        let udp = h.protocol().0 == 17;
        if local == 0 || remote == 0 || (peer == DNS && !(udp && remote == 53)) {
            return None;
        }
        Some(Self {
            flow: Flow {
                peer,
                local,
                remote,
                udp,
            },
            new_syn,
        })
    }
}

#[derive(Default)]
pub struct Filter(HashMap<Flow, Instant>);
impl Filter {
    pub fn outbound(&mut self, packet: &Packet, now: Instant) {
        let key = packet.flow;
        if key.udp || packet.new_syn || self.0.contains_key(&key) {
            if self.0.len() >= 4096 && !self.0.contains_key(&key) {
                return;
            }
            self.0.insert(key, now);
        }
    }
    pub fn prune(&mut self, now: Instant) {
        self.0
            .retain(|key, at| now.duration_since(*at).as_secs() < if key.udp { 90 } else { 7200 });
    }
    pub fn permit(&mut self, packet: &Packet, ports: &Options, now: Instant) -> bool {
        let key = packet.flow;
        if !packet.new_syn {
            if let Some(at) = self.0.get_mut(&key) {
                *at = now;
                return true;
            }
        }
        key.peer != DNS
            && if key.udp {
                ports.listen_udp.contains(&key.local)
            } else {
                ports.listen_tcp.contains(&key.local)
            }
    }
}
