use super::*;
use etherparse::{Ipv4HeaderSlice, TcpHeaderSlice, UdpHeaderSlice};
use std::collections::HashMap;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub struct Flow {
    pub peer: Ipv4Addr,
    pub local: u16,
    pub remote: u16,
    pub(super) protocol: u8,
}
pub struct Packet {
    pub flow: Flow,
    new_syn: bool,
    echo_request: bool,
}

impl Packet {
    #[cfg(test)]
    pub fn parse(bytes: &[u8], own: Ipv4Addr, inbound: bool) -> Option<Self> {
        Self::parse_for(bytes, own, inbound, MTU)
    }
    pub fn parse_for(bytes: &[u8], own: Ipv4Addr, inbound: bool, mtu: u16) -> Option<Self> {
        let h = Ipv4HeaderSlice::from_slice(bytes).ok()?;
        if h.ihl() != 5
            || h.is_fragmenting_payload()
            || bytes.len() != usize::from(h.total_len())
            || bytes.len() > mtu as usize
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
        let protocol = h.protocol().0;
        if protocol == 1 {
            if peer == DNS
                || data.len() < 8
                || !matches!(data[0], 0 | 8)
                || data[1] != 0
                || etherparse::checksum::Sum16BitWords::new()
                    .add_slice(data)
                    .ones_complement()
                    != 0
            {
                return None;
            }
            return Some(Self {
                flow: Flow {
                    peer,
                    protocol,
                    local: u16::from_be_bytes([data[4], data[5]]),
                    remote: u16::from_be_bytes([data[6], data[7]]),
                },
                new_syn: false,
                echo_request: data[0] == 8,
            });
        }
        let (from, to, new_syn) = match protocol {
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

        if local == 0 || remote == 0 || (peer == DNS && !(protocol == 17 && remote == 53)) {
            return None;
        }
        Some(Self {
            flow: Flow {
                peer,
                local,
                remote,
                protocol,
            },
            new_syn,
            echo_request: false,
        })
    }
}

#[derive(Default)]
pub struct Filter(HashMap<Flow, Instant>);
impl Filter {
    pub fn outbound(&mut self, packet: &Packet, now: Instant) {
        let key = packet.flow;
        if key.protocol == 17 || packet.echo_request || packet.new_syn || self.0.contains_key(&key)
        {
            if self.0.len() >= 4096 && !self.0.contains_key(&key) {
                return;
            }
            self.0.insert(key, now);
        }
    }
    pub fn prune(&mut self, now: Instant) {
        self.0.retain(|key, at| {
            now.duration_since(*at).as_secs()
                < match key.protocol {
                    1 => 10,
                    17 => 90,
                    _ => 7200,
                }
        });
    }
    #[cfg(test)]
    pub fn permit(&mut self, packet: &Packet, ports: &Options, now: Instant, full: bool) -> bool {
        self.permit_scoped(packet, ports, now, full, true)
    }
    pub fn permit_scoped(
        &mut self,
        packet: &Packet,
        ports: &Options,
        now: Instant,
        full: bool,
        allowed: bool,
    ) -> bool {
        let key = packet.flow;
        let unrestricted = allowed
            && full
            && !ports.outbound_only
            && ports.listen_tcp.is_empty()
            && ports.listen_udp.is_empty();
        if key.protocol == 1 {
            return if packet.echo_request {
                unrestricted
            } else {
                self.0
                    .remove(&key)
                    .is_some_and(|t| now.duration_since(t) < Duration::from_secs(10))
            };
        }
        if !packet.new_syn {
            if let Some(at) = self.0.get_mut(&key) {
                *at = now;
                return true;
            }
        }
        allowed
            && key.peer != DNS
            && (unrestricted
                || if key.protocol == 17 {
                    ports.listen_udp.contains(&key.local)
                } else {
                    ports.listen_tcp.contains(&key.local)
                })
    }
}
