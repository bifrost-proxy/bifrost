use super::Packet;

#[derive(Debug, PartialEq, Eq)]
pub(in super::super) enum ConsumeOutcome {
    NotPrivate,
    Consumed,
    RejectedTcp(Vec<u8>),
}

impl ConsumeOutcome {
    pub(in super::super) fn is_consumed(&self) -> bool {
        !matches!(self, Self::NotPrivate)
    }
}

/// RFC 9293 §3.5.2 TCP RST for an authenticated peer whose private TCP packet
/// was rejected by policy, ACL, or peer unavailability so client TCP stacks
/// (such as gVisor) abort SYN retransmissions instead of resurrecting denied
/// flows after a later policy re-enable.
pub(super) fn tcp_reject_reset(packet: &[u8], parsed: &Packet) -> Option<Vec<u8>> {
    if parsed.tuple.proto != 6 || parsed.rst {
        return None;
    }
    let header = &packet[20..];
    let offset = usize::from(header[12] >> 4) * 4;
    let flags = header[13];
    let ack_set = flags & 0x10 != 0;
    let in_seq = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
    let in_ack = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
    let (seq, ack) = if ack_set {
        (in_ack, None)
    } else {
        let seg_len = (header.len() - offset) as u32
            + u32::from(flags & 0x02 != 0)
            + u32::from(flags & 0x01 != 0);
        (0, Some(in_seq.wrapping_add(seg_len)))
    };
    let builder =
        etherparse::PacketBuilder::ipv4(parsed.tuple.dst.octets(), parsed.tuple.src.octets(), 64)
            .tcp(parsed.tuple.dport, parsed.tuple.sport, seq, 0)
            .rst();
    let builder = match ack {
        Some(num) => builder.ack(num),
        None => builder,
    };
    let mut out = Vec::with_capacity(40);
    builder.write(&mut out, &[]).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::encrypted::tunnels::wireguard::private_network::{parse, Network};
    use bifrost_policy::policy::{devices::Endpoint, Center};
    use etherparse::{PacketBuilder, SlicedPacket, TransportSlice};
    use std::net::Ipv4Addr;

    const A: [u8; 4] = [10, 77, 0, 2];
    const B: [u8; 4] = [10, 77, 0, 3];
    const A_ID: &str = "00000000-0000-0000-0000-000000000001";
    const B_ID: &str = "00000000-0000-0000-0000-000000000002";

    fn syn_packet(src: [u8; 4], dst: [u8; 4], sport: u16, dport: u16, seq: u32) -> Vec<u8> {
        let mut p = Vec::new();
        PacketBuilder::ipv4(src, dst, 64)
            .tcp(sport, dport, seq, 8192)
            .syn()
            .write(&mut p, &[])
            .unwrap();
        p
    }

    fn setup(
        acl_json: &str,
        target_a: &str,
        target_b: &str,
    ) -> (tempfile::TempDir, Center, std::sync::Arc<Network>) {
        let dir = tempfile::tempdir().unwrap();
        let row = |ip: [u8; 4], target: &str| {
            serde_json::json!({
                "protocol":"wireguard","name":"fixture","target":target,"enabled":true,
                "secret":"test","feed_secret":null,"address":Ipv4Addr::from(ip).to_string()
            })
        };
        std::fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(&serde_json::json!({
                "revision":1,
                "rows":{(A_ID):row(A, target_a),(B_ID):row(B, target_b)}
            }))
            .unwrap(),
        )
        .unwrap();
        let center = Center::open(dir.path());
        let network = Network::production(Some(acl_json), None).unwrap();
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
        (dir, center, network)
    }

    #[test]
    fn rejected_tcp_syn_and_ack_synthesize_rfc9293_rst_never_looping_on_rst() {
        let syn = syn_packet(A, B, 41000, 7455, 1000);
        let rst = tcp_reject_reset(&syn, &parse(&syn).unwrap()).unwrap();
        let sliced = SlicedPacket::from_ip(&rst).unwrap();
        let Some(TransportSlice::Tcp(tcp)) = sliced.transport else {
            panic!("expected TCP RST");
        };
        assert_eq!(tcp.source_port(), 7455);
        assert_eq!(tcp.destination_port(), 41000);
        assert!(tcp.rst() && tcp.ack());
        assert_eq!(tcp.sequence_number(), 0);
        assert_eq!(tcp.acknowledgment_number(), 1001);

        let mut psh_ack = Vec::new();
        PacketBuilder::ipv4(A, B, 64)
            .tcp(41000, 7455, 2000, 8192)
            .ack(5555)
            .psh()
            .write(&mut psh_ack, b"post-revoke")
            .unwrap();
        let rst_ack = tcp_reject_reset(&psh_ack, &parse(&psh_ack).unwrap()).unwrap();
        let sliced = SlicedPacket::from_ip(&rst_ack).unwrap();
        let Some(TransportSlice::Tcp(tcp)) = sliced.transport else {
            panic!("expected TCP RST");
        };
        assert!(tcp.rst() && !tcp.ack());
        assert_eq!(tcp.sequence_number(), 5555);
        assert_eq!(tcp.acknowledgment_number(), 0);

        // Never respond to a RST with another RST.
        assert!(tcp_reject_reset(&rst, &parse(&rst).unwrap()).is_none());

        // UDP packets never produce a TCP RST.
        let mut udp = Vec::new();
        PacketBuilder::ipv4(A, B, 64)
            .udp(41000, 7455)
            .write(&mut udp, b"ping")
            .unwrap();
        assert!(tcp_reject_reset(&udp, &parse(&udp).unwrap()).is_none());
    }

    #[test]
    fn consume_member_returns_rst_when_disabled_acl_denied_or_peer_offline() {
        let acl = serde_json::json!({"rules":[{"from":A_ID,"to":B_ID,"tcp":[7455]}]}).to_string();
        let (_dir, center, network) = setup(&acl, "auto", "auto");
        let accounts = center.devices.accounts("wireguard");
        let a = accounts.iter().find(|x| x.id == A_ID).unwrap();
        let b = accounts.iter().find(|x| x.id == B_ID).unwrap();
        let (_ar, _a_rx) = network.register(a).unwrap();

        // Target offline -> RejectedTcp
        let syn_allowed = syn_packet(A, B, 42000, 7455, 10);
        assert!(matches!(
            network.consume_member(a, &syn_allowed, &center, &None),
            ConsumeOutcome::RejectedTcp(_)
        ));

        // Register target B: allowed SYN forwards (Consumed), denied port returns RejectedTcp
        let (_br, mut b_rx) = network.register(b).unwrap();
        assert_eq!(
            network.consume_member(a, &syn_allowed, &center, &None),
            ConsumeOutcome::Consumed
        );
        assert!(b_rx.try_recv().is_ok());

        let syn_denied = syn_packet(A, B, 42001, 9999, 20);
        assert!(matches!(
            network.consume_member(a, &syn_denied, &center, &None),
            ConsumeOutcome::RejectedTcp(_)
        ));
        assert!(b_rx.try_recv().is_err());

        // Disable private network: even previously allowed port returns RejectedTcp
        let policy = network.snapshot(&center);
        let mut disabled = policy.spec();
        disabled.enabled = false;
        center
            .set_private_network_policy(policy.revision, disabled)
            .unwrap();
        assert!(matches!(
            network.consume_member(a, &syn_allowed, &center, &None),
            ConsumeOutcome::RejectedTcp(_)
        ));
        assert!(b_rx.try_recv().is_err());

        // Spoofed source IP and malformed IPv4 private packet get silent Consumed.
        let spoofed = syn_packet(B, A, 42002, 7455, 30);
        assert_eq!(
            network.consume_member(a, &spoofed, &center, &None),
            ConsumeOutcome::Consumed
        );
        let mut malformed = syn_allowed.clone();
        malformed[8] = 1;
        assert_eq!(
            network.consume_member(a, &malformed, &center, &None),
            ConsumeOutcome::Consumed
        );

        // Re-enable policy and verify reverse SYN without permission returns RejectedTcp.
        let cur = network.snapshot(&center);
        let mut reenabled = cur.spec();
        reenabled.enabled = true;
        center
            .set_private_network_policy(cur.revision, reenabled)
            .unwrap();
        assert_eq!(
            network.consume_member(a, &syn_allowed, &center, &None),
            ConsumeOutcome::Consumed
        );
        assert!(b_rx.try_recv().is_ok());
        let rev_syn = syn_packet(B, A, 7455, 42000, 99);
        assert!(matches!(
            network.consume_member(b, &rev_syn, &center, &None),
            ConsumeOutcome::RejectedTcp(_)
        ));

        // Unregistered source and gateway destination get silent Consumed.
        drop(_ar);
        assert_eq!(
            network.consume_member(a, &syn_allowed, &center, &None),
            ConsumeOutcome::Consumed
        );
        let (_ar2, _a_rx2) = network.register(a).unwrap();
        let gw_syn = syn_packet(A, [10, 77, 0, 1], 42003, 7455, 50);
        assert_eq!(
            network.consume_member(a, &gw_syn, &center, &None),
            ConsumeOutcome::Consumed
        );
        drop(_ar2);
    }

    #[test]
    fn consume_member_handles_denied_source_and_destination_devices() {
        let acl = serde_json::json!({"rules":[{"from":A_ID,"to":B_ID,"tcp":[7455]}]}).to_string();
        let syn_allowed = syn_packet(A, B, 42000, 7455, 10);

        let (_dir, center, network) = setup(&acl, "auto", "deny");
        let accounts = center.devices.accounts("wireguard");
        let a = accounts.iter().find(|x| x.id == A_ID).unwrap();
        let b = accounts.iter().find(|x| x.id == B_ID).unwrap();
        let (_ar, _a_rx) = network.register(a).unwrap();
        let (_br, _b_rx) = network.register(b).unwrap();
        assert!(matches!(
            network.consume_member(a, &syn_allowed, &center, &None),
            ConsumeOutcome::RejectedTcp(_)
        ));

        let (_dir2, center2, network2) = setup(&acl, "deny", "auto");
        let accounts2 = center2.devices.accounts("wireguard");
        let a2 = accounts2.iter().find(|x| x.id == A_ID).unwrap();
        let (_ar2, _a_rx2) = network2.register(a2).unwrap();
        assert_eq!(
            network2.consume_member(a2, &syn_allowed, &center2, &None),
            ConsumeOutcome::Consumed
        );
    }
}
