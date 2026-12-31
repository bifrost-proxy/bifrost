use super::*;
use crate::tunnel::Link;
use bifrost_proxy::vpn_egress::Transport;
use bifrost_proxy::vpn_egress::Uplink;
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
        gateway: Some(Arc::new(gateway)),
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
    json!({"servers":[{"type":"fakeip","tag":"fake","inet4_range":"198.18.0.0/15","inet6_range":"2001:2::/48"},{"type":"local","tag":"system"}],"final":"system","rules":[{"query_type":["A","AAAA"],"server":"fake"}]})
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
        r=flows::CURRENT.scope(journal.clone(),super::super::forward(&dev,exit,tx,crate::MTU,None))=>panic!("unexpected exit {r:?}"),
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

#[tokio::test]
async fn encrypted_exit_and_wireguard_detour_stop_when_disabled() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = json!({"type":"shadowsocks","tag":"entry","server":"127.0.0.1","server_port":listener.local_addr().unwrap().port(),"method":"aes-256-gcm","password":"test-secret"});
    let mut cfg = json!({"outbounds":[node,{"type":"selector","tag":"main","outbounds":["entry"]}],"route":{"final":"main"}});
    let mut p = profile::parse(&serde_json::to_vec(&cfg).unwrap()).unwrap();
    let target = "127.0.0.1:9876".parse().unwrap();
    let status = preview(&mut p, target, "app.test", "tcp").await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&status).unwrap()["path"],
        json!(["entry"])
    );
    let exit = Exit::open(
        &mut p,
        routes::Split::new(false, vec![]).unwrap(),
        "profile",
    )
    .await
    .unwrap();
    let path = exit
        .path(exit.destination(target, "tcp", "").unwrap())
        .unwrap();
    exit.open_tcp(&path, target, "app.test").await.unwrap();
    let (_send, rx) = mpsc::channel(2);
    let (back, _recv) = mpsc::channel(2);
    p.detour_index = Some(1);
    let bridge = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    p.port = 9876;
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(30)).await;
        p.plan.change("/rules/node/0/false").unwrap();
    };
    let meter = flows::Meter::start(target, target, "UDP", exit.protocol);
    let (a, b, _) = timeout(
        Duration::from_secs(3),
        Box::pin(async {
            tokio::join!(
                Box::pin(detour(&p, bridge)),
                Box::pin(exit.udp(target, rx, back, &meter)),
                cancel
            )
        }),
    )
    .await
    .unwrap();
    assert_eq!(a.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
    assert_eq!(b.unwrap_err().kind(), io::ErrorKind::ConnectionAborted);
    cfg["outbounds"][0]["detour"] = json!("main");
    assert!(profile::parse(&serde_json::to_vec(&cfg).unwrap()).is_err());
}

#[tokio::test]
async fn provisioning_is_transactional_and_every_stack_is_polled() {
    use crate::tunnel::Device;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex as StdMutex,
    };
    static OPEN: AtomicUsize = AtomicUsize::new(0);
    static EVENTS: StdMutex<Vec<(String, String, bool)>> = StdMutex::new(vec![]);
    struct TestLink(usize);
    impl Link for TestLink {
        async fn read(&self, _: &mut [u8]) -> io::Result<usize> {
            if self.0 == 0 {
                std::future::pending().await
            } else {
                Err(io::ErrorKind::ConnectionReset.into())
            }
        }
        async fn write(&self, _: &[u8]) -> io::Result<()> {
            Ok(())
        }
    }
    impl Device for TestLink {
        fn create(_: tun_rs::DeviceBuilder) -> io::Result<Self> {
            Ok(Self(OPEN.fetch_add(1, Ordering::SeqCst)))
        }
        fn add_private(&self, _: Ipv4Addr) -> io::Result<()> {
            Err(io::ErrorKind::Unsupported.into())
        }
        fn inspect(&self) -> io::Result<(String, u16, Vec<IpAddr>)> {
            Ok(match self.0 {
                0 => (
                    "bfrTestA".into(),
                    1380,
                    vec!["172.19.1.1".parse().unwrap(), "fd11::1".parse().unwrap()],
                ),
                _ => ("bfrTestB".into(), 1400, vec!["172.20.1.1".parse().unwrap()]),
            })
        }
    }
    fn apply(dev: &str, net: &str, add: bool) -> io::Result<()> {
        EVENTS
            .lock()
            .unwrap()
            .push((dev.to_owned(), net.to_owned(), add));
        Ok(())
    }
    let dir = tempfile::tempdir().unwrap();
    let mut p = crate::tests::test_profile();
    p.keys = None;
    p.ip = "172.19.1.1".parse().unwrap();
    p.uplink = Some(1);
    let v = json!({"inbounds":[
        {"type":"tun","interface_name":"bfrTestA","address":["172.19.1.1/30","fd11::1/126"],"mtu":1380,"auto_route":true,"route_address":"203.0.113.40/32"},
        {"type":"tun","interface_name":"bfrTestB","address":"172.20.1.1/30","mtu":1400,"auto_route":true,"route_address":"203.0.113.44/32"}
    ]});
    p.plan = Arc::new(policy::Plan::parse(&v).unwrap());
    let exit = Arc::new(fixture("profile", fake()).await);
    let result = timeout(
        Duration::from_secs(3),
        super::super::run_adapters::<TestLink>(dir.path(), &p, &Options::default(), exit, apply),
    )
    .await
    .unwrap();
    assert_eq!(result.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
    assert!(!dir.path().join("session.json").exists());
    let events = EVENTS.lock().unwrap().clone();
    assert_eq!(events.len(), 4);
    for (name, net, add) in &events[..2] {
        assert!(*add);
        assert!(events[2..].contains(&(name.clone(), net.clone(), false)));
    }
    let first = &p.plan.adapters[0];
    assert!(
        tunnel::adapter_for::<TestLink>(p.ip, true, Some(first), p.mtu, false)
            .await
            .is_err()
    );
    drop(routes::Routes::install("test".into(), None, apply).unwrap());
    assert_eq!(EVENTS.lock().unwrap().len(), 12);
}

#[tokio::test]
async fn dns_rules_emit_static_and_refused_responses_and_cache_only_answers() {
    let dst = "192.0.2.1:53".parse().unwrap();
    let q = question();
    let static_hosts =
        json!({"type":"hosts","tag":"hosts","predefined":{"policy.test":"192.0.2.99"}});
    let exit = fixture("profile", json!({"servers":[static_hosts]})).await;
    let reply = Message::from_vec(&exit.resolve(dst, q.clone()).await.unwrap()).unwrap();
    assert_eq!(reply.answers.len(), 1);
    let ip = "192.0.2.99".parse().unwrap();
    assert_eq!(exit.names.lookup(ip).as_deref(), Some("policy.test"));
    let denied=fixture("profile",json!({"servers":[static_hosts],"rules":[{"action":"reject","domain_regex":"^policy[.]test$"}]})).await;
    let r = Message::from_vec(&denied.resolve(dst, q).await.unwrap()).unwrap();
    assert_eq!(
        r.metadata.response_code,
        hickory_proto::op::ResponseCode::Refused
    );
    assert!(r.answers.is_empty() && denied.names.lookup(ip).is_none());
}

#[tokio::test]
async fn verify_dns_stream_framing_and_failed_tls_does_not_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut exit = fixture(
        "profile",
        json!({"servers":[{"type":"local","tag":"test"}]}),
    )
    .await;
    let q = question();
    let expected = policy::dns::local(
        &Message::from_vec(&q).unwrap(),
        &["192.0.2.8".parse().unwrap()],
        false,
    )
    .unwrap();
    let dest = "192.0.2.1:53".parse().unwrap();
    Arc::get_mut(&mut exit.plan).unwrap().dns = policy::dns::Config::for_test(Resolver::Tcp(addr));
    let (result, ()) = tokio::join!(exit.resolve(dest, q.clone()), async {
        let mut stream = listener.accept().await.unwrap().0;
        let mut data = vec![0; stream.read_u16().await.unwrap() as usize];
        stream.read_exact(&mut data).await.unwrap();
        assert_eq!(data, q);
        stream.write_u16(expected.len() as u16).await.unwrap();
        stream.write_all(&expected).await.unwrap();
    });
    assert_eq!(result.unwrap(), expected);
    Arc::get_mut(&mut exit.plan).unwrap().dns =
        policy::dns::Config::for_test(Resolver::Tls(addr, "resolver.test".into(), None));
    let (result, _) = tokio::join!(exit.resolve(dest, q.clone()), async {
        let mut stream = listener.accept().await.unwrap().0;
        assert_eq!(stream.read_u8().await.unwrap(), 22);
        stream.shutdown().await.unwrap();
    });
    assert!(result.is_err());
    let udp = UdpSocket::bind(addr).await.unwrap();
    Arc::get_mut(&mut exit.plan).unwrap().dns = policy::dns::Config::for_test(Resolver::Udp(addr));
    let (result, ()) = tokio::join!(exit.resolve(dest, q.clone()), async {
        let mut data = [0; 512];
        let (n, peer) = udp.recv_from(&mut data).await.unwrap();
        assert_eq!(&data[..n], q);
        udp.send_to(&expected, peer).await.unwrap();
    });
    assert_eq!(result.unwrap(), expected);
}

#[tokio::test]
async fn direct_profile_requires_explicit_outbounds_and_no_remote_dependency() {
    for outbounds in [json!([]), json!([{"tag":"local","type":"direct"}])] {
        let cfg = json!({"outbounds":outbounds,"route":{"rule_set":[{"type":"inline","tag":"blocked","rules":[{"domain":"blocked.test"}]}],"rules":[{"rule_set":"blocked","action":"reject"}]}});
        let p = profile::parse(cfg.to_string().as_bytes()).unwrap();
        assert!(p.gateway.is_none() && p.keys.is_none());
        let snap = p.plan.load_from(None).await.unwrap();
        assert_eq!(snap.len(), 1);
        let mut exit = fixture("profile", Value::Null).await;
        exit.plan = p.plan;
        exit.gateway = None;
        *exit.snapshot.write().unwrap() = snap;
        let dst = "203.0.113.1:1234".parse().unwrap();
        assert!(exit.decision(dst, "tcp", "").unwrap());
        assert!(exit.decision(dst, "udp", "blocked.test").is_err());
    }
    for cfg in [
        json!({}),
        json!({"outbounds":[{"type":"unknown"}]}),
        json!({"outbounds":[],"route":{"rule_set":[{"type":"remote","format":"source","tag":"x","url":"http://rules.bifrost.invalid/v1/rules?id=demo"}]}}),
        json!({"outbounds":[],"route":{"final":"missing"}}),
    ] {
        assert!(profile::parse(cfg.to_string().as_bytes()).is_err());
    }
}

#[tokio::test]
async fn direct_preview_reports_transport_without_records_or_certificates() {
    let dst = "203.0.113.3:123".parse().unwrap();
    for (label, server) in [
        (
            "Hosts",
            json!({"tag":"s","type":"hosts","predefined":{"internal.test":"192.0.2.5"}}),
        ),
        (
            "Https",
            json!({"tag":"s","type":"https","server":"192.0.2.5","tls":{"enabled":true,"server_name":"internal.test"}}),
        ),
        ("System", json!({"tag":"s","type":"local"})),
    ] {
        let cfg = json!({"outbounds":[],"dns":{"servers":[server],"final":"s"}});
        let mut p = profile::parse(cfg.to_string().as_bytes()).unwrap();
        let text = crate::internet::preview(&mut p, dst, "site.test", "udp")
            .await
            .unwrap();
        assert!(!text.contains("internal.test") && !text.contains("192.0.2.5"));
        let result: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(result["dns"], label);
        assert_eq!(result["route"], "Direct");
    }
}

#[tokio::test]
async fn global_dns_sends_encrypted_datagrams_only_to_the_configured_gateway() {
    let gateway = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let resolver = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dest = resolver.local_addr().unwrap();
    let cfg = json!({"outbounds":[{"type":"shadowsocks","tag":"proxy","server":"127.0.0.1","server_port":gateway.local_addr().unwrap().port(),"method":"aes-256-gcm","password":"fixture"}],"route":{"final":"proxy"}});
    let mut exit = fixture("global", Value::Null).await;
    let mut plan = profile::parse(cfg.to_string().as_bytes()).unwrap().plan;
    plan.paths.prepare().await.unwrap();
    Arc::get_mut(&mut plan).unwrap().dns = policy::dns::Config::for_test(Resolver::Udp(dest));
    exit.plan = plan;
    let q = question();
    let mut buffer = [0; 2048];
    let mut clear = [0; 2048];
    tokio::select! {
        result=exit.resolve(dest,q.clone())=>panic!("unexpected reply {result:?}"),
        _=resolver.recv_from(&mut clear)=>panic!("direct DNS leak"),
        packet=gateway.recv_from(&mut buffer)=>{
            let (n,_)=packet.unwrap();
            assert!(n>q.len());
            assert!(!buffer[..n].windows(q.len()).any(|part|part==q));
        },
        _=tokio::time::sleep(Duration::from_secs(3))=>panic!("missing datagram"),
    }
}

#[tokio::test]
async fn doh_bootstrap_and_certificate_errors_never_fall_back() {
    use policy::dns::{Config, Endpoint};
    let mut exit = fixture("profile", Value::Null).await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let setup = |endpoint, ca, detour: Option<String>| {
        Config::for_test(Resolver::Https {
            h3: false,
            addr: endpoint,
            name: "resolver.test".into(),
            path: "/dns-query".into(),
            ca,
            proxy: detour.is_some(),
            detour,
        })
    };
    let slot = Arc::new(std::sync::OnceLock::new());
    let blocked = Endpoint::Bootstrap("localhost".into(), 443, slot);
    assert!(setup(blocked.clone(), None, None).prepare().await.is_err());
    assert!(blocked.resolved().is_err());
    let valid = Endpoint::Bootstrap("192.0.2.1".into(), 8443, Default::default());
    let config = setup(valid.clone(), None, None);
    config.prepare().await.unwrap();
    config.prepare().await.unwrap();
    assert_eq!(valid.resolved().unwrap(), "192.0.2.1:8443".parse().unwrap());
    Arc::get_mut(&mut exit.plan).unwrap().dns =
        setup(Endpoint::Ip(addr), None, Some("missing".into()));
    assert!(exit.resolve(addr, question()).await.is_err());
    for pem in [
        "",
        "-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----",
    ] {
        Arc::get_mut(&mut exit.plan).unwrap().dns =
            setup(Endpoint::Ip(addr), Some(pem.into()), None);
        assert!(exit.resolve(addr, question()).await.is_err());
        let (mut stream, _) = timeout(Duration::from_secs(1), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut buf = [0; 32];
        assert_eq!(stream.read(&mut buf).await.unwrap(), 0);
    }
    for (resolver, label) in [
        (Resolver::Empty, "Empty"),
        (Resolver::Refused, "Refused"),
        (Resolver::Private, "Private"),
        (Resolver::Fake, "Fake"),
    ] {
        assert_eq!(resolver.label(), label);
    }
}
mod quic_dns;

#[tokio::test]
async fn resolve_then_route_by_address_without_redirecting_sniffed_ips() {
    let mut cfg = json!({
        "outbounds":[{"type":"direct","tag":"local"},{"type":"trojan","tag":"gate"}],
        "dns":{"servers":[{"type":"hosts","tag":"names","predefined":{"hit.test":["192.0.2.42","2001:db8::42"],"local.test":"127.0.0.1"}},{"type":"local","tag":"sys"}],"final":"names"},
        "route":{"rules":[{"action":"resolve","server":"names"},{"action":"route-options","override_port":9090},{"ip_cidr":["192.0.2.0/24","2001:db8::/32"],"outbound":"local"},{"action":"reject"}]}
    });
    let mut exit = fixture("profile", Value::Null).await;
    exit.plan = Arc::new(policy::Plan::parse(&cfg).unwrap());
    for net in ["tcp", "udp"] {
        for (before, after) in [
            ("203.0.113.1:80", "203.0.113.1:9090"),
            ("198.19.0.3:80", "192.0.2.42:9090"),
            ("[2001:2::3]:80", "[2001:db8::42]:9090"),
        ] {
            let mut dst = before.parse().unwrap();
            assert_eq!(
                exit.select(&mut dst, net, "hit.test", None, "")
                    .await
                    .unwrap(),
                None
            );
            assert_eq!(dst, after.parse().unwrap());
        }
    }
    let mut dst = "203.0.113.1:443".parse().unwrap();
    for name in ["", "invalid.test", "local.test", "127.0.0.1"] {
        assert!(exit.select(&mut dst, "tcp", name, None, "").await.is_err());
    }
    exit.plan.change("/rules/rule/0/false").unwrap();
    assert!(exit
        .select(&mut dst, "tcp", "hit.test", None, "")
        .await
        .is_err());
    exit.plan.change("/rules/rule/0/true").unwrap();
    cfg["route"]["rules"][0] = json!({"action":"resolve"});
    exit.plan = Arc::new(policy::Plan::parse(&cfg).unwrap());
    assert_eq!(
        exit.select(&mut dst, "tcp", "hit.test", None, "")
            .await
            .unwrap(),
        None
    );
    cfg["route"]["rules"][0]["server"] = json!("sys");
    exit.plan = Arc::new(policy::Plan::parse(&cfg).unwrap());
    assert!(exit
        .select(&mut dst, "tcp", "localhost", None, "")
        .await
        .is_err());
    cfg["route"]["rules"][0]["server"] = json!("missing");
    assert!(policy::Plan::parse(&cfg).is_err());
}

#[tokio::test]
async fn observe_path_reports_actual_selected_outbound_protocol() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cfg = json!({
        "outbounds": [
            {"type":"direct","tag":"local"},
            {"type":"shadowsocks","tag":"primary","server":"127.0.0.1","server_port":port,"method":"aes-256-gcm","password":"secret"},
            {"type":"trojan","tag":"secondary","server":"127.0.0.1","server_port":port,"password":"secret","tls":{"enabled":true}}
        ],
        "route": {
            "final": "primary",
            "rules": [
                {"domain":"alt.test","outbound":"secondary"},
                {"domain":"direct.test","outbound":"local"},
                {"domain":"deny.test","action":"reject"}
            ]
        }
    });
    let mut p = profile::parse(&serde_json::to_vec(&cfg).unwrap()).unwrap();
    let exit = Exit::open(
        &mut p,
        routes::Split::new(false, vec![]).unwrap(),
        "profile",
    )
    .await
    .unwrap();
    assert_eq!(exit.protocol, "shadowsocks");
    let journal = flows::Journal::default();
    let src: SocketAddr = "198.18.0.1:12345".parse().unwrap();
    flows::CURRENT
        .scope(journal.clone(), async {
            let mut dst: SocketAddr = "203.0.113.10:443".parse().unwrap();
            let secondary = flows::Meter::start(src, dst, "TCP", exit.protocol);
            assert!(exit
                .observe_path(&mut dst, "tcp", "alt.test", None, "", &secondary)
                .await
                .is_ok());
            let direct = flows::Meter::start(src, dst, "TCP", exit.protocol);
            assert!(exit
                .observe_path(&mut dst, "tcp", "direct.test", None, "", &direct)
                .await
                .is_ok());
            let denied = flows::Meter::start(src, dst, "TCP", exit.protocol);
            assert!(exit
                .observe_path(&mut dst, "tcp", "deny.test", None, "", &denied)
                .await
                .is_err());
        })
        .await;
    let rows = journal.snapshot();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].host, "alt.test");
    assert_eq!(rows[0].route, "trojan");
    assert_eq!(rows[1].host, "direct.test");
    assert_eq!(rows[1].route, "Direct");
    assert_eq!(rows[2].host, "deny.test");
    assert_eq!(rows[2].route, "Rejected");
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
        tokio::join!(
            super::super::forward(&dev, exit, tx, crate::MTU, None),
            scenario
        )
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
    let (mut out, _rx) = egress::channel(1);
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
    pool.forward(key, false, &[], &exit, &mut out);
    assert_eq!(exit.plane.tcp_admitted.load(Relaxed), 0);
    for _ in 0..2 {
        pool.forward(key, true, &syn, &exit, &mut out);
    }
    assert_eq!(exit.plane.tcp_admitted.load(Relaxed), 1);
    for _ in 0..64 {
        pool.forward(key, false, &[], &exit, &mut out);
    }
    assert_eq!(exit.plane.tcp_full.load(Relaxed), 1);
    for port in 3001..=4024 {
        let mut src = key.0;
        src.set_port(port);
        pool.forward((src, key.1), true, &syn, &exit, &mut out);
    }
    assert_eq!(exit.plane.tcp_admitted.load(Relaxed), 1024);
    assert_eq!(exit.plane.flow_limit.load(Relaxed), 1);
}

#[tokio::test]
async fn process_name_matches_live_tcp_and_udp_and_rejects_missing_owners() {
    let exe = std::env::current_exe()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let mut cfg = json!({
        "outbounds":[{"type":"direct","tag":"local"}],
        "route":{"rules":[{"type":"logical","mode":"and","rules":[{"process_name":[exe]},{"process_name":"different","invert":true}],"outbound":"local"},{"action":"reject"}]}
    });
    let mut exit = fixture("profile", Value::Null).await;
    exit.plan = Arc::new(policy::Plan::parse(&cfg).unwrap());
    assert!(exit.plan.needs_process);
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dst = server.local_addr().unwrap();
    let client = tokio::net::TcpStream::connect(dst).await.unwrap();
    let (_stream, src) = server.accept().await.unwrap();
    assert_eq!(client.local_addr().unwrap(), src);
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for (net, origin) in [("tcp", src), ("udp", udp.local_addr().unwrap())] {
        let mut address = dst;
        assert_eq!(
            exit.select(&mut address, net, "", Some(origin), "")
                .await
                .unwrap(),
            None
        );
        assert!(exit.select(&mut address, net, "", None, "").await.is_err());
    }
    for bad in [json!(""), json!([]), json!("a/b"), json!(false)] {
        cfg["route"]["rules"][0]["rules"][0]["process_name"] = bad;
        assert!(policy::Plan::parse(&cfg).is_err());
    }
}

#[tokio::test]
async fn system_listener_accepts_only_a_mapped_peer() {
    use super::super::system::Stack;
    let exit = Arc::new(fixture("profile", Value::Null).await);
    let mut plan = policy::adapters::compile(
        &json!({"type":"tun","address":"172.19.0.1/30","stack":"system"}),
    )
    .unwrap()
    .remove(0);
    plan.v4 = "127.0.0.1/30".parse().unwrap();
    let mut stack = Stack::open(Some(&plan)).await.unwrap().unwrap();
    let local = stack.listener.addr().unwrap();
    let mut syn = Vec::new();
    PacketBuilder::ipv4([127, 0, 0, 1], [192, 0, 2, 3], 64)
        .tcp(15000, 80, 1, 1000)
        .syn()
        .write(&mut syn, b"")
        .unwrap();
    let src = "127.0.0.1:15000".parse().unwrap();
    let dst = "192.0.2.3:80".parse().unwrap();
    let reflected = stack.translate((src, dst), true, &syn, vec![]).unwrap();
    let mapped = bifrost_proxy::vpn_egress::client_tuple(&reflected)
        .unwrap()
        .0;
    for addr in [
        "127.0.0.1:1".parse().unwrap(),
        SocketAddr::new(local.ip(), mapped.port()),
        mapped,
        mapped,
    ] {
        let mut app = TcpStream::connect(local).await.unwrap();
        let (socket, _) = stack.listener.accept().await.unwrap();
        stack.accept((socket, addr), &exit);
        app.shutdown().await.unwrap();
    }
    assert_eq!(
        exit.plane
            .tcp_admitted
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[tokio::test]
async fn strict_system_pump_reflects_only_the_selected_family() {
    let exit = Arc::new(fixture("profile", Value::Null).await);
    let mut plan=policy::adapters::compile(&json!({"type":"tun","address":"172.19.0.1/30","stack":"system","strict_route":true,"auto_route":true})).unwrap().remove(0);
    plan.v4 = "127.0.0.1/30".parse().unwrap();
    let (dev, app) = crate::tests::memory().await;
    let (tx, _rx) = mpsc::channel(8);
    let scenario = async {
        let mut frame = vec![];
        PacketBuilder::ipv6([1; 16], [2; 16], 64)
            .tcp(12345, 7455, 1, 1000)
            .syn()
            .write(&mut frame, b"")
            .unwrap();
        app.send(&frame).await.unwrap();
        frame.clear();
        PacketBuilder::ipv4([127, 0, 0, 1], [192, 0, 2, 1], 64)
            .tcp(12345, 7455, 1, 1000)
            .syn()
            .write(&mut frame, b"")
            .unwrap();
        app.send(&frame).await.unwrap();
        let mut buf = [0; 1500];
        let n = app.recv(&mut buf).await.unwrap();
        let (peer, listener, syn) = bifrost_proxy::vpn_egress::client_tuple(&buf[..n]).unwrap();
        assert!(syn);
        assert_eq!(peer.ip(), plan.system_peer.unwrap());
        assert_eq!(listener.ip(), Ipv4Addr::LOCALHOST);
        let mut unrelated = TcpStream::connect(listener).await.unwrap();
        assert!(matches!(unrelated.read(&mut buf).await, Ok(0) | Err(_)));
    };
    tokio::select! {
        r=super::super::forward(&dev,exit,tx,crate::MTU,Some(&plan))=>panic!("{r:?}"),
        r=timeout(Duration::from_secs(5),scenario)=>r.unwrap()
    }
}

#[tokio::test]
async fn socks_fast_open_sends_one_metered_prefix_before_hysteria_confirmation() {
    let (server, cert) = quic_dns::listener(Ipv4Addr::LOCALHOST.into(), true);
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = proxy.local_addr().unwrap();
    let cfg = json!({
        "inbounds":[{"type":"mixed","listen":"127.0.0.1","listen_port":addr.port(),
                     "bifrost_hysteria2_fast_open":true}],
        "outbounds":[{"type":"hysteria2","tag":"gw","server":"127.0.0.1",
                      "server_port":server.local_addr().unwrap().port(),"password":"fixture",
                      "tls":{"enabled":true,"server_name":"resolver.test","certificate":cert}}],
        "route":{"final":"gw"}
    });
    let gateway = tokio::spawn(async move {
        let conn = server.accept().await.unwrap().await.unwrap();
        let mut driver = h3::server::Connection::<_, hyper::body::Bytes>::new(
            h3_quinn::Connection::new(conn.clone()),
        )
        .await
        .unwrap();
        let (_, mut auth) = driver
            .accept()
            .await
            .unwrap()
            .unwrap()
            .resolve_request()
            .await
            .unwrap();
        auth.send_response(hyper::Response::builder().status(233).body(()).unwrap())
            .await
            .unwrap();
        auth.finish().await.unwrap();
        let (mut tx, mut rx) = conn.accept_bi().await.unwrap();
        // Withhold TCPResponse until the first application bytes arrive.
        let expected = b"\x44\x01\x0d127.0.0.1:443\0ping";
        let mut buf = [0; 21];
        rx.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, expected);
        tx.write_all(b"\0\0\0pong").await.unwrap();
        let mut next = [0; 4];
        rx.read_exact(&mut next).await.unwrap();
        assert_eq!(&next, b"next");
        (server, conn, driver)
    });
    let mut p = profile::parse(cfg.to_string().as_bytes()).unwrap();
    let exit = Arc::new(
        Exit::open(
            &mut p,
            routes::Split::new(false, vec![]).unwrap(),
            "profile",
        )
        .await
        .unwrap(),
    );
    let task = tokio::spawn(local::run(
        vec![(p.plan.listeners[0].clone(), proxy)],
        exit.clone(),
    ));
    timeout(Duration::from_secs(5), async {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(&[5, 1, 0]).await.unwrap();
        let mut greeting = [0; 2];
        s.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting, [5, 0]);
        s.write_all(b"\x05\x01\0\x01\x7f\0\0\x01\x01\xbbping")
            .await
            .unwrap();
        let mut reply = [0; 14];
        s.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply[..2], &[5, 0]);
        assert_eq!(&reply[10..], b"pong");
        s.write_all(b"next").await.unwrap();
        let _peer = gateway.await.unwrap();
        let counts = exit
            .plane
            .protocols
            .snapshot()
            .into_iter()
            .find(|p| p.protocol == "hysteria2")
            .unwrap();
        assert_eq!((counts.tx_bytes, counts.rx_bytes), (8, 4));
    })
    .await
    .unwrap();
    task.abort();
}
