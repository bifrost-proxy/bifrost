use super::*;
use serde_json::json;
#[test]
fn quic_download_buffer_is_scoped_to_local_quic_routes() {
    for protocol in ["tuic", "hysteria2"] {
        assert_eq!(download_buffer_size(protocol), 65_536);
    }
    for protocol in ["direct", "trojan", "ss", "wireguard"] {
        assert_eq!(download_buffer_size(protocol), 8192);
    }
}

const LOOP: &str = "127.0.0.1:0";
async fn open(auth: bool) -> (SocketAddr, tokio::task::JoinHandle<io::Result<String>>) {
    let mut profile=profile::parse(br#"{"inbounds":[{"type":"mixed","tag":"test","listen":"127.0.0.1","listen_port":12345}],"outbounds":[{"type":"direct","tag":"direct"}],"route":{"rules":[{"inbound":"test","port":1,"action":"reject"}]}}"#).unwrap();
    let exit = Exit::open(
        &mut profile,
        routes::Split::new(false, vec![]).unwrap(),
        "profile",
    )
    .await
    .unwrap();
    let listener = TcpListener::bind(LOOP).await.unwrap();
    let addr = listener.local_addr().unwrap();
    (
        addr,
        tokio::spawn(run(
            vec![(
                Listener {
                    kind: Kind::Mixed,
                    bifrost_hysteria2_fast_open: false,
                    listen: addr.ip(),
                    listen_port: addr.port(),
                    tag: Some("test".into()),
                    users: if auth {
                        vec![User {
                            username: "foo".into(),
                            password: "bar".into(),
                        }]
                    } else {
                        vec![]
                    },
                },
                listener,
            )],
            Arc::new(exit),
        )),
    )
}
#[tokio::test]
async fn explicit_import_and_cleanup() {
    let a = TcpListener::bind(LOOP).await.unwrap();
    let port = a.local_addr().unwrap().port();
    let l = json!({"type":"http","listen":"127.0.0.1","listen_port":port,"tag":"a"});
    for bad in [
        json!({"listen":"0.0.0.0"}),
        json!({"listen_port":0}),
        json!({"listen_port":65536}),
        json!({"users":[{"username":"missing"}]}),
        json!({"users":[{"username":"","password":"p"}]}),
        json!({"users":[{"username":"u","password":""}]}),
        json!({"users":[{"username":"u".repeat(256),"password":"p"}]}),
        json!({"users":[{"username":"u","password":"p".repeat(256)}]}),
        json!({"tag":""}),
        json!({"users":[{"username":"a","password":"a"},{"username":"a","password":"b"}]}),
        json!({"users":[{"username":"a:b","password":"a"}]}),
        json!({"type":"ss"}),
    ] {
        let mut other = l.clone();
        other
            .as_object_mut()
            .unwrap()
            .extend(bad.as_object().unwrap().clone());
        assert!(parse(&other).is_err())
    }
    assert!(parse(&json!([l, l])).is_err());
    let mut same_socket = l.clone();
    same_socket["tag"] = json!("other");
    assert!(parse(&json!([l, same_socket])).is_err());
    let mut c = json!({"outbounds":[{"type":"direct","tag":"local"}],"inbounds":[l]});
    let owner = std::env::current_exe().unwrap();
    c["route"] = json!({"rules":[{"type":"logical","mode":"or","rules":[{"process_name":owner.file_name().unwrap().to_str().unwrap()}],"action":"reject"}]});
    let mut p = profile::parse(c.to_string().as_bytes()).unwrap();
    assert!(bind(&p.plan.listeners).await.is_err());
    drop(a);
    let tmp = tempfile::tempdir().unwrap();
    let dir = &tmp.path().join("vpn");
    profile::prepare(dir).unwrap();
    let exit = Arc::new(
        Exit::open(
            &mut p,
            routes::Split::new(false, vec![]).unwrap(),
            "profile",
        )
        .await
        .unwrap(),
    );
    // A missing adapter or an empty listener set must not end the other half of a session.
    use futures_util::FutureExt;
    assert!(NoAdapter.read(&mut [0]).now_or_never().is_none());
    assert!(run(vec![], exit.clone()).now_or_never().is_none());
    let opts = crate::tests::options();
    let session = run_adapters::<tun_rs::AsyncDevice>(dir, &p, &opts, exit, |_, _, _| {
        panic!("route changed")
    });
    let client = async {
        while !dir.join("session.json").exists() {
            tokio::task::yield_now().await
        }
        let status = control::request(dir, Command::Status).await.unwrap();
        assert!(status.contains("loopback"));
        let target = TcpListener::bind(LOOP).await.unwrap();
        let dest = target.local_addr().unwrap();
        let reply = request(
            ("127.0.0.1".parse::<std::net::IpAddr>().unwrap(), port).into(),
            &format!("CONNECT {dest} HTTP/1.1\r\nHost: {dest}\r\n\r\n"),
        )
        .await;
        assert!(reply.contains("502"));
        control::request(dir, Command::Disconnect).await.unwrap()
    };
    let (r, _) = timeout(Duration::from_secs(4), async {
        tokio::join!(session, client)
    })
    .await
    .unwrap();
    r.unwrap();
    TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    c["endpoints"] = json!([{}]);
    assert!(profile::parse(c.to_string().as_bytes()).is_err());
}
async fn bytes(s: &mut TcpStream, n: usize) -> Vec<u8> {
    let mut b = vec![0; n];
    timeout(Duration::from_secs(3), s.read_exact(&mut b))
        .await
        .unwrap()
        .unwrap();
    b
}
async fn socks(addr: SocketAddr, cmd: u8, target: u16) -> TcpStream {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(&[5, 1, 0]).await.unwrap();
    assert_eq!(bytes(&mut s, 2).await, [5, 0]);
    let mut b = vec![5, cmd, 0, 1, 127, 0, 0, 1];
    b.extend(target.to_be_bytes());
    s.write_all(&b).await.unwrap();
    s
}
#[tokio::test]
async fn mixed_socks_and_datagrams() {
    let (addr, task) = open(false).await;
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(&[5, 1, 2]).await.unwrap();
    assert_eq!(bytes(&mut s, 2).await, [5, 255]);
    for (cmd, port, code) in [(2, 3, 7), (1, 1, 4), (1, 0, 4)] {
        let mut s = socks(addr, cmd, port).await;
        assert_eq!(bytes(&mut s, 10).await[1], code)
    }
    let tcp = TcpListener::bind(LOOP).await.unwrap();
    let mut s = socks(addr, 1, tcp.local_addr().unwrap().port()).await;
    assert_eq!(bytes(&mut s, 10).await[1], 0);
    let mut peer = tcp.accept().await.unwrap().0;
    peer.write_all(b"hello").await.unwrap();
    assert_eq!(bytes(&mut s, 5).await, b"hello");
    let mut c = socks(addr, 3, 0).await;
    let b = bytes(&mut c, 10).await;
    let relay = SocketAddr::from(([127, 0, 0, 1], u16::from_be_bytes([b[8], b[9]])));
    let source = UdpSocket::bind(LOOP).await.unwrap();
    let echo = UdpSocket::bind(LOOP).await.unwrap();
    let mut data = vec![0, 0, 0, 1, 127, 0, 0, 1];
    data.extend(echo.local_addr().unwrap().port().to_be_bytes());
    data.extend(b"udp");
    for junk in [&[0, 0, 1][..], &[0, 0, 0, 9], &[0, 0, 0, 3, 1, 255]] {
        source.send_to(junk, relay).await.unwrap();
    }
    for _ in 0..2 {
        source.send_to(&data, relay).await.unwrap();
        let mut buf = [0; 256];
        let (n, from) = timeout(Duration::from_secs(2), echo.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], b"udp");
        echo.send_to(&buf[..n], from).await.unwrap();
        let (n, _) = timeout(Duration::from_secs(2), source.recv_from(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&buf[..n], data);
    }
    drop(c);
    task.abort()
}
async fn request(addr: SocketAddr, req: &str) -> String {
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    timeout(Duration::from_secs(4), s.read_to_string(&mut out))
        .await
        .unwrap()
        .unwrap();
    out
}
#[tokio::test]
async fn mixed_http_and_connect() {
    let (addr, task) = open(false).await;
    for (path, code) in [
        ("GET / HTTP/1.1", "400"),
        ("CONNECT 127.0.0.1:1 HTTP/1.1", "502"),
    ] {
        let s = request(addr, &format!("{path}\r\nHost: example\r\n\r\n")).await;
        assert!(s.starts_with(&format!("HTTP/1.1 {code}")), "{s}")
    }
    let tcp = TcpListener::bind(LOOP).await.unwrap();
    let dst = tcp.local_addr().unwrap();
    let origin = async {
        let (mut peer, _) = tcp.accept().await.unwrap();
        let mut msg = Vec::new();
        while !msg.ends_with(b"\r\n\r\n") {
            assert!(msg.len() < 1024);
            msg.push(peer.read_u8().await.unwrap());
        }
        let text = std::str::from_utf8(&msg).unwrap().to_ascii_lowercase();
        assert!(
            text.starts_with("get /hello?q=1 http/1.1")
                && text.contains(&format!("host: {dst}"))
                && !text.contains("secret"),
            "{text}"
        );
        peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello")
            .await
            .unwrap();
    };
    let req=format!("GET http://{dst}/hello?q=1 HTTP/1.1\r\nHost: ignored\r\nConnection: X-Test\r\nX-Test: secret\r\nProxy-Authorization: secret\r\n\r\n");
    let ((), out) = tokio::join!(origin, request(addr, &req));
    assert!(out.ends_with("hello"), "{out}");
    let req = format!("CONNECT {dst} HTTP/1.1\r\nHost: {dst}\r\n\r\nearly");
    let ((), out) = tokio::join!(
        async {
            let mut peer = tcp.accept().await.unwrap().0;
            assert_eq!(bytes(&mut peer, 5).await, b"early");
            peer.write_all(b"world").await.unwrap();
        },
        request(addr, &req)
    );
    assert!(
        out.starts_with("HTTP/1.1 200") && out.ends_with("world"),
        "{out}"
    );
    task.abort()
}

#[tokio::test]
async fn mixed_credentials_required_before_dial() {
    let (addr, task) = open(true).await;
    for (token, code) in [
        ("Basic Zm9vOmJhcg==", "502"),
        ("basic Zm9vOmJhZA==", "407"),
        ("Bearer x", "407"),
        ("Basic ?", "407"),
        ("Basic YQ==", "407"),
    ] {
        let s=request(addr,&format!("CONNECT 127.0.0.1:1 HTTP/1.1\r\nHost: example\r\nProxy-Authorization: {token}\r\n\r\n")).await;
        assert!(s.starts_with(&format!("HTTP/1.1 {code}")), "{s}");
    }
    for (pass, code) in [(b"bar", 0), (b"bad", 1)] {
        let mut c = TcpStream::connect(addr).await.unwrap();
        c.write_all(&[5, 2, 0, 2]).await.unwrap();
        assert_eq!(bytes(&mut c, 2).await, [5, 2]);
        c.write_all(b"\x01\x03foo\x03").await.unwrap();
        c.write_all(pass).await.unwrap();
        assert_eq!(bytes(&mut c, 2).await, [1, code]);
        if code == 0 {
            c.write_all(&[5, 1, 0, 1, 127, 0, 0, 1, 0, 1])
                .await
                .unwrap();
            assert_eq!(bytes(&mut c, 10).await[1], 4);
        }
    }
    task.abort()
}

#[tokio::test]
async fn listener_tags_users_and_address_families() {
    let config = json!({"type":"socks","listen":"::1","listen_port":12000,"tag":"v6","users":[{"username":"u","password":"p"}]});
    let mut p = json!({"inbounds":[config],"outbounds":[{"type":"direct","tag":"d"}],"route":{"rules":[{"inbound":["v6"],"action":"reject"}]}});
    assert!(profile::parse(p.to_string().as_bytes()).is_ok());
    p["route"]["rules"][0]["inbound"] = json!("unknown");
    assert!(profile::parse(p.to_string().as_bytes()).is_err());
    let mut duplicate = config.clone();
    duplicate["users"]
        .as_array_mut()
        .unwrap()
        .push(config["users"][0].clone());
    assert!(parse(&duplicate).is_err());
    assert!(NoAdapter.write(&[]).await.is_err());
    let (addr, task) = open(false).await;
    let mut c = TcpStream::connect(addr).await.unwrap();
    c.write_all(&[5, 1, 0, 5, 1, 0, 4]).await.unwrap();
    c.write_all(&std::net::Ipv6Addr::LOCALHOST.octets())
        .await
        .unwrap();
    c.write_all(&[0, 1]).await.unwrap();
    assert_eq!(bytes(&mut c, 12).await[3], 4);
    let local = TcpListener::bind(LOOP).await.unwrap();
    let mut s = TcpStream::connect(local.local_addr().unwrap())
        .await
        .unwrap();
    let mut peer = local.accept().await.unwrap().0;
    socks::reply(&mut peer, 0, "[::1]:1024".parse().unwrap())
        .await
        .unwrap();
    assert_eq!(bytes(&mut s, 22).await[3], 4);
    for target in ["127.0.0.1:12345", "localhost:1"] {
        let req = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n\r\n");
        assert!(request(addr, &req).await.starts_with("HTTP/1.1 502"));
    }
    task.abort();
}

#[tokio::test]
async fn local_domain_routing_preserves_the_proxy_destination_and_rejects_self_loops() {
    let proxy = TcpListener::bind(LOOP).await.unwrap();
    let src = proxy.local_addr().unwrap();
    let cfg = json!({
        "inbounds":[{"type":"http","listen":"127.0.0.1","listen_port":12345}],
        "outbounds":[{"type":"shadowsocks","tag":"gw","server":"127.0.0.1","server_port":src.port(),"method":"aes-256-gcm","password":"local-fixture"},{"type":"direct","tag":"direct"}],
        "dns":{"servers":[{"type":"hosts","tag":"test","predefined":{"origin.test":["192.0.2.57","2001:db8::1"]}}]},
        "route":{"rules":[{"domain":"proxy.test","outbound":"gw"}],"final":"direct"}
    });
    let mut p = profile::parse(cfg.to_string().as_bytes()).unwrap();
    let exit = Exit::open(
        &mut p,
        routes::Split::new(false, vec![]).unwrap(),
        "profile",
    )
    .await
    .unwrap();
    let ctx = Inbound {
        exit: Arc::new(exit),
        listener: p.plan.listeners[0].clone(),
        journal: Default::default(),
        process: String::new(),
    };
    let domain = Destination {
        host: "origin.test".into(),
        port: 443,
    };
    let (addr, path, _) = domain.route(&ctx, src, "tcp", "http").await.unwrap();
    assert_eq!(addr, "192.0.2.57:443".parse().unwrap());
    assert!(path.path.is_empty());
    assert_eq!(
        ctx.exit
            .route_lookup("origin.test", true, Some(0))
            .await
            .unwrap(),
        "2001:db8::1".parse::<IpAddr>().unwrap()
    );
    let own = Destination {
        host: "127.0.0.1".into(),
        port: 12345,
    };
    assert!(own.connect(&ctx, src, None).await.is_err());
    let proxied = Destination {
        host: "proxy.test".into(),
        port: 443,
    };
    let upstream = proxied.connect(&ctx, src, None).await.unwrap();
    assert_eq!(upstream.route.path, [0]);
    let _preflight = proxy.accept().await.unwrap();
    let _flow = timeout(Duration::from_secs(2), proxy.accept())
        .await
        .unwrap()
        .unwrap();
    assert!(NoAdapter.write(b"no device").await.is_err());
}

#[tokio::test]
async fn local_inbounds_record_plane_connections_bytes_and_active_guards() {
    let mut profile = profile::parse(
        br#"{"inbounds":[{"type":"mixed","tag":"test","listen":"127.0.0.1","listen_port":12346}],"outbounds":[{"type":"direct","tag":"direct"}],"route":{"rules":[{"inbound":"test","port":1,"action":"reject"}]}}"#,
    )
    .unwrap();
    let exit = Arc::new(
        Exit::open(
            &mut profile,
            routes::Split::new(false, vec![]).unwrap(),
            "profile",
        )
        .await
        .unwrap(),
    );
    let listener = TcpListener::bind(LOOP).await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let server = tokio::spawn(run(
        vec![(
            Listener {
                kind: Kind::Mixed,
                bifrost_hysteria2_fast_open: false,
                listen: proxy_addr.ip(),
                listen_port: proxy_addr.port(),
                tag: Some("test".into()),
                users: vec![],
            },
            listener,
        )],
        exit.clone(),
    ));

    // Local HTTP target
    let target = TcpListener::bind(LOOP).await.unwrap();
    let target_addr = target.local_addr().unwrap();
    let echo = tokio::spawn(async move {
        for _ in 0..2 {
            let (mut s, _) = target.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let n = s.read(&mut buf).await.unwrap();
            if buf[..n].starts_with(b"GET ") {
                s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                )
                .await
                .unwrap();
            } else {
                s.write_all(&buf[..n]).await.unwrap();
            }
        }
    });

    // 1) Plain HTTP request through local inbound
    let mut c1 = TcpStream::connect(proxy_addr).await.unwrap();
    c1.write_all(
        format!("GET http://{target_addr}/hi HTTP/1.1\r\nHost: {target_addr}\r\nConnection: close\r\n\r\n")
            .as_bytes(),
    )
    .await
    .unwrap();
    let mut resp1 = Vec::new();
    c1.read_to_end(&mut resp1).await.unwrap();
    assert!(String::from_utf8_lossy(&resp1).ends_with("hello"));

    // 2) SOCKS5 TCP CONNECT through local inbound
    let mut c2 = TcpStream::connect(proxy_addr).await.unwrap();
    c2.write_all(&[5, 1, 0]).await.unwrap();
    let mut g = [0u8; 2];
    c2.read_exact(&mut g).await.unwrap();
    assert_eq!(g, [5, 0]);
    let mut req = vec![5, 1, 0, 1];
    req.extend_from_slice(&match target_addr.ip() {
        IpAddr::V4(v4) => v4.octets(),
        _ => unreachable!(),
    });
    req.extend_from_slice(&target_addr.port().to_be_bytes());
    c2.write_all(&req).await.unwrap();
    let mut rep = [0u8; 10];
    c2.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[1], 0);
    c2.write_all(b"ping-socks").await.unwrap();
    let mut back = [0u8; 10];
    c2.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"ping-socks");
    drop(c2);

    // 3) Rejected port 1 records rejected connection
    let mut c3 = TcpStream::connect(proxy_addr).await.unwrap();
    c3.write_all(
        b"GET http://127.0.0.1:1/ HTTP/1.1\r\nHost: 127.0.0.1:1\r\nConnection: close\r\n\r\n",
    )
    .await
    .unwrap();
    let mut resp3 = Vec::new();
    c3.read_to_end(&mut resp3).await.unwrap();
    assert!(String::from_utf8_lossy(&resp3).contains("502"));

    // 4) SOCKS5 UDP echo through local inbound
    let udp_target = UdpSocket::bind(LOOP).await.unwrap();
    let udp_target_addr = udp_target.local_addr().unwrap();
    let udp_echo = tokio::spawn(async move {
        let mut b = [0u8; 256];
        let (n, peer) = udp_target.recv_from(&mut b).await.unwrap();
        udp_target.send_to(&b[..n], peer).await.unwrap();
    });
    let mut ctrl = TcpStream::connect(proxy_addr).await.unwrap();
    ctrl.write_all(&[5, 1, 0]).await.unwrap();
    ctrl.read_exact(&mut g).await.unwrap();
    ctrl.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])
        .await
        .unwrap();
    ctrl.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[1], 0);
    let relay_port = u16::from_be_bytes([rep[8], rep[9]]);
    let client_udp = UdpSocket::bind(LOOP).await.unwrap();
    let mut pkt = vec![0, 0, 0, 1];
    pkt.extend_from_slice(&match udp_target_addr.ip() {
        IpAddr::V4(v4) => v4.octets(),
        _ => unreachable!(),
    });
    pkt.extend_from_slice(&udp_target_addr.port().to_be_bytes());
    pkt.extend_from_slice(b"udp-local");
    client_udp
        .send_to(&pkt, (Ipv4Addr::LOCALHOST, relay_port))
        .await
        .unwrap();
    let mut ubuf = [0u8; 256];
    let (un, _) = timeout(Duration::from_secs(2), client_udp.recv_from(&mut ubuf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&ubuf[10..un], b"udp-local");
    drop(ctrl);
    udp_echo.await.unwrap();
    echo.await.unwrap();

    // 5) Unreachable loopback target records direct connect error and relay_errors
    let dead = TcpListener::bind(LOOP).await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let mut c4 = TcpStream::connect(proxy_addr).await.unwrap();
    c4.write_all(
        format!(
            "GET http://{dead_addr}/ HTTP/1.1\r\nHost: {dead_addr}\r\nConnection: close\r\n\r\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    let mut resp4 = Vec::new();
    c4.read_to_end(&mut resp4).await.unwrap();
    assert!(String::from_utf8_lossy(&resp4).contains("502"));

    // Give background driver tasks a brief moment to drop guards
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(exit.plane.tcp_admitted.load(Relaxed), 3);
    assert!(exit.plane.relay_errors.load(Relaxed) >= 1);
    assert_eq!(exit.plane.udp_admitted.load(Relaxed), 1);
    assert_eq!(exit.plane.active_tcp_flows.load(Relaxed), 0);
    assert_eq!(exit.plane.active_udp_flows.load(Relaxed), 0);

    let protos = exit.plane.protocols.snapshot();
    let direct = protos.iter().find(|r| r.protocol == "direct").unwrap();
    assert_eq!(direct.connections, 4);
    assert!(direct.errors >= 1);
    assert_eq!(direct.active, 0);
    assert!(direct.tx_bytes > 0 && direct.rx_bytes > 0, "{direct:?}");
    assert!(direct.avg_connect_ms.is_some());
    let rejected = protos.iter().find(|r| r.protocol == "rejected").unwrap();
    assert_eq!(rejected.connections, 1);

    server.abort();
}

#[tokio::test]
async fn local_inbounds_record_gateway_connect_and_forward_errors() {
    let proxy = TcpListener::bind(LOOP).await.unwrap();
    let gw_addr = proxy.local_addr().unwrap();
    let cfg = json!({
        "inbounds":[{"type":"mixed","tag":"m","listen":"127.0.0.1","listen_port":12347}],
        "outbounds":[
            {"type":"shadowsocks","tag":"gw","server":"127.0.0.1","server_port":gw_addr.port(),"method":"aes-256-gcm","password":"local-fixture"},
            {"type":"direct","tag":"direct"}
        ],
        "route":{"rules":[{"domain":"fail.test","outbound":"gw"}],"final":"direct"}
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
    let _preflight = proxy.accept().await.unwrap();
    drop(proxy);

    let ctx = Arc::new(Inbound {
        exit: exit.clone(),
        listener: p.plan.listeners[0].clone(),
        journal: Default::default(),
        process: String::new(),
    });
    let dest = Destination {
        host: "fail.test".into(),
        port: 443,
    };
    assert!(dest.connect(&ctx, gw_addr, None).await.is_err());
    assert!(exit.plane.relay_errors.load(Relaxed) >= 1);

    let route = exit.plan.paths.route(0).unwrap();
    assert_eq!(route_protocol(&exit, &route), "shadowsocks");
    record_local_outcome(&exit, &route, "shadowsocks", true);
    record_local_outcome(&exit, &route, "shadowsocks", false);
    let protos = exit.plane.protocols.snapshot();
    let ss = protos.iter().find(|r| r.protocol == "shadowsocks").unwrap();
    assert!(ss.errors >= 2, "{ss:?}");

    // Exercise socks::relay when paths.client(&route) fails (unprepared graph).
    let raw_p = profile::parse(cfg.to_string().as_bytes()).unwrap();
    let unprepared_exit = Arc::new(Exit {
        plane: raw_p.plane.clone(),
        protocol: "shadowsocks",
        gateway: None,
        plan: raw_p.plan.clone(),
        snapshot: std::sync::RwLock::new(raw_p.plan.load_from(None).await.unwrap()),
        mode: "profile".into(),
        has_private: false,
        names: Default::default(),
        index: 0,
        policy: routes::Split::new(false, vec![]).unwrap(),
    });
    let unprepared_ctx = Arc::new(Inbound {
        exit: unprepared_exit.clone(),
        listener: raw_p.plan.listeners[0].clone(),
        journal: Default::default(),
        process: String::new(),
    });
    let (tx_u, rx_u) = mpsc::channel(4);
    let (out_u, _out_rx_u) = mpsc::channel(4);
    drop(tx_u);
    assert!(socks::relay(
        unprepared_ctx,
        gw_addr,
        Destination {
            host: "fail.test".into(),
            port: 53,
        },
        vec![0, 0, 0, 1],
        rx_u,
        out_u,
    )
    .await
    .is_err());
    assert!(unprepared_exit.plane.relay_errors.load(Relaxed) >= 1);

    // Exercise socks::relay with prepared gateway route completing on interruption.
    let (tx2, rx2) = mpsc::channel(4);
    let (out_tx2, _out_rx2) = mpsc::channel(4);
    tx2.send(b"hello".to_vec()).await.unwrap();
    let relay_task = tokio::spawn(socks::relay(
        ctx.clone(),
        gw_addr,
        Destination {
            host: "fail.test".into(),
            port: 53,
        },
        vec![0, 0, 0, 1],
        rx2,
        out_tx2,
    ));
    tokio::time::sleep(Duration::from_millis(40)).await;
    exit.plan.paths.enable(0, false).unwrap();
    let _ = timeout(Duration::from_secs(2), relay_task).await;
}

#[test]
fn fast_open_is_opt_in_and_requires_socks_support() {
    let mut inbound = json!({"type":"socks","listen":"127.0.0.1","listen_port":12345});
    assert!(!parse(&inbound).unwrap().0[0].bifrost_hysteria2_fast_open);
    inbound["bifrost_hysteria2_fast_open"] = json!(true);
    for kind in ["socks", "mixed"] {
        inbound["type"] = json!(kind);
        assert!(parse(&inbound).unwrap().0[0].bifrost_hysteria2_fast_open);
    }
    inbound["type"] = json!("http");
    assert!(parse(&inbound).is_err());
}
