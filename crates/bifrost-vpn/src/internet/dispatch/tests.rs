use super::*;
use crate::tunnel::Link;
use bifrost_proxy::vpn_egress::Transport;
use etherparse::PacketBuilder;
use hickory_proto::{
    op::Query,
    rr::{rdata::A, Name, RData, Record, RecordType},
};
use serde_json::{json, Value};
use tokio::{io::duplex, net::TcpListener};

async fn fixture(mode: &str, dns: Value) -> Exit {
    let server = "127.0.0.1:1".parse().unwrap();
    let index = routes::uplink(server).unwrap();
    let gateway = Client::new(
        server,
        "localhost".into(),
        "test".into(),
        None,
        Transport::Trojan,
        Uplink {
            index,
            bind: routes::pin_udp,
            tcp: |s, i, v| routes::bind(&socket2::SockRef::from(s), i, v),
        },
    );
    let mut cfg = json!({
        "outbounds":[{"type":"direct","tag":"local"},{"type":"trojan","tag":"proxy"}],
        "route":{"final":"local","rule_set":[{"type":"inline","tag":"blocked","rules":[{"domain":["blocked.test"]}]}],
        "rules":[{"rule_set":"blocked","action":"reject"},{"domain":"proxy.test","outbound":"proxy"}]}
    });
    if !dns.is_null() {
        cfg["dns"] = dns;
    }
    let plan = Arc::new(policy::Plan::parse(&cfg).unwrap());
    let snapshot = std::sync::RwLock::new(plan.load(&gateway).await.unwrap());
    Exit {
        plane: Default::default(),
        protocol: "trojan",
        gateway,
        plan,
        snapshot,
        mode: mode.into(),
        has_private: false,
        names: Default::default(),
        index,
        policy: routes::Split::new(mode == "smart", vec![]).unwrap(),
    }
}

fn question() -> Vec<u8> {
    let mut msg = Message::query();
    msg.add_query(Query::query(
        Name::from_ascii("policy.test.").unwrap(),
        RecordType::A,
    ));
    msg.to_vec().unwrap()
}

fn fake() -> Value {
    json!({"servers":[{"type":"fakeip","tag":"fake","inet4_range":"198.18.0.0/15","inet6_range":"2001:2::/48"}],"final":"fake"})
}

#[tokio::test]
async fn precedence_and_fail_closed() {
    let meter = flows::Meter::default();
    let mut exit = fixture("smart", Value::Null).await;
    let cn = "223.5.5.5:443".parse().unwrap();
    let outside = "192.0.2.1:443".parse().unwrap();
    let unknown = "198.19.1.2:443".parse().unwrap();
    assert!(exit.decision(cn, "tcp", "").unwrap());
    assert!(!exit.decision(outside, "udp", "").unwrap());
    assert!(!exit.decision(cn, "tcp", "proxy.test").unwrap());
    assert!(exit.decision(unknown, "tcp", "").is_err());
    assert!(!exit.decision(unknown, "tcp", "proxy.test").unwrap());
    exit.mode = "global".into();
    assert!(!exit.decision(cn, "tcp", "").unwrap());
    assert_eq!(
        exit.decision(cn, "udp", "blocked.test").unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(!public(Ipv4Addr::LOCALHOST.into()));
    assert!(!public(DNS.into()));
    assert!(!public(Ipv4Addr::BROADCAST.into()));
    assert!(public(outside.ip()));
    let (tx, rx) = mpsc::channel(1);
    let (back, _) = mpsc::channel(1);
    drop(tx);
    assert!(exit.udp(unknown, rx, back, &meter).await.is_err());
}

#[tokio::test]
async fn stream_and_datagram_use_pinned_loopback() {
    let exit = Arc::new(fixture("profile", Value::Null).await);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let log = flows::Journal::default();
    let meter = log.begin(addr, addr, "TCP", "trojan");
    let (mut app, stream) = duplex(64);
    let client = async {
        app.write_all(b"abc").await.unwrap();
        app.shutdown().await.unwrap();
        let mut bytes = Vec::new();
        app.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"reply");
    };
    let server = async {
        let (mut conn, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        conn.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"abc");
        conn.write_all(b"reply").await.unwrap();
    };
    timeout(Duration::from_secs(5), async {
        let (r, _, _) = tokio::join!(exit.tcp(stream, addr, &meter), client, server);
        r.unwrap();
    })
    .await
    .unwrap();
    let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dst = socket.local_addr().unwrap();
    let (send, mut replies) = mpsc::channel(1);
    drop(meter);
    let row = log.snapshot().pop().unwrap();
    assert_eq!(
        (row.route.as_str(), row.up, row.down, row.open),
        ("Direct", 3, 5, false)
    );
    let (tx, worker) = relay(exit, addr, dst, send, log.begin(addr, dst, "UDP", "trojan"));
    let relay = tokio::spawn(worker);
    timeout(Duration::from_secs(5), async {
        for data in [b"one", b"two"] {
            assert!(tx.queue(data.to_vec()));
            let mut bytes = [0; 16];
            let (n, src) = socket.recv_from(&mut bytes).await.unwrap();
            assert_eq!(&bytes[..n], data);
            socket.send_to(&bytes[..n], src).await.unwrap();
            assert_eq!(replies.recv().await.unwrap(), (data.to_vec(), dst, addr));
        }
        drop(tx);
        relay.await.unwrap().unwrap();
        let row = log.snapshot().pop().unwrap();
        assert_eq!(
            (row.route.as_str(), row.up, row.down, row.open),
            ("Direct", 6, 6, false)
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn dns_across_tcp_udp_and_reverse_cache() {
    let meter = flows::Meter::default();
    let exit = fixture("profile", fake()).await;
    let dst = "192.0.2.1:53".parse().unwrap();
    let q = question();
    assert!(exit.resolve(dst, vec![0]).await.is_err());
    assert!(exit
        .resolve(dst, Message::query().to_vec().unwrap())
        .await
        .is_err());
    let (mut app, stream) = duplex(1024);
    let tcp = async {
        app.write_u16(q.len() as u16).await.unwrap();
        app.write_all(&q).await.unwrap();
        let mut reply = vec![0; app.read_u16().await.unwrap() as usize];
        app.read_exact(&mut reply).await.unwrap();
        app.shutdown().await.unwrap();
        reply
    };
    let (r, reply) = tokio::join!(exit.tcp(stream, dst, &meter), tcp);
    assert_eq!(r.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(Message::from_vec(&reply).unwrap().answers.len(), 1);
    let (tx, rx) = mpsc::channel(2);
    let (send, mut replies) = mpsc::channel(2);
    tx.send(vec![0]).await.unwrap();
    tx.send(q.clone()).await.unwrap();
    drop(tx);
    exit.udp(dst, rx, send, &meter).await.unwrap();
    assert_eq!(replies.recv().await.unwrap(), reply);
    assert!(replies.recv().await.is_none());

    let private=fixture("profile",json!({"servers":[{"type":"udp","tag":"p","server":"10.77.0.1","server_port":53}],"final":"p"})).await;
    assert!(private.resolve(dst, q.clone()).await.is_err());
    let system = fixture("profile", Value::Null).await;
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    let ip = Ipv4Addr::new(192, 0, 2, 11);
    let server = async {
        let mut bytes = [0; 512];
        let (n, peer) = sock.recv_from(&mut bytes).await.unwrap();
        let mut reply = Message::from_vec(&bytes[..n]).unwrap();
        reply.metadata.message_type = MessageType::Response;
        reply.add_answer(Record::from_rdata(
            Name::from_ascii("policy.test.").unwrap(),
            60,
            RData::A(A(ip)),
        ));
        sock.send_to(&reply.to_vec().unwrap(), peer).await.unwrap();
    };
    timeout(Duration::from_secs(5), async {
        let (answer, _) = tokio::join!(system.resolve(addr, q), server);
        assert!(answer.is_ok());
    })
    .await
    .unwrap();
    assert_eq!(
        system.names.lookup(ip.into()).as_deref(),
        Some("policy.test")
    );
}

struct Memory(UdpSocket);
impl Link for Memory {
    async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.recv(buf).await
    }
    async fn write(&self, buf: &[u8]) -> io::Result<()> {
        self.0.send(buf).await.map(drop)
    }
}
#[tokio::test]
async fn userspace_stack_separates_private_and_dns_frames() {
    let exit = Arc::new(fixture("profile", fake()).await);
    let dev = Memory(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let app = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    dev.0.connect(app.local_addr().unwrap()).await.unwrap();
    app.connect(dev.0.local_addr().unwrap()).await.unwrap();
    let (tx, rx) = mpsc::channel(8);
    let private = Private {
        dev: &dev,
        rx: Mutex::new(rx),
    };
    let journal = flows::Journal::default();
    let scenario = async {
        let mut buf = [0; 1500];
        let mut frame = vec![];
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 4], 64)
            .udp(12345, 7455)
            .write(&mut frame, b"private")
            .unwrap();
        app.send(&frame).await.unwrap();
        let n = private.read(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], frame);
        private.write(&frame).await.unwrap();
        let n = app.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], frame);
        frame.clear();
        PacketBuilder::ipv4([198, 18, 0, 1], [192, 0, 2, 1], 64)
            .udp(22334, 53)
            .write(&mut frame, &question())
            .unwrap();
        app.send(&frame).await.unwrap();
        let n = app.recv(&mut buf).await.unwrap();
        let rows = journal.snapshot();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].route, "DNS");
        assert_eq!(rows[0].up, question().len() as u64);
        assert_eq!(rows[0].down, (n - 28) as u64);
        assert_eq!(&buf[12..16], &[192, 0, 2, 1]);
        assert_eq!(Message::from_vec(&buf[28..n]).unwrap().answers.len(), 1);
        frame.clear();
        PacketBuilder::ipv4([198, 18, 0, 1], [192, 0, 2, 1], 64)
            .tcp(22335, 53, 100, 2048)
            .syn()
            .write(&mut frame, b"")
            .unwrap();
        app.send(&frame).await.unwrap();
        let n = app.recv(&mut buf).await.unwrap();
        assert!(n >= 40);
        assert_eq!(buf[33] & 0x12, 0x12);
    };
    tokio::select! {
        r=flows::CURRENT.scope(journal.clone(),super::super::forward(&dev,exit,tx))=>panic!("unexpected exit {r:?}"),
        r=timeout(Duration::from_secs(5),scenario)=>r.unwrap()
    }
}

#[tokio::test]
async fn invalid_gateway_stops_before_adapter_creation() {
    let folder = tempfile::tempdir().unwrap();
    let mut p = crate::tests::test_profile();
    p.gateway = None;
    let result =
        super::super::connect(folder.path(), p, &Options::default(), "smart", vec![]).await;
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("supported gateway"));
    let mut p = crate::tests::test_profile();
    p.gateway = crate::gateway::Gateway::extract(&[json!({
        "type":"trojan","tag":"proxy","server":"127.0.0.1","server_port":12003,"password":"test","tls":{"enabled":true}
    })]);
    p.host = "other.test".into();
    p.detour = false;
    let error = Exit::open(
        &mut p,
        routes::Split::new(false, vec![]).unwrap(),
        "profile",
    )
    .await
    .err()
    .unwrap();
    assert!(error.to_string().contains("shared gateway host"));
}

#[tokio::test]
async fn reject_mismatched_dns_replies_and_unresolved_domains() {
    let meter = flows::Meter::default();
    let exit = fixture("profile", fake()).await;
    let mut msg = Message::from_vec(&question()).unwrap();
    let query = msg.clone();
    msg.metadata.message_type = MessageType::Response;
    msg.metadata.id = msg.metadata.id.wrapping_add(1);
    assert!(exit
        .names
        .observe(&query, "policy.test", &msg.to_vec().unwrap())
        .is_err());
    let (stream, mut peer) = duplex(256);
    peer.write_all(b"GET / HTTP/1.1\r\nHost: blocked.test\r\n\r\n")
        .await
        .unwrap();
    peer.shutdown().await.unwrap();
    let error = timeout(
        Duration::from_secs(3),
        exit.tcp(stream, "192.0.2.1:80".parse().unwrap(), &meter),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
}

#[tokio::test]
async fn logical_rules_match_ipv6_private_ranges() {
    let mut exit = fixture("profile", Value::Null).await;
    exit.plan=Arc::new(policy::Plan::parse(&json!({"route":{"rules":[
        {"type":"logical","mode":"or","rules":[{"ip_is_private":true},{"port":8080}],"action":"reject"}
    ]}})).unwrap());
    for dst in ["[fd77::1]:443", "[fe80::1]:443", "[2001:db8::1]:8080"] {
        assert!(exit.decision(dst.parse().unwrap(), "tcp", "").is_err());
    }
    assert!(!exit
        .decision("[2001:db8::1]:443".parse().unwrap(), "tcp", "")
        .unwrap());
}

// Driven by test_native_vpn.py. Only the adapter side is in memory. Use the
// exported profile, encrypted transport, real echo targets and manager API.
#[tokio::test]
#[ignore = "requires the isolated Bifrost gateway and collector"]
async fn encrypted_flow_accounting() {
    let mut profile = profile::parse(&std::fs::read("flow.bpf").unwrap()).unwrap();
    let exit = Arc::new(
        Exit::open(
            &mut profile,
            routes::Split::new(false, vec![]).unwrap(),
            "global",
        )
        .await
        .unwrap(),
    );
    let journal = flows::Journal::default();
    let src = "10.77.0.2:34567".parse().unwrap();
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let exercise = async {
        let (mut app, stream) = duplex(512);
        let flow = flows::Meter::start(src, addr, "TCP", exit.protocol);
        let client = async {
            app.write_all(&[3; 3073]).await.unwrap();
            let mut data = [0; 8193];
            app.read_exact(&mut data).await.unwrap();
            assert_eq!(data, [4; 8193]);
            app.shutdown().await.unwrap();
        };
        let server = async {
            let (mut io, _) = tcp.accept().await.unwrap();
            let mut data = [0; 3073];
            io.read_exact(&mut data).await.unwrap();
            assert_eq!(data, [3; 3073]);
            io.write_all(&[4; 8193]).await.unwrap();
            io.shutdown().await.unwrap();
        };
        let (result, _, _) = tokio::join!(exit.tcp(stream, addr, &flow), client, server);
        result.unwrap();
        drop(flow);
        let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = sock.local_addr().unwrap();
        let (send, mut replies) = mpsc::channel(1);
        let flow = flows::Meter::start(src, target, "UDP", exit.protocol);
        let (tx, worker) = relay(exit, src, target, send, flow);
        let worker = tokio::spawn(worker);
        for i in [1, 2] {
            assert!(tx.queue(vec![i; 37]));
            let mut buf = [0; 128];
            let (n, peer) = sock.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[..n], &[i; 37]);
            sock.send_to(&[i; 91], peer).await.unwrap();
            let (data, from, to) = replies.recv().await.unwrap();
            assert_eq!((data, from, to), (vec![i; 91], target, src));
        }
        drop(tx);
        worker.await.unwrap().unwrap();
        std::fs::write("ports.tmp", format!("{} {}", addr.port(), target.port())).unwrap();
        std::fs::rename("ports.tmp", "ports").unwrap();
        while !Path::new("verified").exists() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::select! {
        _=control::manager::serve_journal(Path::new("data/vpn"),journal.clone())=>panic!("collector exited"),
        r=timeout(Duration::from_secs(30),flows::CURRENT.scope(journal, exercise))=>r.unwrap()
    }
}

#[tokio::test]
async fn blocked_tun_write_does_not_stall_ingress() {
    struct Blocked {
        rx: Mutex<mpsc::Receiver<Vec<u8>>>,
        writing: tokio::sync::Notify,
    }
    impl Link for Blocked {
        async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
            let packet = self.rx.lock().await.recv().await.unwrap();
            buf[..packet.len()].copy_from_slice(&packet);
            Ok(packet.len())
        }
        async fn write(&self, _: &[u8]) -> io::Result<()> {
            self.writing.notify_one();
            std::future::pending().await
        }
    }
    let exit = Arc::new(fixture("profile", fake()).await);
    let (send, rx) = mpsc::channel(1);
    let dev = Blocked {
        rx: Mutex::new(rx),
        writing: Default::default(),
    };
    let (tx, mut private) = mpsc::channel(1);
    let scenario = async {
        let mut dns = vec![];
        PacketBuilder::ipv4([198, 18, 0, 1], [192, 0, 2, 1], 64)
            .udp(20000, 53)
            .write(&mut dns, &question())
            .unwrap();
        send.send(dns).await.unwrap();
        dev.writing.notified().await;
        let mut packet = vec![];
        PacketBuilder::ipv4([10, 77, 0, 2], [10, 77, 0, 4], 64)
            .udp(20001, 7455)
            .write(&mut packet, b"private")
            .unwrap();
        send.send(packet.clone()).await.unwrap();
        assert_eq!(private.recv().await.unwrap(), packet);
        send.send(Vec::new()).await.unwrap();
    };
    let (result, ()) = timeout(Duration::from_secs(2), async {
        tokio::join!(super::super::forward(&dev, exit, tx), scenario)
    })
    .await
    .expect("blocked output stalled the adapter reader or shutdown");
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
}

#[tokio::test]
async fn udp_pressure_is_bounded_and_isolated() {
    let exit = Arc::new(fixture("profile", fake()).await);
    let src = "198.18.0.1:45678".parse().unwrap();
    let dst = "192.0.2.1:53".parse().unwrap();
    let (out, mut replies) = mpsc::channel(1);
    let log = flows::Journal::default();
    let (sender, worker) = relay(
        exit.clone(),
        src,
        dst,
        out,
        log.begin(src, dst, "UDP", "test"),
    );
    let query = question();
    for _ in 0..32 {
        assert!(sender.queue(query.clone()));
    }
    assert!(!sender.queue(vec![0; 128]));
    let task = tokio::spawn(worker);
    let drops = &exit.plane.udp_full;
    timeout(Duration::from_secs(3), async {
        while drops.load(std::sync::atomic::Ordering::Relaxed) != 31 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let (response, _, _) = replies.try_recv().unwrap();
    let row = log.snapshot().pop().unwrap();
    assert_eq!(row.up, 32 * query.len() as u64);
    assert_eq!(row.down, response.len() as u64);
    drop(sender);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn tcp_syn_retries_and_full_queues_do_not_allocate_more_stacks() {
    use std::sync::atomic::Ordering::Relaxed;
    let exit = Arc::new(fixture("profile", fake()).await);
    let mut pool = local_tcp::Pool::default();
    let (out, _rx) = mpsc::channel(1);
    let key = (
        "198.18.0.1:3000".parse().unwrap(),
        "192.0.2.1:53".parse().unwrap(),
    );
    let mut syn = Vec::new();
    PacketBuilder::ipv4([198, 18, 0, 1], [192, 0, 2, 1], 64)
        .tcp(3000, 53, 100, 4096)
        .syn()
        .write(&mut syn, &[])
        .unwrap();
    // No await on the current-thread executor until the queues fill.
    pool.forward(key, false, &[], &exit, &out);
    assert_eq!(exit.plane.tcp_admitted.load(Relaxed), 0);
    for _ in 0..2 {
        pool.forward(key, true, &syn, &exit, &out);
    }
    assert_eq!(exit.plane.tcp_admitted.load(Relaxed), 1);
    for _ in 0..64 {
        pool.forward(key, false, &[], &exit, &out);
    }
    assert_eq!(exit.plane.tcp_full.load(Relaxed), 1);
    for port in 3001..=4024 {
        let mut src = key.0;
        src.set_port(port);
        pool.forward((src, key.1), true, &syn, &exit, &out);
    }
    assert_eq!(exit.plane.tcp_admitted.load(Relaxed), 1024);
    assert_eq!(exit.plane.flow_limit.load(Relaxed), 1);
}
