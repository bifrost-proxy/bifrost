//! Bounded NAT tuple authority for authenticated L4-to-WireGuard flows.
//! No OS socket/route use. Only an authorized managed device may allocate
//! a tuple; WireGuard responses are accepted from its exact peer generation.
use super::*;
use bifrost_admin::policy::devices::PrivateIdentity;
use netstack_smoltcp::smoltcp::wire::{IpAddress, TcpPacket, UdpPacket};
use std::net::SocketAddrV4;
use tokio::sync::watch;

pub(super) const GATEWAY: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 1);
const FIRST_PORT: u16 = 49152;
const PORT_COUNT: usize = 16384;
const PORT_QUARANTINE: Duration = Duration::from_secs(120);
// Each TCP flow also has its own bounded transport buffers. Keep the
// independent bridge budget smaller than the packet-only L3 relay budget.
const MAX_BRIDGE_FLOWS: usize = 512;
const MAX_BRIDGE_PER_ORIGIN: usize = 64;
const BRIDGE_QUEUE: usize = 32;

#[derive(Clone, Copy, Debug)]
pub(crate) enum BridgeProtocol {
    Tcp,
    Udp,
}
impl BridgeProtocol {
    fn number(self) -> u8 {
        match self {
            Self::Tcp => 6,
            Self::Udp => 17,
        }
    }
}

struct BridgeEntry {
    policy_revision: u64,
    generation: u64,
    tuple: Tuple,
    source: PrivateIdentity,
    target: PrivateIdentity,
    target_generation: u64,
    receiver: mpsc::Sender<Vec<u8>>,
    stop: watch::Sender<bool>,
    started: bool,
    sent: bool,
    last: Instant,
}
impl BridgeEntry {
    fn expired(&self, now: Instant) -> bool {
        // The raw transport receiver may close normally while the ingress
        // still drains its bounded, authorized TCP/UDP response. The last
        // registration owner drops the tuple; credential/peer generation
        // and idle expiry still invalidate it immediately. A closed raw
        // receiver never accepts a new packet (try_send fails).
        self.source.is_revoked()
            || self.target.is_revoked()
            || now.saturating_duration_since(self.last) >= self.tuple.idle()
    }

    fn valid(&self, network: &Network, state: &State, policies: &Center) -> bool {
        if self.expired(Instant::now())
            || policies.view().broken
            || !policies.devices.validate_private_identity(&self.source)
            || !policies.devices.validate_private_identity(&self.target)
            || !network.bridge_acl(
                policies,
                self.policy_revision,
                &self.source,
                &self.target,
                self.tuple,
            )
        {
            return false;
        }
        state.online.get(&self.tuple.dst).is_some_and(|peer| {
            peer.generation == self.target_generation
                && peer.account.id == self.target.device_id()
                && peer.account.address == Some(self.tuple.dst.into())
                && !peer.account.is_revoked()
                && !peer.sender.is_closed()
                && peer.account.wireguard_status().online
        })
    }
}

pub(super) struct BridgeState {
    entries: HashMap<u16, BridgeEntry>,
    quarantine: HashMap<u16, Instant>,
    cursor: u16,
}

impl Default for BridgeState {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            quarantine: HashMap::new(),
            cursor: FIRST_PORT + (rand::random::<u16>() & 0x3fff),
        }
    }
}

impl BridgeState {
    fn retire(&mut self, port: u16, generation: u64) {
        if self
            .entries
            .get(&port)
            .is_none_or(|entry| entry.generation != generation)
        {
            return;
        }
        if let Some(entry) = self.entries.remove(&port) {
            // Close a live transport immediately. Any already queued WG
            // packet is fenced by (port,generation) and cannot be resurrected.
            entry.stop.send_replace(true);
            self.quarantine
                .insert(port, Instant::now() + PORT_QUARANTINE);
        }
    }

    pub(super) fn retire_target(&mut self, generation: u64) {
        let retired: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(&port, entry)| {
                (entry.target_generation == generation).then_some((port, entry.generation))
            })
            .collect();
        for (port, generation) in retired {
            self.retire(port, generation);
        }
    }

    fn reap(&mut self, now: Instant, revision: u64) {
        self.quarantine.retain(|_, until| *until > now);
        let retired: Vec<_> = self
            .entries
            .iter()
            .filter_map(|(&port, entry)| {
                (entry.policy_revision != revision || entry.expired(now))
                    .then_some((port, entry.generation))
            })
            .collect();
        for (port, generation) in retired {
            self.retire(port, generation);
        }
    }

    fn allocate_port(&mut self) -> Option<u16> {
        for _ in 0..PORT_COUNT {
            let port = self.cursor;
            self.cursor = if port == u16::MAX {
                FIRST_PORT
            } else {
                port + 1
            };
            if !self.entries.contains_key(&port) && !self.quarantine.contains_key(&port) {
                return Some(port);
            }
        }
        // Never steal a live/quarantined tuple, even under pressure.
        None
    }
}

/// One leased gateway source port, captured peer generation and credential
/// capabilities. Arc-clone the registration for a transport permit callback
/// and its outgoing packet pump; the last Drop releases the tuple.
pub(crate) struct BridgeRegistration {
    network: Arc<Network>,
    policies: Arc<Center>,
    policy_revision: u64,
    port: u16,
    generation: u64,
    destination: SocketAddrV4,
    source: PrivateIdentity,
    target: PrivateIdentity,
    stop: watch::Receiver<bool>,
}
impl BridgeRegistration {
    pub(crate) fn source_port(&self) -> u16 {
        self.port
    }

    pub(crate) fn destination(&self) -> SocketAddrV4 {
        self.destination
    }

    pub(crate) fn stop_receiver(&self) -> watch::Receiver<bool> {
        self.stop.clone()
    }

    pub(crate) async fn revoked(&self) {
        let mut stop = self.stop.clone();
        tokio::select! {
            _ = self.source.revoked() => (),
            _ = self.target.revoked() => (),
            _ = stop.wait_for(|stopped| *stopped) => (),
            _ = self.network.policy_revoked(&self.policies,self.policy_revision)=>(),
        }
    }

    pub(crate) fn permit(&self) -> bool {
        if *self.stop.borrow() {
            return false;
        }
        let mut state = self.network.state.lock();
        let permitted = state.bridge.entries.get(&self.port).is_some_and(|entry| {
            entry.generation == self.generation
                && entry.valid(&self.network, &state, &self.policies)
        });
        if !permitted {
            state.bridge.retire(self.port, self.generation);
        }
        permitted
    }

    /// Check the current registry lease, immutable ACL and peer generation
    /// while holding its state lock. Then lock policy/device state through
    /// the synchronous enqueue; never await inside the action.
    pub(crate) fn with_delivery<R>(&self, action: impl FnOnce() -> R) -> Option<R> {
        let mut state = self.network.state.lock();
        let permitted = state.bridge.entries.get(&self.port).is_some_and(|entry| {
            entry.generation == self.generation
                && entry.valid(&self.network, &state, &self.policies)
        });
        if !permitted {
            state.bridge.retire(self.port, self.generation);
            return None;
        }
        self.network.with_identity(
            &self.policies,
            self.policy_revision,
            &self.source,
            Some(&self.target),
            action,
        )
    }

    /// The raw transport must emit only this flow's exact assigned tuple.
    /// WouldBlock means bounded WG queue saturation (packet loss); any other
    /// error terminates the transport and must never trigger a direct fallback.
    pub(crate) fn send(&self, bytes: Vec<u8>) -> io::Result<()> {
        use io::ErrorKind;
        let packet = parse(&bytes).ok_or(ErrorKind::InvalidData)?;
        if !transport_checksum(&bytes, packet.tuple) {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut state = self.network.state.lock();
        let entry = state
            .bridge
            .entries
            .get(&self.port)
            .ok_or(ErrorKind::ConnectionAborted)?;
        if entry.generation != self.generation
            || !entry.valid(&self.network, &state, &self.policies)
        {
            state.bridge.retire(self.port, self.generation);
            return Err(ErrorKind::PermissionDenied.into());
        }
        if packet.tuple != entry.tuple || (!entry.started && entry.tuple.proto == 6 && !packet.syn)
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let sender = state
            .online
            .get(&entry.tuple.dst)
            .ok_or(ErrorKind::ConnectionAborted)?
            .sender
            .clone();
        self.network
            .with_identity(
                &self.policies,
                self.policy_revision,
                &self.source,
                Some(&self.target),
                || {
                    sender.try_send(Forwarded {
                        policy_revision: self.policy_revision,
                        ha: None,
                        bytes,
                        origin: ForwardOrigin::Bridge {
                            port: self.port,
                            generation: self.generation,
                        },
                    })
                },
            )
            .ok_or(ErrorKind::PermissionDenied)?
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => io::Error::from(ErrorKind::WouldBlock),
                mpsc::error::TrySendError::Closed(_) => {
                    io::Error::from(ErrorKind::ConnectionAborted)
                }
            })?;
        if let Some(entry) = state.bridge.entries.get_mut(&self.port) {
            entry.started = true;
            entry.last = Instant::now();
        }
        Ok(())
    }
}

impl Drop for BridgeRegistration {
    fn drop(&mut self) {
        self.network
            .state
            .lock()
            .bridge
            .retire(self.port, self.generation);
    }
}

// The IPv4 parser above performs length, no-fragment, checksum, and tuple
// checks. At this L4 termination boundary also validate transport checksums.
fn transport_checksum(packet: &[u8], tuple: Tuple) -> bool {
    let src = IpAddress::Ipv4(tuple.src);
    let dst = IpAddress::Ipv4(tuple.dst);
    match tuple.proto {
        6 => TcpPacket::new_checked(&packet[20..]).is_ok_and(|p| p.verify_checksum(&src, &dst)),
        17 => UdpPacket::new_checked(&packet[20..])
            .is_ok_and(|p| p.checksum() == 0 || p.verify_checksum(&src, &dst)),
        _ => false,
    }
}

impl Network {
    fn bridge_acl(
        &self,
        policies: &Center,
        revision: u64,
        source: &PrivateIdentity,
        target: &PrivateIdentity,
        tuple: Tuple,
    ) -> bool {
        let p = self.snapshot(policies);
        self.private_bridge_enabled()
            && p.enabled
            && p.revision == revision
            && source.device_id() != target.device_id()
            && target.address() == tuple.dst
            && p.allows(
                source.device_id(),
                target.device_id(),
                tuple.proto,
                tuple.dport,
            )
    }

    /// Opens a flow only after an authenticated managed ingress identity
    /// and its explicit private association have been proved. Only the target
    /// needs to be a live WG peer; an ingress credential is not a routable host.
    #[cfg(test)]
    pub(crate) fn open_bridge(
        self: &Arc<Self>,
        policies: Arc<Center>,
        identity: &PrivateIdentity,
        destination: SocketAddrV4,
        protocol: BridgeProtocol,
    ) -> io::Result<(BridgeRegistration, mpsc::Receiver<Vec<u8>>)> {
        let revision = self.snapshot(&policies).revision;
        self.open_bridge_at(policies, identity, destination, protocol, revision)
    }
    pub(crate) fn open_bridge_at(
        self: &Arc<Self>,
        policies: Arc<Center>,
        identity: &PrivateIdentity,
        destination: SocketAddrV4,
        protocol: BridgeProtocol,
        revision: u64,
    ) -> io::Result<(BridgeRegistration, mpsc::Receiver<Vec<u8>>)> {
        use io::ErrorKind;
        if destination.port() == 0 || managed(IpAddr::V4(*destination.ip())).is_none() {
            return Err(ErrorKind::InvalidInput.into());
        }
        if !self.private_bridge_enabled()
            || !self.policy_valid(&policies, revision)
            || policies.view().broken
            || !policies.devices.validate_private_identity(identity)
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let mut state = self.state.lock();
        if !self.policy_valid(&policies, revision) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        state.bridge.reap(Instant::now(), revision);
        if state.bridge.entries.len() >= MAX_BRIDGE_FLOWS
            || state
                .bridge
                .entries
                .values()
                .filter(|entry| entry.source.device_id() == identity.device_id())
                .count()
                >= MAX_BRIDGE_PER_ORIGIN
        {
            return Err(ErrorKind::WouldBlock.into());
        }
        let peer = state
            .online
            .get(destination.ip())
            .ok_or(ErrorKind::NotConnected)?;
        if peer.sender.is_closed() || !peer.account.wireguard_status().online {
            return Err(ErrorKind::NotConnected.into());
        }
        let target = policies
            .devices
            .private_identity("wireguard", &peer.account)
            .ok_or(ErrorKind::PermissionDenied)?;
        let target_generation = peer.generation;
        let port = state.bridge.allocate_port().ok_or(ErrorKind::WouldBlock)?;
        let tuple = Tuple {
            src: GATEWAY,
            dst: *destination.ip(),
            sport: port,
            dport: destination.port(),
            proto: protocol.number(),
        };
        if !self.bridge_acl(&policies, revision, identity, &target, tuple)
            || !policies.devices.validate_private_identity(identity)
            || !policies.devices.validate_private_identity(&target)
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        state.next = state.next.checked_add(1).ok_or(ErrorKind::Other)?;
        let generation = state.next;
        let (receiver, rx) = mpsc::channel(BRIDGE_QUEUE);
        let (stop, stopped) = watch::channel(false);
        self.with_identity(&policies, revision, identity, Some(&target), || {
            state.bridge.entries.insert(
                port,
                BridgeEntry {
                    policy_revision: revision,
                    generation,
                    tuple,
                    source: identity.clone(),
                    target: target.clone(),
                    target_generation,
                    receiver,
                    stop,
                    started: false,
                    sent: false,
                    last: Instant::now(),
                },
            )
        })
        .ok_or(ErrorKind::PermissionDenied)?;
        Ok((
            BridgeRegistration {
                network: self.clone(),
                policies,
                policy_revision: revision,
                port,
                generation,
                destination,
                source: identity.clone(),
                target,
                stop: stopped,
            },
            rx,
        ))
    }

    /// Handle a WG response addressed to the reserved gateway. The caller
    /// has already parsed the packet and checked its assigned source IP.
    pub(super) fn bridge_response(
        &self,
        source: &Account,
        bytes: &[u8],
        packet: &Packet,
        policies: &Center,
        revision: u64,
    ) {
        let t = packet.tuple;
        if t.dst != GATEWAY
            || t.dport < FIRST_PORT
            || !transport_checksum(bytes, t)
            || source.is_revoked()
            || source.address != Some(t.src.into())
        {
            return;
        }
        let mut state = self.state.lock();
        let Some(entry) = state.bridge.entries.get(&t.dport) else {
            return;
        };
        let generation = entry.generation;
        if entry.policy_revision != revision {
            // An obsolete inbound snapshot must never retire a fresh tuple.
            return;
        }
        if !entry.valid(self, &state, policies) {
            state.bridge.retire(t.dport, generation);
            return;
        }
        if !entry.sent
            || entry.tuple.reverse() != t
            || entry.target.device_id() != source.id
            || policies
                .devices
                .private_identity("wireguard", source)
                .is_none_or(|current| current.device_id() != entry.target.device_id())
        {
            return;
        }
        if self
            .with_identity(
                policies,
                revision,
                &entry.source,
                Some(&entry.target),
                || entry.receiver.try_send(bytes.to_vec()),
            )
            .is_some_and(|r| r.is_ok())
        {
            if let Some(entry) = state.bridge.entries.get_mut(&t.dport) {
                entry.last = Instant::now();
            }
        }
    }

    /// Revalidate the queued packet again in the target WireGuard worker,
    /// immediately before encryption. A replaced port or peer generation can
    /// never legitimize an earlier plaintext packet.
    pub(super) fn bridge_with_send<R>(
        &self,
        dest: &Account,
        bytes: &[u8],
        port: u16,
        generation: u64,
        policies: &Center,
        revision: u64,
        action: impl FnOnce() -> R,
    ) -> Option<R> {
        let packet = parse(bytes)?;
        if !transport_checksum(bytes, packet.tuple) {
            return None;
        }
        let mut state = self.state.lock();
        let Some(entry) = state.bridge.entries.get(&port) else {
            return None;
        };
        if entry.generation != generation || entry.policy_revision != revision {
            return None;
        }
        if !entry.valid(self, &state, policies) {
            state.bridge.retire(port, generation);
            return None;
        }
        if entry.tuple != packet.tuple
            || !entry.started
            || dest.id != entry.target.device_id()
            || dest.address != Some(entry.tuple.dst.into())
            || policies
                .devices
                .private_identity("wireguard", dest)
                .is_none_or(|current| current.device_id() != entry.target.device_id())
        {
            return None;
        }
        let result = self.with_identity(
            policies,
            revision,
            &entry.source,
            Some(&entry.target),
            action,
        );
        if result.is_some() {
            if let Some(entry) = state.bridge.entries.get_mut(&port) {
                entry.sent = true;
                entry.last = Instant::now();
            }
        } else {
            state.bridge.retire(port, generation);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_admin::policy::devices::Endpoint;
    use etherparse::PacketBuilder;
    const A: &str = "00000000-0000-0000-0000-000000000001";
    const B: &str = "00000000-0000-0000-0000-000000000002";
    const C: &str = "00000000-0000-0000-0000-000000000003";
    const P: &str = "00000000-0000-0000-0000-000000000004";
    const UNBOUND: &str = "00000000-0000-0000-0000-000000000005";
    const B_IP: [u8; 4] = [10, 77, 0, 3];
    const C_IP: [u8; 4] = [10, 77, 0, 4];
    const GW: [u8; 4] = [10, 77, 0, 1];

    fn setup(
        dir: &std::path::Path,
    ) -> (Arc<Center>, Arc<Network>, PrivateIdentity, Account, Account) {
        let wg = |address: &str| {
            serde_json::json!({
                "protocol":"wireguard","name":"same","target":"auto","enabled":true,
                "secret":"test","feed_secret":null,"address":address
            })
        };
        let proxy = || {
            serde_json::json!({
                "protocol":"hysteria2","name":"same","target":"auto","enabled":true,
                "secret":"test","feed_secret":null,"address":null
            })
        };
        let rows = HashMap::from([
            (A, wg("10.77.0.2")),
            (B, wg("10.77.0.3")),
            (C, wg("10.77.0.4")),
            (P, proxy()),
            (UNBOUND, proxy()),
        ]);
        std::fs::write(
            dir.join("devices.json"),
            serde_json::to_vec(&serde_json::json!({
                "revision":1,"rows":rows,"private_bindings":{(P):A}
            }))
            .unwrap(),
        )
        .unwrap();
        let center = Arc::new(Center::open(dir));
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
        center.devices.attach(
            "hysteria2",
            8443,
            Endpoint::Tls {
                name: "test".into(),
                ca: "test".into(),
            },
            vec![],
        );
        let ingress = center.devices.accounts("hysteria2");
        assert!(center
            .devices
            .private_identity(
                "hysteria2",
                ingress.iter().find(|a| a.id == UNBOUND).unwrap()
            )
            .is_none());
        let identity = center
            .devices
            .private_identity("hysteria2", ingress.iter().find(|a| a.id == P).unwrap())
            .unwrap();
        let accounts = center.devices.accounts("wireguard");
        let b = accounts.iter().find(|a| a.id == B).unwrap().clone();
        let c = accounts.iter().find(|a| a.id == C).unwrap().clone();
        let network = Network::new(
            &serde_json::json!({"rules":[{"from":A,"to":B,"udp":[7455],"tcp":[7455]}]}).to_string(),
        )
        .unwrap();
        (center, network, identity, b, c)
    }

    fn udp(src: [u8; 4], dst: [u8; 4], sport: u16, dport: u16, body: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        PacketBuilder::ipv4(src, dst, 64)
            .udp(sport, dport)
            .write(&mut bytes, body)
            .unwrap();
        bytes
    }

    #[tokio::test]
    async fn hot_policy_revision_fences_bridge_and_queued_replies() {
        let dir = tempfile::tempdir().unwrap();
        let (center, _legacy, identity, b, _) = setup(dir.path());
        let config =
            serde_json::json!({"rules":[{"from":A,"to":B,"tcp":[7455],"udp":[7455]}]}).to_string();
        let network = Network::production(Some(&config), None).unwrap();
        network.initialize(&center).unwrap();
        let (_br, mut b_rx) = network.register(&b).unwrap();
        let presence = b.wireguard_session();
        presence.authenticated("127.0.0.1:10001".parse().unwrap());
        let destination = "10.77.0.3:7455".parse().unwrap();
        let policy = network.snapshot(&center);
        let (registration, mut incoming) = network
            .open_bridge_at(
                center.clone(),
                &identity,
                destination,
                BridgeProtocol::Udp,
                policy.revision,
            )
            .unwrap();
        let registration = Arc::new(registration);
        let port = registration.source_port();
        let request = udp(GW, B_IP, port, 7455, b"old");
        registration.send(request).unwrap();
        let queued = b_rx.try_recv().unwrap();
        assert!(network.still_allowed(&b, &queued, &center));
        let reply = udp(B_IP, GW, 7455, port, b"old reply");
        let spec = policy.spec();
        let mut deny = spec.clone();
        deny.rules.clear();
        let current = center
            .set_private_network_policy(policy.revision, deny)
            .unwrap();
        tokio::time::timeout(Duration::from_millis(100), registration.revoked())
            .await
            .unwrap();
        assert!(registration
            .with_delivery(|| panic!("stale external response"))
            .is_none());
        assert!(!network.still_allowed(&b, &queued, &center));
        assert!(network.consume(&b, &reply, &center));
        assert!(incoming.try_recv().is_err());
        assert!(network
            .open_bridge_at(
                center.clone(),
                &identity,
                destination,
                BridgeProtocol::Udp,
                current.revision
            )
            .is_err());
        let current = center
            .set_private_network_policy(current.revision, spec)
            .unwrap();
        assert!(!network.still_allowed(&b, &queued, &center));
        let (fresh, _) = network
            .open_bridge_at(
                center.clone(),
                &identity,
                destination,
                BridgeProtocol::Udp,
                current.revision,
            )
            .unwrap();
        assert_ne!(fresh.source_port(), port);
        assert!(fresh.with_delivery(|| ()).is_some());
    }

    #[test]
    fn bridge_acl_nat_tuple_and_generation() {
        let dir = tempfile::tempdir().unwrap();
        let (center, network, identity, b, c) = setup(dir.path());
        let (breg, mut b_rx) = network.register(&b).unwrap();
        let (_creg, _c_rx) = network.register(&c).unwrap();
        let destination: SocketAddrV4 = "10.77.0.3:7455".parse().unwrap();
        // A registered worker is not necessarily an authenticated online peer.
        assert!(network
            .open_bridge(center.clone(), &identity, destination, BridgeProtocol::Udp)
            .is_err());
        let b_presence = b.wireguard_session();
        b_presence.authenticated("127.0.0.1:10001".parse().unwrap());
        let c_presence = c.wireguard_session();
        c_presence.authenticated("127.0.0.1:10002".parse().unwrap());
        for denied in [
            "10.77.0.3:7456",
            "10.77.0.4:7455",
            "10.77.0.1:53",
            "127.0.0.1:7455",
        ] {
            assert!(network
                .open_bridge(
                    center.clone(),
                    &identity,
                    denied.parse().unwrap(),
                    BridgeProtocol::Udp
                )
                .is_err());
        }
        let (flow, mut incoming) = network
            .open_bridge(center.clone(), &identity, destination, BridgeProtocol::Udp)
            .unwrap();
        let port = flow.source_port();
        assert!(port >= FIRST_PORT);
        assert_eq!(flow.destination(), destination);
        assert!(flow.permit());
        let reply = udp(B_IP, GW, 7455, port, b"result");
        assert!(network.consume(&b, &reply, &center));
        assert!(incoming.try_recv().is_err()); // never deliver an unsolicited reverse packet
        for forged in [
            udp(GW, C_IP, port, 7455, b"wrong target"),
            udp(
                GW,
                B_IP,
                if port == u16::MAX { port - 1 } else { port + 1 },
                7455,
                b"wrong source port",
            ),
            udp(GW, B_IP, port, 7456, b"wrong service"),
            udp([10, 77, 0, 2], B_IP, port, 7455, b"wrong source address"),
        ] {
            assert!(flow.send(forged).is_err());
        }
        let mut corrupt = udp(GW, B_IP, port, 7455, b"bad checksum");
        *corrupt.last_mut().unwrap() ^= 1;
        assert!(flow.send(corrupt).is_err());
        assert!(b_rx.try_recv().is_err());
        let request = udp(GW, B_IP, port, 7455, b"request");
        flow.send(request.clone()).unwrap();
        let queued = b_rx.try_recv().unwrap();
        assert_eq!(queued.bytes, request);
        assert!(network.consume(&b, &reply, &center));
        assert!(incoming.try_recv().is_err()); // not yet released to WG transport
        assert!(network.still_allowed(&b, &queued, &center));
        for forged in [
            udp(C_IP, GW, 7455, port, b"wrong peer"),
            udp(B_IP, GW, 7456, port, b"wrong service"),
            udp(B_IP, GW, 7455, 53, b"not the NAT port"),
        ] {
            let account = if forged[12..16] == C_IP { &c } else { &b };
            assert!(network.consume(account, &forged, &center));
        }
        assert!(network.consume(&c, &reply, &center)); // spoofed B source under C key
        assert!(incoming.try_recv().is_err());
        assert!(network.consume(&b, &reply, &center));
        assert_eq!(incoming.try_recv().unwrap(), reply);
        assert!(!network.still_allowed(&c, &queued, &center));

        // Drop fences all queued data and quarantines the port, even when the
        // allocator is forced to revisit it immediately.
        let stopped = flow.stop_receiver();
        drop(flow);
        assert!(*stopped.borrow());
        assert!(!network.still_allowed(&b, &queued, &center));
        network.state.lock().bridge.cursor = port;
        let (replacement, mut replacement_rx) = network
            .open_bridge(center.clone(), &identity, destination, BridgeProtocol::Udp)
            .unwrap();
        assert_ne!(replacement.source_port(), port);
        assert!(network.consume(&b, &reply, &center));
        assert!(replacement_rx.try_recv().is_err());

        let next_port = replacement.source_port();
        replacement
            .send(udp(GW, B_IP, next_port, 7455, b"queued"))
            .unwrap();
        let next_queued = b_rx.try_recv().unwrap();
        drop(breg);
        assert!(!replacement.permit());
        assert!(*replacement.stop_receiver().borrow());
        let (_new_breg, _new_b_rx) = network.register(&b).unwrap();
        assert!(!network.still_allowed(&b, &next_queued, &center));
        // An active old credential cannot cross a replaced peer generation.
        assert!(replacement
            .send(udp(GW, B_IP, next_port, 7455, b"late"))
            .is_err());

        let (fresh, _fresh_rx) = network
            .open_bridge(center.clone(), &identity, destination, BridgeProtocol::Udp)
            .unwrap();
        center.devices.detach("hysteria2");
        assert!(!fresh.permit());
        assert!(*fresh.stop_receiver().borrow());
        assert!(fresh
            .send(udp(GW, B_IP, fresh.source_port(), 7455, b"revoked"))
            .is_err());
    }

    #[test]
    fn bridge_caps_and_tcp_first_syn() {
        let dir = tempfile::tempdir().unwrap();
        let (center, network, identity, b, _) = setup(dir.path());
        let (_breg, mut b_rx) = network.register(&b).unwrap();
        let presence = b.wireguard_session();
        presence.authenticated("127.0.0.1:10001".parse().unwrap());
        let destination: SocketAddrV4 = "10.77.0.3:7455".parse().unwrap();
        let (tcp, _tcp_rx) = network
            .open_bridge(center.clone(), &identity, destination, BridgeProtocol::Tcp)
            .unwrap();
        let mut ack = Vec::new();
        PacketBuilder::ipv4(GW, B_IP, 64)
            .tcp(tcp.source_port(), 7455, 0, 8192)
            .ack(1)
            .write(&mut ack, &[])
            .unwrap();
        assert!(tcp.send(ack).is_err());
        let mut syn = Vec::new();
        PacketBuilder::ipv4(GW, B_IP, 64)
            .tcp(tcp.source_port(), 7455, 0, 8192)
            .syn()
            .write(&mut syn, &[])
            .unwrap();
        tcp.send(syn).unwrap();
        assert!(network.still_allowed(&b, &b_rx.try_recv().unwrap(), &center));
        let mut flows = vec![(tcp, _tcp_rx)];
        for _ in 1..MAX_BRIDGE_PER_ORIGIN {
            flows.push(
                network
                    .open_bridge(center.clone(), &identity, destination, BridgeProtocol::Udp)
                    .unwrap(),
            );
        }
        assert_eq!(
            network
                .open_bridge(center.clone(), &identity, destination, BridgeProtocol::Udp)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        flows.pop();
        assert!(network
            .open_bridge(center.clone(), &identity, destination, BridgeProtocol::Udp)
            .is_ok());
    }

    #[test]
    fn bridge_port_space_wrap_exhaustion_and_quarantine_expiry() {
        let mut bridge = BridgeState {
            cursor: u16::MAX,
            ..Default::default()
        };
        assert_eq!(bridge.allocate_port(), Some(u16::MAX));
        assert_eq!(bridge.allocate_port(), Some(FIRST_PORT));
        let now = Instant::now();
        for port in FIRST_PORT..=u16::MAX {
            bridge.quarantine.insert(port, now + PORT_QUARANTINE);
        }
        // Under exhaustion we must reject instead of stealing a recently
        // retired tuple and admitting its delayed response to another flow.
        assert_eq!(bridge.allocate_port(), None);
        bridge.reap(now + PORT_QUARANTINE, 0);
        assert!(bridge.quarantine.is_empty());
        bridge.cursor = u16::MAX;
        assert_eq!(bridge.allocate_port(), Some(u16::MAX));
    }

    #[test]
    fn bridge_queue_overflow_is_loss_and_idle_reap_fences_old_packets() {
        let dir = tempfile::tempdir().unwrap();
        let (center, network, identity, b, _) = setup(dir.path());
        let (_breg, mut b_rx) = network.register(&b).unwrap();
        let presence = b.wireguard_session();
        presence.authenticated("127.0.0.1:10001".parse().unwrap());
        let (flow, _incoming) = network
            .open_bridge(
                center.clone(),
                &identity,
                "10.77.0.3:7455".parse().unwrap(),
                BridgeProtocol::Udp,
            )
            .unwrap();
        let packet = udp(GW, B_IP, flow.source_port(), 7455, b"queued");
        for _ in 0..QUEUE {
            flow.send(packet.clone()).unwrap();
        }
        assert_eq!(
            flow.send(packet.clone()).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(flow.permit());
        let mut queued = b_rx.try_recv().unwrap();
        // Corruption after enqueue is also rejected at the final fence.
        assert!(network.still_allowed(&b, &queued, &center));
        *queued.bytes.last_mut().unwrap() ^= 1;
        assert!(!network.still_allowed(&b, &queued, &center));
        queued.bytes = vec![0; 10];
        assert!(!network.still_allowed(&b, &queued, &center));
        flow.send(packet).unwrap();

        // Reaping an idle UDP association must close its transport and
        // fence the already queued frames, even if its peer remains online.
        network
            .state
            .lock()
            .bridge
            .reap(Instant::now() + Duration::from_secs(61), 0);
        assert!(!flow.permit());
        assert!(*flow.stop_receiver().borrow());
        let pending = b_rx.try_recv().unwrap();
        assert!(!network.still_allowed(&b, &pending, &center));
    }
}
