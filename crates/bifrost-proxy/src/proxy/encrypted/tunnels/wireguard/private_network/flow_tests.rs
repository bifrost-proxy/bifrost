use super::*;
use bifrost_policy::policy::devices::Endpoint;
use etherparse::PacketBuilder;

const A: [u8; 4] = [10, 77, 0, 2];
const B: [u8; 4] = [10, 77, 0, 3];
const C: [u8; 4] = [10, 77, 0, 4];

fn tcp_packet(
    from: ([u8; 4], u16),
    to: ([u8; 4], u16),
    syn: bool,
    ack: Option<u32>,
    fin: bool,
    payload: &[u8],
) -> Vec<u8> {
    let mut bytes = Vec::new();
    let builder = PacketBuilder::ipv4(from.0, to.0, 64).tcp(from.1, to.1, 100, 4096);
    let builder = if syn { builder.syn() } else { builder };
    let builder = if let Some(ack_num) = ack {
        builder.ack(ack_num)
    } else {
        builder
    };
    let builder = if fin { builder.fin() } else { builder };
    builder.write(&mut bytes, payload).unwrap();
    bytes
}

pub(super) fn setup_three_peers() -> (tempfile::TempDir, Arc<Center>, Account, Account, Account) {
    const A_ID: &str = "00000000-0000-0000-0000-000000000001";
    const B_ID: &str = "00000000-0000-0000-0000-000000000002";
    const C_ID: &str = "00000000-0000-0000-0000-000000000003";
    let dir = tempfile::tempdir().unwrap();
    let row = |name: &str, ip: [u8; 4]| {
        serde_json::json!({
            "protocol": "wireguard",
            "name": name,
            "target": "auto",
            "enabled": true,
            "secret": "test",
            "feed_secret": null,
            "address": Ipv4Addr::from(ip).to_string(),
        })
    };
    std::fs::write(
        dir.path().join("devices.json"),
        serde_json::to_vec(&serde_json::json!({
            "revision": 1,
            "rows": {
                (A_ID): row("peer-a", A),
                (B_ID): row("peer-b", B),
                (C_ID): row("peer-c", C),
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let center = Arc::new(Center::open(dir.path()));
    center.devices.attach(
        "wireguard",
        51820,
        Endpoint::Wireguard {
            public_key: "server".into(),
            reserved: vec![],
            private_network: true,
        },
        vec![],
    );
    let accounts = center.devices.accounts("wireguard");
    let by_id = |id: &str| accounts.iter().find(|a| a.id == id).unwrap().clone();
    (dir, center, by_id(A_ID), by_id(B_ID), by_id(C_ID))
}

#[test]
fn unconfirmed_tcp_syn_flows_expire_after_short_timeout_and_unblock_healthy_peer() {
    let (_dir, center, a, b, c) = setup_three_peers();
    let acl = format!(
        r#"{{"rules":[{{"from":"{}","to":"{}","tcp":[7455]}},{{"from":"{}","to":"{}","tcp":[7455],"udp":[7455]}}]}}"#,
        a.id, b.id, a.id, c.id
    );
    let network = Network::new(&acl).unwrap();
    let (_ra, _a_rx) = network.register(&a).unwrap();
    let (_rb, mut b_rx) = network.register(&b).unwrap();
    let (_rc, mut c_rx) = network.register(&c).unwrap();

    // Flood MAX_FLOWS_PER_PEER unacknowledged TCP SYNs to silent peer B.
    for port in 40000..40000 + MAX_FLOWS_PER_PEER as u16 {
        let syn = tcp_packet((A, port), (B, 7455), true, None, false, &[]);
        assert!(matches!(
            network.consume_member(&a, &syn, &center, &None),
            ConsumeOutcome::Consumed
        ));
        assert!(b_rx.try_recv().is_ok());
    }
    // Forward SYN retransmission must NOT promote seen_reply to true.
    let retransmit = tcp_packet((A, 40000), (B, 7455), true, None, false, &[]);
    assert!(matches!(
        network.consume_member(&a, &retransmit, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(b_rx.try_recv().is_ok());
    {
        let state = network.state.lock();
        assert_eq!(state.flows.len(), MAX_FLOWS_PER_PEER);
        for (tuple, flow) in &state.flows {
            assert!(!flow.seen_reply);
            assert_eq!(flow.idle(*tuple), TCP_UNCONFIRMED_IDLE);
        }
    }

    // Before 30s elapses, the per-peer quota blocks new flows to healthy peer C.
    let healthy_syn = tcp_packet((A, 50000), (C, 7455), true, None, false, &[]);
    assert!(matches!(
        network.consume_member(&a, &healthy_syn, &center, &None),
        ConsumeOutcome::RejectedTcp(_)
    ));
    assert!(c_rx.try_recv().is_err());

    let mut healthy_udp = Vec::new();
    PacketBuilder::ipv4(A, C, 64)
        .udp(50001, 7455)
        .write(&mut healthy_udp, b"ping")
        .unwrap();
    assert!(matches!(
        network.consume_member(&a, &healthy_udp, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(c_rx.try_recv().is_err());

    // After 31s (well under the 7200s established TCP idle timeout), unconfirmed
    // TCP SYNs expire and release quota for healthy peer C.
    let expired_at = Instant::now() - Duration::from_secs(31);
    for flow in network.state.lock().flows.values_mut() {
        flow.last = expired_at;
    }

    assert!(matches!(
        network.consume_member(&a, &healthy_syn, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(c_rx.try_recv().is_ok());
    assert!(matches!(
        network.consume_member(&a, &healthy_udp, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(c_rx.try_recv().is_ok());
    assert_eq!(network.state.lock().flows.len(), 2);
}

#[test]
fn replied_tcp_flow_promotes_to_long_idle_timeout_while_fin_and_udp_keep_theirs() {
    let (_dir, center, a, b, _c) = setup_three_peers();
    let acl = format!(
        r#"{{"rules":[{{"from":"{}","to":"{}","tcp":[7455],"udp":[7455]}}]}}"#,
        a.id, b.id
    );
    let network = Network::new(&acl).unwrap();
    let (_ra, mut a_rx) = network.register(&a).unwrap();
    let (_rb, mut b_rx) = network.register(&b).unwrap();

    // 1. New TCP SYN starts unconfirmed (30s idle).
    let syn = tcp_packet((A, 41000), (B, 7455), true, None, false, &[]);
    assert!(matches!(
        network.consume_member(&a, &syn, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(b_rx.try_recv().is_ok());
    let tcp_tuple = Tuple {
        src: Ipv4Addr::from(A),
        dst: Ipv4Addr::from(B),
        sport: 41000,
        dport: 7455,
        proto: 6,
    };
    {
        let state = network.state.lock();
        let flow = state.flows.get(&tcp_tuple).unwrap();
        assert!(!flow.seen_reply);
        assert_eq!(flow.idle(tcp_tuple), Duration::from_secs(30));
    }

    // 2. Reverse SYN-ACK promotes the flow to the 7200s established timeout.
    let syn_ack = tcp_packet((B, 7455), (A, 41000), true, Some(101), false, &[]);
    assert!(matches!(
        network.consume_member(&b, &syn_ack, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(a_rx.try_recv().is_ok());
    {
        let state = network.state.lock();
        let flow = state.flows.get(&tcp_tuple).unwrap();
        assert!(flow.seen_reply);
        assert_eq!(flow.idle(tcp_tuple), Duration::from_secs(7200));
    }

    // 3. Even after 10 minutes idle, the confirmed TCP flow stays live.
    network.state.lock().flows.get_mut(&tcp_tuple).unwrap().last =
        Instant::now() - Duration::from_secs(600);
    let data = tcp_packet((A, 41000), (B, 7455), false, Some(200), false, b"hello");
    assert!(matches!(
        network.consume_member(&a, &data, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(b_rx.try_recv().is_ok());

    // 3b. Confirmed TCP flow still expires once past 7200s.
    {
        let state = network.state.lock();
        let flow = state.flows.get(&tcp_tuple).unwrap();
        assert!(flow.live(tcp_tuple, flow.last + Duration::from_secs(7199)));
        assert!(!flow.live(tcp_tuple, flow.last + Duration::from_secs(7200)));
    }

    // 4. Both sides sending FIN reverts idle timeout to 30s even after seen_reply.
    let fin_a = tcp_packet((A, 41000), (B, 7455), false, Some(200), true, &[]);
    let fin_b = tcp_packet((B, 7455), (A, 41000), false, Some(106), true, &[]);
    assert!(matches!(
        network.consume_member(&a, &fin_a, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(b_rx.try_recv().is_ok());
    assert!(matches!(
        network.consume_member(&b, &fin_b, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(a_rx.try_recv().is_ok());
    {
        let state = network.state.lock();
        let flow = state.flows.get(&tcp_tuple).unwrap();
        assert_eq!(flow.fin, 3);
        assert_eq!(flow.idle(tcp_tuple), Duration::from_secs(30));
    }

    // 5. UDP keeps its 60s timeout even before any reverse reply.
    let mut udp = Vec::new();
    PacketBuilder::ipv4(A, B, 64)
        .udp(41001, 7455)
        .write(&mut udp, b"dgram")
        .unwrap();
    assert!(matches!(
        network.consume_member(&a, &udp, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(b_rx.try_recv().is_ok());
    let udp_tuple = Tuple {
        src: Ipv4Addr::from(A),
        dst: Ipv4Addr::from(B),
        sport: 41001,
        dport: 7455,
        proto: 17,
    };
    let state = network.state.lock();
    let udp_flow = state.flows.get(&udp_tuple).unwrap();
    assert!(!udp_flow.seen_reply);
    assert_eq!(udp_flow.idle(udp_tuple), Duration::from_secs(60));
}

#[test]
fn full_access_echo_and_online_peers_follow_live_grants() {
    use hickory_resolver::proto::{
        op::{Message, Query},
        rr::{Name, RData, RecordType},
    };
    let (_dir, center, a, b, c) = setup_three_peers();
    let net = Network::production(Some(r#"{"rules":[]}"#), None).unwrap();
    net.initialize(&center).unwrap();
    let (_ar, mut ar) = net.register(&a).unwrap();
    let (_br, mut br) = net.register(&b).unwrap();
    let (_cr, mut cr) = net.register(&c).unwrap();
    let mut req = Vec::new();
    PacketBuilder::ipv4(A, B, 64)
        .icmpv4_echo_request(77, 0)
        .write(&mut req, b"odd")
        .unwrap();
    let mut reply = Vec::new();
    PacketBuilder::ipv4(B, A, 64)
        .icmpv4_echo_reply(77, 0)
        .write(&mut reply, b"odd")
        .unwrap();
    let mut broken = req.clone();
    broken[30] ^= 1;
    assert!(parse(&broken).is_none());
    assert!(echo_key(&[3, 0, 252, 255, 0, 0, 0, 0]).is_none());
    assert!(net.consume(&a, &req, &center));
    assert!(br.try_recv().is_err());
    let spec = serde_json::from_value(serde_json::json!({"enabled":true,"groups":[],"rules":[
        {"from":b.id,"to":a.id,"full":true},
        {"from":a.id,"to":c.id,"tcp":[80]}]}))
    .unwrap();
    let revision = center
        .set_private_network_policy(net.snapshot(&center).revision, spec)
        .unwrap()
        .revision;
    let list = |who: &str, rev| {
        let mut q = Message::query();
        q.add_query(Query::query(
            Name::from_ascii("_peers.bifrost.internal.").unwrap(),
            RecordType::TXT,
        ));
        let payload = net
            .private_dns_payload(who, &q.to_vec().unwrap(), &center, rev)
            .unwrap();
        let msg = Message::from_vec(&payload).unwrap();
        let RData::TXT(t) = &msg.answers[0].data else {
            panic!()
        };
        assert_eq!(&*t.txt_data[0], b"BF1");
        (t.txt_data[1].to_vec(), t.txt_data[2].to_vec())
    };
    assert_eq!(list(&a.id, revision), (vec![3], vec![4]));
    assert_eq!(list(&c.id, revision), (vec![], vec![]));
    assert!(net.consume(&b, &reply, &center));
    assert!(ar.try_recv().is_err());
    assert!(net.consume(&a, &req, &center));
    let fwd = br.try_recv().unwrap();
    assert_eq!(fwd.bytes[8], 63);
    assert!(parse(&fwd.bytes).is_some());
    assert!(net.consume(&b, &reply, &center));
    assert_eq!(&ar.try_recv().unwrap().bytes[20..], &reply[20..]);
    assert!(net.consume(&b, &reply, &center));
    assert!(ar.try_recv().is_err());
    let mut other = Vec::new();
    PacketBuilder::ipv4(A, C, 64)
        .icmpv4_echo_request(0, 0)
        .write(&mut other, &[])
        .unwrap();
    net.consume(&a, &other, &center);
    assert!(cr.try_recv().is_err());
    net.consume(
        &a,
        &tcp_packet((A, 46555), (B, 60444), true, None, false, b""),
        &center,
    );
    assert!(br.try_recv().is_ok());
    let mut datagram = Vec::new();
    PacketBuilder::ipv4(B, A, 64)
        .udp(2388, 32789)
        .write(&mut datagram, b"hello")
        .unwrap();
    net.consume(&b, &datagram, &center);
    assert!(ar.try_recv().is_ok());
    let mut spec = net.snapshot(&center).spec();
    spec.rules.remove(0);
    let next = center.set_private_network_policy(revision, spec).unwrap();
    assert!(!net.still_allowed(&b, &fwd, &center));
    assert_eq!(list(&a.id, next.revision), (vec![], vec![4]));
    net.consume(&a, &req, &center);
    net.consume(&b, &datagram, &center);
    assert!(br.try_recv().is_err() && ar.try_recv().is_err());
}

#[test]
fn short_connections_release_peer_capacity_for_tcp_and_udp_under_pressure() {
    let (_dir, center, a, b, _) = setup_three_peers();
    let acl = format!(
        r#"{{"rules":[{{"from":"{}","to":"{}","tcp":[7455],"udp":[7455]}}]}}"#,
        a.id, b.id
    );
    let network = Network::new(&acl).unwrap();
    let (_ra, mut a_rx) = network.register(&a).unwrap();
    let (_rb, mut b_rx) = network.register(&b).unwrap();
    for i in 0..(2 * MAX_FLOWS_PER_PEER) {
        let local = (A, 40000 + i as u16);
        let remote = (B, 7455);
        for (source, rx, packet) in [
            (
                &a,
                &mut b_rx,
                tcp_packet(local, remote, true, None, false, &[]),
            ),
            (
                &b,
                &mut a_rx,
                tcp_packet(remote, local, true, Some(101), false, &[]),
            ),
        ] {
            network.consume_member(source, &packet, &center, &None);
            assert!(rx.try_recv().is_ok(), "connection {i}");
        }
        // Keep one established and one half-closed socket across the burst.
        if i > 0 {
            let fin = tcp_packet(local, remote, false, Some(101), true, &[]);
            network.consume_member(&a, &fin, &center, &None);
            b_rx.try_recv().unwrap();
        }
        if i > 1 {
            let fin = tcp_packet(remote, local, false, Some(102), true, &[]);
            network.consume_member(&b, &fin, &center, &None);
            a_rx.try_recv().unwrap();
        }
    }
    let mut udp = Vec::new();
    PacketBuilder::ipv4(A, B, 64)
        .udp(53000, 7455)
        .write(&mut udp, b"ping")
        .unwrap();
    network.consume_member(&a, &udp, &center, &None);
    b_rx.try_recv().unwrap();
    let state = network.state.lock();
    assert_eq!(state.flows.len(), MAX_FLOWS_PER_PEER);
    for port in [40000, 40001, 40000 + 2 * MAX_FLOWS_PER_PEER as u16 - 1] {
        assert!(state.flows.keys().any(|key| key.sport == port));
    }
}

#[test]
fn global_pressure_reclaims_only_after_delivery_has_been_queued() {
    let (_dir, center, a, b, c) = setup_three_peers();
    let acl = format!(
        r#"{{"rules":[{{"from":"{}","to":"{}","tcp":[7455]}},{{"from":"{}","to":"{}","tcp":[7455]}}]}}"#,
        a.id, b.id, a.id, c.id
    );
    let network = Network::new(&acl).unwrap();
    let (_ra, _a_rx) = network.register(&a).unwrap();
    let (_rb, mut b_rx) = network.register(&b).unwrap();
    let (_rc, mut c_rx) = network.register(&c).unwrap();
    let syn = tcp_packet((A, 40000), (B, 7455), true, None, false, &[]);
    network.consume_member(&a, &syn, &center, &None);
    b_rx.try_recv().unwrap();
    let closed = {
        let mut state = network.state.lock();
        let (&key, flow) = state.flows.iter().next().unwrap();
        let (revision, to) = (flow.policy_revision, flow.to);
        for i in 1..MAX_FLOWS {
            state.flows.insert(
                Tuple {
                    sport: i as u16,
                    ..key
                },
                Flow {
                    from: 100 + (i / MAX_FLOWS_PER_PEER) as u64,
                    to,
                    policy_revision: revision,
                    ha: None,
                    last: Instant::now(),
                    fin: if i == 1 { 3 } else { 0 },
                    seen_reply: true,
                },
            );
        }
        Tuple { sport: 1, ..key }
    };
    b_rx.close();
    let next = tcp_packet((A, 40001), (B, 7455), true, None, false, &[]);
    network.consume_member(&a, &next, &center, &None);
    assert!(network.state.lock().flows.contains_key(&closed));
    let allowed = tcp_packet((A, 40002), (C, 7455), true, None, false, &[]);
    network.consume_member(&a, &allowed, &center, &None);
    c_rx.try_recv().unwrap();
    let state = network.state.lock();
    assert_eq!(state.flows.len(), MAX_FLOWS);
    assert!(!state.flows.contains_key(&closed));
}

#[test]
fn confirmed_tcp_borrows_idle_capacity_without_raising_pending_limit() {
    let (_dir, center, a, b, _) = setup_three_peers();
    let acl = format!(
        r#"{{"rules":[{{"from":"{}","to":"{}","tcp":[7455]}}]}}"#,
        a.id, b.id
    );
    let network = Network::new(&acl).unwrap();
    let (_ra, mut ar) = network.register(&a).unwrap();
    let (_rb, mut br) = network.register(&b).unwrap();
    let syn = |p| tcp_packet((A, p), (B, 7455), true, None, false, &[]);
    for port in 40000..40257 {
        network.consume(&a, &syn(port), &center);
        br.try_recv().unwrap();
        if port == 40000 {
            network.consume(
                &b,
                &tcp_packet((B, 7455), (A, port), true, Some(101), false, &[]),
                &center,
            );
            ar.try_recv().unwrap();
        }
    }
    network.consume(&a, &syn(40257), &center);
    assert!(br.is_empty());
    assert_eq!(a.wireguard_status().data_plane["syn_backpressure"], 1);
    network.consume(
        &b,
        &tcp_packet((B, 7455), (A, 40001), true, Some(101), false, &[]),
        &center,
    );
    network.consume(&a, &syn(40257), &center);
    br.try_recv().unwrap();
}

#[test]
fn reused_port_is_not_reclaimed_as_a_closed_flow() {
    let (_dir, center, a, b, _) = setup_three_peers();
    let acl = format!(
        r#"{{"rules":[{{"from":"{}","to":"{}","tcp":[7455]}}]}}"#,
        a.id, b.id
    );
    let network = Network::new(&acl).unwrap();
    let (_ra, mut ar) = network.register(&a).unwrap();
    let (_rb, mut br) = network.register(&b).unwrap();
    let src = (A, 40000);
    let dst = (B, 7455);
    let syn = tcp_packet(src, dst, true, None, false, &[]);
    let key = parse(&syn).unwrap().tuple;
    for (source, rx, data) in [
        (&a, &mut br, syn.clone()),
        (
            &b,
            &mut ar,
            tcp_packet(dst, src, true, Some(101), false, &[]),
        ),
    ] {
        network.consume(source, &data, &center);
        rx.try_recv().unwrap();
    }
    network.consume(
        &a,
        &tcp_packet(src, dst, false, Some(101), true, &[]),
        &center,
    );
    br.try_recv().unwrap();
    network.consume(
        &b,
        &tcp_packet(dst, src, false, Some(102), true, &[]),
        &center,
    );
    ar.try_recv().unwrap();
    assert_eq!(network.state.lock().flows[&key].fin, 3);
    network.consume(&a, &syn, &center);
    br.try_recv().unwrap();
    {
        let state = network.state.lock();
        let flow = &state.flows[&key];
        assert_eq!(flow.fin, 0);
        assert!(!flow.seen_reply);
    }
    network.consume(
        &b,
        &tcp_packet(dst, src, true, Some(101), false, &[]),
        &center,
    );
    ar.try_recv().unwrap();
    for port in 40001..40257 {
        network.consume(
            &a,
            &tcp_packet((A, port), dst, true, None, false, &[]),
            &center,
        );
        br.try_recv().unwrap();
    }
    network.consume(
        &b,
        &tcp_packet(dst, src, false, Some(101), false, b"reply"),
        &center,
    );
    assert_eq!(&ar.try_recv().unwrap().bytes[40..], b"reply");
}

#[test]
fn confirmed_table_defers_a_syn_until_a_closed_slot_is_available() {
    let (_dir, center, a, b, _) = setup_three_peers();
    let acl = format!(
        r#"{{"rules":[{{"from":"{}","to":"{}","tcp":[7455]}}]}}"#,
        a.id, b.id
    );
    let network = Network::new(&acl).unwrap();
    let (_ra, _ar) = network.register(&a).unwrap();
    let (_rb, mut br) = network.register(&b).unwrap();
    let syn = |p| tcp_packet((A, p), (B, 7455), true, None, false, &[]);
    network.consume(&a, &syn(40000), &center);
    br.try_recv().unwrap();
    let limit = MAX_FLOWS / 4 + MAX_FLOWS_PER_PEER;
    let key = parse(&syn(40000)).unwrap().tuple;
    {
        let mut state = network.state.lock();
        let first = state.flows.get_mut(&key).unwrap();
        first.seen_reply = true;
        let (from, to, policy_revision) = (first.from, first.to, first.policy_revision);
        for sport in 1..limit as u16 {
            state.flows.insert(
                Tuple { sport, ..key },
                Flow {
                    from,
                    to,
                    policy_revision,
                    ha: None,
                    last: Instant::now(),
                    fin: 0,
                    seen_reply: true,
                },
            );
        }
    }
    let next = syn(40001);
    assert!(matches!(
        network.consume_member(&a, &next, &center, &None),
        ConsumeOutcome::Consumed
    ));
    assert!(br.is_empty());
    assert_eq!(a.wireguard_status().data_plane["syn_backpressure"], 1);
    assert!(!network
        .state
        .lock()
        .flows
        .contains_key(&parse(&next).unwrap().tuple));
    network.state.lock().flows.get_mut(&key).unwrap().fin = 3;
    network.consume(&a, &next, &center);
    br.try_recv().unwrap();
    let state = network.state.lock();
    assert_eq!(state.flows.len(), limit);
    assert!(!state.flows.contains_key(&key));
}
