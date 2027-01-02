//! Actual authenticated QUIC listeners, private transport and BoringTun target.
//! The test runs in its own process with an isolated data dir, never changes
//! global environment of other unit tests, and uses only loopback sockets.
use super::*;
use crate::proxy::encrypted::tunnels::packet::{self, Event, Reassembly};
use base64::{engine::general_purpose::STANDARD, Engine};
use boringtun::{
    noise::{Tunn, TunnResult},
    x25519::{PublicKey, StaticSecret},
};
use etherparse::PacketBuilder;
use shadowsocks::relay::socks5::Address;
use std::net::Ipv4Addr;

const ORIGIN: &str = "00000000-0000-0000-0000-000000000011";
const TARGET: &str = "00000000-0000-0000-0000-000000000012";
const HY_ID: &str = "00000000-0000-0000-0000-000000000013";
const STARTUP_TUIC: &str = "00000000-0000-0000-0000-000000000014";
const PRIVATE_PASSWORD: &str = "private-ingress-fixture";
const STARTUP_PASSWORD: &str = "startup-only-fixture";
const GATEWAY: [u8; 4] = [10, 77, 0, 1];
const TARGET_IP: [u8; 4] = [10, 77, 0, 3];
const TARGET_NAME: &str = "private-target.bifrost.internal";
const PORT: u16 = 7455;

struct WgPeer {
    socket: UdpSocket,
    tunnel: Tunn,
}
impl WgPeer {
    fn encrypted(result: TunnResult<'_>) -> Vec<u8> {
        match result {
            TunnResult::WriteToNetwork(bytes) => bytes.to_vec(),
            other => panic!("expected encrypted WG packet: {other:?}"),
        }
    }
    async fn connect(server: SocketAddr) -> Self {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        socket.connect(server).await.unwrap();
        let mut tunnel = Tunn::new(
            StaticSecret::from([42; 32]),
            PublicKey::from(&StaticSecret::from([11; 32])),
            None,
            None,
            7,
            None,
        );
        let mut input = vec![0; 65536];
        let mut output = vec![0; 65536];
        socket
            .send(&Self::encrypted(
                tunnel.format_handshake_initiation(&mut output, false),
            ))
            .await
            .unwrap();
        let n = socket.recv(&mut input).await.unwrap();
        socket
            .send(&Self::encrypted(tunnel.decapsulate(
                None,
                &input[..n],
                &mut output,
            )))
            .await
            .unwrap();
        Self { socket, tunnel }
    }
    async fn send(&mut self, packet: &[u8]) {
        let mut output = vec![0; 65536];
        self.socket
            .send(&Self::encrypted(
                self.tunnel.encapsulate(packet, &mut output),
            ))
            .await
            .unwrap();
    }
    async fn next_matching(&mut self, matches: impl Fn(&[u8]) -> bool) -> Vec<u8> {
        let mut input = vec![0; 65536];
        let mut output = vec![0; 65536];
        loop {
            let n = self.socket.recv(&mut input).await.unwrap();
            match self.tunnel.decapsulate(None, &input[..n], &mut output) {
                TunnResult::WriteToTunnelV4(packet, _) if matches(packet) => {
                    return packet.to_vec()
                }
                TunnResult::WriteToNetwork(bytes) => {
                    self.socket.send(bytes).await.unwrap();
                }
                _ => {}
            }
        }
    }
}
fn target_packet(packet: &[u8], protocol: u8, port: u16) -> bool {
    packet.len() >= 28
        && packet[0] == 0x45
        && packet[9] == protocol
        && packet[16..20] == TARGET_IP
        && u16::from_be_bytes([packet[22], packet[23]]) == port
}
fn source_port(packet: &[u8]) -> u16 {
    assert_eq!(packet[12..16], GATEWAY);
    let port = u16::from_be_bytes([packet[20], packet[21]]);
    assert!(port >= 49152);
    port
}
fn socket(ip: [u8; 4], port: u16) -> Address {
    Address::SocketAddress(SocketAddr::from((ip, port)))
}
fn udp_request(hy: bool, dest: &Address, session: u32, payload: &[u8]) -> Vec<u8> {
    let mut encoded = packet::encode(hy, session, 1, dest, payload, 1200).unwrap();
    assert_eq!(encoded.len(), 1);
    encoded.pop().unwrap()
}
async fn udp_response(
    c: &Connection,
    hy: bool,
    reliable: bool,
    session: u32,
    dest: &Address,
) -> Vec<u8> {
    let response = if reliable {
        c.accept_uni()
            .await
            .unwrap()
            .read_to_end(1024)
            .await
            .unwrap()
    } else {
        c.read_datagram().await.unwrap().to_vec()
    };
    match Reassembly::default().parse(&response, hy).await.unwrap() {
        Event::Packet(id, (address, payload)) => {
            assert_eq!(id, session);
            assert_eq!(&address, dest);
            payload
        }
        _ => panic!("expected a complete UDP response"),
    }
}
async fn udp_roundtrip(c: &Connection, peer: &mut WgPeer, hy: bool, reliable: bool, session: u32) {
    let dest = if reliable {
        Address::DomainNameAddress(TARGET_NAME.into(), PORT)
    } else {
        socket(TARGET_IP, PORT)
    };
    let request = udp_request(hy, &dest, session, b"private-udp");
    if reliable {
        let mut stream = c.open_uni().await.unwrap();
        stream.write_all(&request).await.unwrap();
        stream.finish().unwrap();
    } else {
        c.send_datagram(request.into()).unwrap();
    }
    let packet = peer.next_matching(|p| target_packet(p, 17, PORT)).await;
    assert_eq!(&packet[28..], b"private-udp");
    let nat_port = source_port(&packet);
    let mut reply = Vec::new();
    PacketBuilder::ipv4(TARGET_IP, GATEWAY, 64)
        .udp(PORT, nat_port)
        .write(&mut reply, b"private-udp-reply")
        .unwrap();
    peer.send(&reply).await;
    assert_eq!(
        udp_response(c, hy, reliable, session, &dest).await,
        b"private-udp-reply"
    );
}
async fn dns_roundtrip(c: &Connection, hy: bool) {
    use hickory_resolver::proto::{
        op::{Message, Query, ResponseCode},
        rr::{Name, RecordType},
    };
    let dns = socket(GATEWAY, 53);
    for (name, id, code) in [
        (TARGET_NAME, 51, ResponseCode::NoError),
        ("unknown.bifrost.internal", 52, ResponseCode::NXDomain),
    ] {
        let mut query = Message::query();
        query.metadata.id = id;
        query.add_query(Query::query(
            Name::from_ascii(format!("{name}.")).unwrap(),
            RecordType::A,
        ));
        let packet = udp_request(hy, &dns, u32::from(id), &query.to_vec().unwrap());
        c.send_datagram(packet.into()).unwrap();
        let answer = udp_response(c, hy, false, u32::from(id), &dns).await;
        let answer = Message::from_vec(&answer).unwrap();
        assert_eq!(answer.metadata.id, id);
        assert_eq!(answer.metadata.response_code, code);
        assert!(!answer.metadata.recursion_available);
        if code == ResponseCode::NoError {
            assert_eq!(answer.answers.len(), 1);
            assert!(answer.to_vec().unwrap().ends_with(&TARGET_IP));
        } else {
            assert!(answer.answers.is_empty());
        }
    }
    // Malformed/oversized DNS must be consumed, never resolved publicly.
    c.send_datagram(udp_request(hy, &dns, 53, &[0; 513]).into())
        .unwrap();
    assert!(timeout(Duration::from_millis(200), c.read_datagram())
        .await
        .is_err());
}
async fn open_private_tcp(
    c: &Connection,
    hy: bool,
    host: &str,
    port: u16,
) -> (quinn::SendStream, quinn::RecvStream) {
    if hy {
        return hy_request(c, &format!("{host}:{port}"), &[]).await;
    }
    let (mut send, recv) = c.open_bi().await.unwrap();
    let mut header = vec![5, 1];
    if let Ok(ip) = host.parse::<Ipv4Addr>() {
        header.push(1);
        header.extend(ip.octets());
    } else {
        header.extend([0, host.len() as u8]);
        header.extend(host.as_bytes());
    }
    header.extend(port.to_be_bytes());
    send.write_all(&header).await.unwrap();
    (send, recv)
}
async fn denied_tcp(c: &Connection, hy: bool, host: &str, port: u16) {
    let (_send, mut recv) = open_private_tcp(c, hy, host, port).await;
    let response = timeout(Duration::from_secs(2), recv.read_to_end(16))
        .await
        .expect("private denial must not hang");
    if hy {
        assert_eq!(response.unwrap(), [1, 0, 0]);
    } else if let Ok(bytes) = response {
        assert!(bytes.is_empty());
    }
}
async fn tcp_roundtrip(
    c: &Connection,
    peer: &mut WgPeer,
    hy: bool,
) -> (quinn::SendStream, quinn::RecvStream) {
    let (mut send, mut recv) = open_private_tcp(c, hy, TARGET_NAME, PORT).await;
    let syn = peer
        .next_matching(|p| target_packet(p, 6, PORT) && p.len() >= 40 && p[33] & 0x12 == 0x02)
        .await;
    let nat_port = source_port(&syn);
    let seq = u32::from_be_bytes(syn[24..28].try_into().unwrap());
    let peer_seq = 919000u32;
    let mut response = Vec::new();
    PacketBuilder::ipv4(TARGET_IP, GATEWAY, 64)
        .tcp(PORT, nat_port, peer_seq, 32768)
        .syn()
        .ack(seq.wrapping_add(1))
        .write(&mut response, &[])
        .unwrap();
    peer.send(&response).await;
    if hy {
        let mut status = [1; 3];
        recv.read_exact(&mut status).await.unwrap();
        assert_eq!(status, [0; 3]);
    }
    send.write_all(b"private-tcp").await.unwrap();
    let packet = peer
        .next_matching(|p| {
            target_packet(p, 6, PORT)
                && p.len() >= 40
                && u16::from_be_bytes([p[20], p[21]]) == nat_port
                && p.len() > 20 + usize::from(p[32] >> 4) * 4
        })
        .await;
    let offset = 20 + usize::from(packet[32] >> 4) * 4;
    assert_eq!(&packet[offset..], b"private-tcp");
    let seq = u32::from_be_bytes(packet[24..28].try_into().unwrap());
    let mut reply = Vec::new();
    PacketBuilder::ipv4(TARGET_IP, GATEWAY, 64)
        .tcp(PORT, nat_port, peer_seq.wrapping_add(1), 32768)
        .ack(seq.wrapping_add(11))
        .write(&mut reply, b"private-reply")
        .unwrap();
    peer.send(&reply).await;
    let mut answer = [0; 13];
    recv.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"private-reply");
    (send, recv)
}

// Exercise the real local admin mutation. Read persisted revision rather
// than assuming startup namespace reservation does not advance it.
async fn disable_account(state: Arc<crate::runtime::ProxyRuntime>, dir: &Path, id: &str) {
    let persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("devices.json")).unwrap()).unwrap();
    let revision = persisted["revision"].as_u64().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (stream, _peer) = listener.accept().await.unwrap();
        let service = hyper::service::service_fn(move |req| {
            let state = state.clone();
            async move {
                Ok::<_, std::convert::Infallible>(
                    bifrost_policy::policy::devices::handle(req, state.policies.clone()).await,
                )
            }
        });
        hyper::server::conn::http1::Builder::new()
            .serve_connection(hyper_util::rt::TokioIo::new(stream), service)
            .await
            .unwrap();
    });
    let body = serde_json::json!({"revision":revision,"action":"enable","id":id,"enabled":false})
        .to_string();
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "POST /_bifrost/api/policy/devices HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    assert!(
        response.starts_with(b"HTTP/1.1 200 "),
        "{:?}",
        String::from_utf8_lossy(&response)
    );
    task.await.unwrap();
    let persisted: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("devices.json")).unwrap()).unwrap();
    assert!(persisted["revision"].as_u64().unwrap() > revision);
    assert_eq!(persisted["rows"][id]["enabled"], false);
    assert_eq!(persisted["private_namespace_reserved"], true);
}

#[test]
fn quic_private_bridge_tcp_udp_acl_revocation() {
    const CHILD: &str = "BIFROST_TEST_PRIVATE_BRIDGE_DIRECTORY";
    if let Some(dir) = std::env::var_os(CHILD) {
        let dir = std::path::PathBuf::from(dir);
        // This process runs only this fixture. The default RulesStorage
        // constructor and every other storage helper are isolated too.
        bifrost_storage::set_data_dir(dir.clone());
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run_private_bridge(&dir));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let test_name = concat!(
        module_path!(),
        "::quic_private_bridge_tcp_udp_acl_revocation"
    );
    let test_name = test_name.split_once("::").unwrap().1;
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name])
        .env(CHILD, dir.path())
        .env("BIFROST_DATA_DIR", dir.path())
        .output()
        .unwrap();
    assert!(
        result.status.success() && String::from_utf8_lossy(&result.stdout).contains("1 passed"),
        "{result:?}"
    );
}
async fn run_private_bridge(dir: &Path) {
    timeout(Duration::from_secs(25), async {
        let wg = |name: &str, ip: [u8; 4], key: [u8; 32]| serde_json::json!({
            "protocol":"wireguard","name":name,"target":"auto","enabled":true,
            "secret":STANDARD.encode(key),"feed_secret":null,"address":Ipv4Addr::from(ip).to_string()
        });
        let proxy = |protocol: &str| serde_json::json!({
            "protocol":protocol,"name":"fixture","target":"auto","enabled":true,
            "secret":PRIVATE_PASSWORD,"feed_secret":null,"address":null
        });
        std::fs::write(dir.join("devices.json"), serde_json::to_vec(&serde_json::json!({
            "revision":1,
            "private_namespace_reserved":true,
            "rows": {
                (ORIGIN):wg("canonical-origin",[10,77,0,2],[41;32]),
                (TARGET):wg("private-target",TARGET_IP,[42;32]),
                (HY_ID):proxy("hysteria2"),
                (ID):proxy("tuic")
            },
            "private_bindings":{(HY_ID):ORIGIN,(ID):ORIGIN}
        })).unwrap()).unwrap();
        let key = STANDARD.encode([11;32]);
        let bootstrap = STANDARD.encode(PublicKey::from(&StaticSecret::from([99;32])).as_bytes());
        let acl = serde_json::json!({"rules":[{"from":ORIGIN,"to":TARGET,"tcp":[PORT],"udp":[PORT]}]}).to_string();
        let startup = serde_json::json!({(STARTUP_TUIC):STARTUP_PASSWORD}).to_string();
        let listeners = configured(dir, &[
            ("BIFROST_HYSTERIA2_LISTEN","127.0.0.1:0"),
            ("BIFROST_HYSTERIA2_NAME","localhost"),
            ("BIFROST_HYSTERIA2_PASSWORD",STARTUP_PASSWORD),
            ("BIFROST_TUIC_LISTEN","127.0.0.1:0"),
            ("BIFROST_TUIC_NAME","localhost"),
            ("BIFROST_TUIC_USERS",&startup),
            ("BIFROST_WIREGUARD_LISTEN","127.0.0.1:0"),
            ("BIFROST_WIREGUARD_PRIVATE_KEY",&key),
            ("BIFROST_WIREGUARD_PEER_PUBLIC_KEY",&bootstrap),
            ("BIFROST_WIREGUARD_PEER_IPS","10.77.0.254"),
            ("BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL",&acl),
        ]).await.unwrap();
        let endpoints: Vec<_> = listeners.quic.iter()
            .map(|q| (q.auth.protocol(), endpoint(q))).collect();
        let wg_addr = listeners.wireguard.as_ref().unwrap().local_addr().unwrap();
        let state = Arc::new(crate::runtime::ProxyRuntime::new(0)
            .with_config_manager(bifrost_storage::ConfigManager::new(dir.into()).unwrap()));
        let policies = state.policies.clone();
        assert!(policies.devices.private_network_reserved());
        state.runtime_config.write().await.enable_tls_interception = false;
        let server = ProxyServer::new(ProxyConfig::default()).with_admin_state_shared(state.clone());
        let task = tokio::spawn(async move { listeners.serve(&server).await });
        let mut peer = WgPeer::connect(wg_addr).await;
        timeout(Duration::from_secs(2), async {
            loop {
                if policies.devices.accounts("wireguard").iter()
                    .any(|account| account.id == TARGET && account.wireguard_status().online) { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();

        // The canonical origin never joins WG: its explicitly associated
        // HY2/TUIC credentials are the only private ingress authorities.
        for (protocol, (endpoint, addr)) in endpoints {
            let hy = protocol == "hysteria2";
            if hy {
                let unbound = endpoint.connect(addr, "localhost").unwrap().await.unwrap();
                let (_driver, mut sender) =
                    h3::client::new(h3_quinn::Connection::new(unbound.clone())).await.unwrap();
                let req=hyper::Request::post("https://hysteria/auth")
                    .header("hysteria-auth",STARTUP_PASSWORD).body(()).unwrap();
                let mut stream=sender.send_request(req).await.unwrap();
                stream.finish().await.unwrap();
                assert_eq!(stream.recv_response().await.unwrap().status(),233);
                denied_tcp(&unbound,true,TARGET_NAME,PORT).await;
                unbound.close(0u32.into(),b"");
            }
            let c=endpoint.connect(addr,"localhost").unwrap().await.unwrap();
            let _hy_session = if hy {
                let (driver,mut sender)=h3::client::new(h3_quinn::Connection::new(c.clone())).await.unwrap();
                let req=hyper::Request::post("https://hysteria/auth")
                    .header("hysteria-auth",PRIVATE_PASSWORD).body(()).unwrap();
                let mut stream=sender.send_request(req).await.unwrap();
                stream.finish().await.unwrap();
                assert_eq!(stream.recv_response().await.unwrap().status(),233);
                Some((driver,sender))
            } else {
                auth_tuic(&c,PRIVATE_PASSWORD).await;
                None
            };
            denied_tcp(&c,hy,"10.77.0.3",PORT+1).await;
            denied_tcp(&c,hy,"unknown.bifrost.internal",PORT).await;
            denied_tcp(&c,hy,"nested.invalid.bifrost.internal",PORT).await;
            let denied=socket(TARGET_IP,PORT+1);
            c.send_datagram(udp_request(hy,&denied,8,b"denied").into()).unwrap();
            assert!(timeout(Duration::from_millis(250),
                peer.next_matching(|p| target_packet(p,17,PORT+1))).await.is_err());
            dns_roundtrip(&c,hy).await;
            udp_roundtrip(&c,&mut peer,hy,false,9).await;
            if !hy {
                udp_roundtrip(&c,&mut peer,hy,true,10).await;
            }
            let (_send,mut recv)=tcp_roundtrip(&c,&mut peer,hy).await;
            let source_id=if hy { HY_ID } else { ID };
            disable_account(state.clone(),dir,source_id).await;
            assert!(!policies.devices.accounts(protocol).iter().any(|account| account.id == source_id));
            let closed=timeout(Duration::from_secs(2),recv.read_to_end(64)).await
                .expect("revoked source must close live private TCP");
            if let Ok(bytes)=closed { assert!(bytes.is_empty()); }
            // Whole-connection revocation may race the datagram or close QUIC
            // before sending; neither outcome may deliver to the peer.
            let _ = c.send_datagram(udp_request(hy,&socket(TARGET_IP,PORT),9,b"revoked").into());
            assert!(timeout(Duration::from_millis(250),
                peer.next_matching(|p| target_packet(p,17,PORT))).await.is_err());
            c.close(0u32.into(),b"");
        }
        task.abort();
    }).await.unwrap();
}
