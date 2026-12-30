use super::*;
use etherparse::{Ipv4HeaderSlice, TcpHeaderSlice, UdpHeaderSlice};
use std::collections::{BTreeSet, HashMap};

#[derive(Clone, Copy, Hash, PartialEq, Eq, PartialOrd, Ord)]
pub struct Flow {
    pub peer: Ipv4Addr,
    pub local: u16,
    pub remote: u16,
    pub(super) protocol: u8,
}
pub struct Packet {
    pub flow: Flow,
    pub(super) new_syn: bool,
    pub(super) fin: bool,
    pub(super) reset: bool,
    echo_request: bool,
}

impl Packet {
    #[cfg(test)]
    pub fn parse(bytes: &[u8], own: Ipv4Addr, inbound: bool) -> Option<Self> {
        Self::parse_for(bytes, own, inbound, MTU)
    }
    #[cfg(test)]
    pub fn parse_for(bytes: &[u8], own: Ipv4Addr, inbound: bool, mtu: u16) -> Option<Self> {
        Self::scoped(bytes, own, inbound, mtu, |peer| device(peer) || peer == DNS)
    }
    pub fn scoped(
        bytes: &[u8],
        own: Ipv4Addr,
        inbound: bool,
        mtu: u16,
        owns: impl FnOnce(Ipv4Addr) -> bool,
    ) -> Option<Self> {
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
        if (if inbound { dst } else { src }) != own || own == peer || !owns(peer) {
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
                fin: false,
                reset: false,
                echo_request: data[0] == 8,
            });
        }
        let (from, to, new_syn, fin, reset) = match protocol {
            6 => {
                let t = TcpHeaderSlice::from_slice(data).ok()?;
                (
                    t.source_port(),
                    t.destination_port(),
                    t.syn() && !t.ack(),
                    t.fin(),
                    t.rst(),
                )
            }
            17 => {
                let u = UdpHeaderSlice::from_slice(data).ok()?;
                if usize::from(u.length()) != data.len() {
                    return None;
                }
                (u.source_port(), u.destination_port(), false, false, false)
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
            fin,
            reset,
            echo_request: false,
        })
    }
}

const LIMIT: usize = 4096;
struct ReturnPath {
    last: Instant,
    fin: u8,
    answered: bool,
}
#[derive(Default)]
pub struct Filter {
    paths: HashMap<Flow, ReturnPath>,
    // Only both-FIN paths can be reclaimed early. Keep them for late
    // retransmissions while there is space. Each path owns at most one key.
    closed: BTreeSet<(Instant, Flow)>,
}
impl Filter {
    fn observe(&mut self, packet: &Packet, now: Instant, inbound: bool) {
        let key = packet.flow;
        let Some(path) = self.paths.get_mut(&key) else {
            return;
        };
        if path.fin == 3 {
            if !packet.new_syn && !packet.reset {
                return;
            }
            self.closed.remove(&(path.last, key));
        }
        if packet.reset {
            self.paths.remove(&key);
            return;
        }
        path.last = now;
        if packet.new_syn && path.fin != 0 {
            path.fin = 0;
            path.answered = false;
        }
        path.answered |= inbound;
        if packet.fin {
            path.fin |= if inbound { 2 } else { 1 };
            if path.fin == 3 {
                self.closed.insert((now, key));
            }
        }
    }
    pub fn outbound(&mut self, packet: &Packet, now: Instant) {
        let key = packet.flow;
        if self.paths.contains_key(&key) {
            self.observe(packet, now, false);
        } else if key.protocol == 17 || packet.echo_request || packet.new_syn {
            if self.paths.len() >= LIMIT {
                let Some((_, old)) = self.closed.pop_first() else {
                    return;
                };
                self.paths.remove(&old);
            }
            self.paths.insert(
                key,
                ReturnPath {
                    last: now,
                    fin: 0,
                    answered: false,
                },
            );
        }
    }
    pub fn prune(&mut self, now: Instant) {
        self.paths.retain(|key, path| {
            let idle = match key.protocol {
                1 => 10,
                17 => 90,
                _ if path.fin == 3 || !path.answered => 30,
                _ => 7200,
            };
            let keep = now.duration_since(path.last).as_secs() < idle;
            if !keep && path.fin == 3 {
                self.closed.remove(&(path.last, *key));
            }
            keep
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
                self.paths
                    .remove(&key)
                    .is_some_and(|t| now.duration_since(t.last) < Duration::from_secs(10))
            };
        }
        if !packet.new_syn && self.paths.contains_key(&key) {
            self.observe(packet, now, true);
            return true;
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
