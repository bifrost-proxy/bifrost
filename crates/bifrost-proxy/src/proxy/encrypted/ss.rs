//! Shadowsocks transport. The protocol library owns framing, key derivation and AEAD.
use std::{
    collections::HashMap,
    io,
    net::SocketAddr,
    sync::{Arc, LazyLock},
    time::Duration,
};

use bytes::BytesMut;
use shadowsocks::{
    config::{ReplayAttackPolicy, ServerType},
    context::{Context, SharedContext},
    relay::{
        socks5::Address,
        tcprelay::proxy_stream::ProxyServerStream,
        udprelay::{
            crypto_io::{
                decrypt_client_payload, decrypt_server_payload, encrypt_client_payload,
                encrypt_server_payload,
            },
            options::UdpSocketControlData,
            MAXIMUM_UDP_PAYLOAD_SIZE,
        },
    },
    ProxyClientStream, ServerAddr, ServerConfig,
};
use tokio::{
    io::{copy_bidirectional, AsyncWriteExt},
    net::{lookup_host, TcpListener, TcpStream, UdpSocket},
    sync::mpsc,
    task::JoinSet,
    time::{sleep, timeout},
};

use super::target;
use crate::utils::upstream_stability::connect_tcp;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_SESSIONS: usize = 512;
const MAX_UDP_FLOWS: usize = 256;
const UDP_IDLE: Duration = Duration::from_secs(60);

fn context(role: ServerType) -> SharedContext {
    let mut context = Context::new(role);
    context.set_replay_attack_policy(ReplayAttackPolicy::Reject);
    Arc::new(context)
}

static CLIENT: LazyLock<SharedContext> = LazyLock::new(|| context(ServerType::Local));

fn config(addr: impl Into<ServerAddr>, method: &str, password: &str) -> io::Result<ServerConfig> {
    if password.is_empty()
        || !matches!(
            method,
            "aes-128-gcm"
                | "aes-256-gcm"
                | "chacha20-ietf-poly1305"
                | "xchacha20-ietf-poly1305"
                | "2022-blake3-aes-128-gcm"
                | "2022-blake3-aes-256-gcm"
                | "2022-blake3-chacha20-poly1305"
        )
    {
        return Err(io::Error::other(
            "Missing password or unsupported Shadowsocks cipher",
        ));
    }
    let cipher = method
        .parse()
        .map_err(|_| io::Error::other("Unsupported Shadowsocks cipher"))?;
    ServerConfig::new(addr, password, cipher)
        .map_err(|_| io::Error::other("Invalid Shadowsocks key"))
}

pub(crate) type ClientStream = ProxyClientStream<TcpStream>;

pub(crate) async fn client(
    stream: TcpStream,
    method: &str,
    password: &str,
    host: &str,
    port: u16,
) -> io::Result<ClientStream> {
    let config = config(stream.peer_addr()?, method, password)?;
    let mut proxy =
        ProxyClientStream::from_stream(CLIENT.clone(), stream, &config, target(host, port)?);
    // A zero-length first write emits the address for server-first protocols.
    // AEAD 2022 requires payload or nonempty padding, so wait for application data.
    if !config.method().is_aead_2022() {
        let _ = timeout(CONNECT_TIMEOUT, proxy.write(&[])).await??;
    }
    Ok(proxy)
}

async fn connected_udp(endpoint: impl tokio::net::ToSocketAddrs) -> io::Result<UdpSocket> {
    let address = timeout(CONNECT_TIMEOUT, lookup_host(endpoint))
        .await??
        .next()
        .ok_or_else(|| io::Error::other("No UDP target address"))?;
    let socket = UdpSocket::bind(if address.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    })
    .await?;
    socket.connect(address).await?;
    Ok(socket)
}

pub(crate) async fn associate(
    server: &str,
    method: &str,
    password: &str,
    host: &str,
    port: u16,
    mut flow: super::UdpFlow,
) -> io::Result<()> {
    let endpoint = server
        .parse::<ServerAddr>()
        .map_err(|_| io::Error::other("Invalid Shadowsocks server"))?;
    let cfg = config(endpoint, method, password)?;
    let dest = target(host, port)?;
    let socket = connected_udp(server).await?;
    let mut control = UdpSocketControlData::default();
    control.client_session_id = rand::random();
    let mut buf = vec![0; MAXIMUM_UDP_PAYLOAD_SIZE];
    let mut packet = BytesMut::new();
    loop {
        tokio::select! {
            input = flow.rx.recv() => {
                let Some(payload) = input else { return Ok(()) };
                packet.clear();
                encrypt_client_payload(&CLIENT, cfg.method(), cfg.key(), &dest, &control, cfg.identity_keys(), &payload, &mut packet);
                socket.send(&packet).await?;
                control.packet_id += 1;
            }
            n = socket.recv(&mut buf) => {
                let Some((len, src, _)) = decode(&CLIENT, &cfg, &mut buf[..n?], Some(control.client_session_id)) else {
                    continue;
                };
                flow.reply(&src, &dest, &buf[..len]).await?;
            }
            _ = sleep(UDP_IDLE) => return Ok(()),
        }
    }
}

// The protocol library verifies AEAD and 2022 timestamps. Record only
// authenticated salts or (sender session ID, packet ID) pairs.
fn decode(
    context: &Context,
    cfg: &ServerConfig,
    packet: &mut [u8],
    expected_client: Option<u64>,
) -> Option<(usize, Address, u64)> {
    let method = cfg.method();
    let mut nonce = packet.get(..method.salt_len())?.to_vec();
    let (n, dst, control) = if expected_client.is_some() {
        decrypt_server_payload(context, method, cfg.key(), packet).ok()?
    } else {
        decrypt_client_payload(context, method, cfg.key(), packet, None).ok()?
    };
    let session = if let Some(ctrl) = control {
        let sender = if let Some(id) = expected_client {
            if ctrl.client_session_id != id {
                return None;
            }
            ctrl.server_session_id
        } else {
            ctrl.client_session_id
        };
        nonce.clear();
        nonce.extend_from_slice(&sender.to_be_bytes());
        nonce.extend_from_slice(&ctrl.packet_id.to_be_bytes());
        ctrl.client_session_id
    } else {
        0
    };
    context.check_nonce_replay(method, &nonce).ok()?;
    Some((n, dst, session))
}

pub(crate) struct Listener {
    tcp: TcpListener,
    udp: UdpSocket,
    context: SharedContext,
    config: ServerConfig,
}

pub(crate) async fn bind(addr: SocketAddr, method: &str, password: &str) -> io::Result<Listener> {
    let config = config(addr, method, password)?;
    if !config.identity_keys().is_empty() {
        return Err(io::Error::other("Expected a single Shadowsocks server key"));
    }
    let tcp = TcpListener::bind(addr).await?;
    let udp = UdpSocket::bind(tcp.local_addr()?).await?;
    Ok(Listener {
        tcp,
        udp,
        context: context(ServerType::Server),
        config,
    })
}

impl Listener {
    pub(crate) async fn serve(self) -> io::Result<()> {
        let server = Arc::new(self);
        let mut tasks = JoinSet::new();
        let mut flows = HashMap::<_, mpsc::Sender<Vec<u8>>>::new();
        let mut packet = vec![0; MAXIMUM_UDP_PAYLOAD_SIZE];
        loop {
            tokio::select! {
                accepted = server.tcp.accept(), if tasks.len() < MAX_SESSIONS => {
                    let (stream, _) = accepted?;
                    tasks.spawn(server.clone().relay_tcp(stream));
                }
                received = server.udp.recv_from(&mut packet) => {
                    let (len, peer) = received?;
                    let Some((n, dst, session)) = decode(&server.context, &server.config, &mut packet[..len], None) else {
                        continue;
                    };
                    let key = (peer, session, dst.clone());
                    if let Some(tx) = flows.get(&key).filter(|tx| !tx.is_closed()) {
                        let _ = tx.try_send(packet[..n].to_vec());
                        continue;
                    }
                    flows.retain(|_, tx| !tx.is_closed());
                    if flows.len() < MAX_UDP_FLOWS && tasks.len() < MAX_SESSIONS {
                        let (tx, rx) = mpsc::channel(8);
                        let _ = tx.try_send(packet[..n].to_vec());
                        flows.insert(key, tx);
                        tasks.spawn(server.clone().relay_udp(peer, dst, session, rx));
                    }
                }
                Some(result) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(error) = result {
                        tracing::warn!("Shadowsocks relay task failed: {error}");
                    }
                }
            }
        }
    }

    async fn relay_tcp(self: Arc<Self>, stream: TcpStream) -> io::Result<()> {
        let mut inbound = ProxyServerStream::from_stream(
            self.context.clone(),
            stream,
            self.config.method(),
            self.config.key(),
        );
        let dst = timeout(CONNECT_TIMEOUT, inbound.handshake()).await??;
        let mut outbound =
            timeout(CONNECT_TIMEOUT, connect_tcp((dst.host(), dst.port()))).await??;
        copy_bidirectional(&mut inbound, &mut outbound).await?;
        Ok(())
    }

    async fn relay_udp(
        self: Arc<Self>,
        peer: SocketAddr,
        dst: Address,
        session: u64,
        mut rx: mpsc::Receiver<Vec<u8>>,
    ) -> io::Result<()> {
        let socket = connected_udp((dst.host(), dst.port())).await?;
        let address = socket.peer_addr()?;
        let mut control = UdpSocketControlData::default();
        control.client_session_id = session;
        control.server_session_id = rand::random();
        let mut buf = vec![0; MAXIMUM_UDP_PAYLOAD_SIZE];
        let mut reply = BytesMut::new();
        loop {
            tokio::select! {
                Some(payload) = rx.recv() => { socket.send(&payload).await?; }
                n = socket.recv(&mut buf) => {
                    reply.clear();
                    encrypt_server_payload(
                        &self.context, self.config.method(), self.config.key(), &address.into(),
                        &control, &buf[..n?], &mut reply,
                    );
                    self.udp.send_to(&reply, peer).await?;
                    control.packet_id += 1;
                }
                _ = sleep(UDP_IDLE) => return Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadowsocks::ProxySocket;
    use tokio::io::AsyncReadExt;

    const KEY_128: &str = "AAECAwQFBgcICQoLDA0ODw==";
    const KEY_256: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
    const LOCAL: &str = "127.0.0.1:0";

    #[tokio::test]
    async fn tcp_udp_and_replay_for_supported_methods() {
        for (method, pass) in [
            ("aes-128-gcm", "test"),
            ("aes-256-gcm", "test"),
            ("chacha20-ietf-poly1305", "test"),
            ("xchacha20-ietf-poly1305", "test"),
            ("2022-blake3-aes-128-gcm", KEY_128),
            ("2022-blake3-aes-256-gcm", KEY_256),
            ("2022-blake3-chacha20-poly1305", KEY_256),
        ] {
            timeout(CONNECT_TIMEOUT, round_trip(method, pass))
                .await
                .unwrap_or_else(|_| panic!("timeout for {method}"))
                .unwrap();
        }
    }

    async fn round_trip(method: &str, pass: &str) -> io::Result<()> {
        let listener = bind(LOCAL.parse().unwrap(), method, pass).await?;
        let addr = listener.tcp.local_addr()?;
        let origin = TcpListener::bind(LOCAL).await?;
        let dst = origin.local_addr()?;
        let udp = UdpSocket::bind(dst).await?;
        let cfg = &listener.config;
        let mut packet = BytesMut::new();
        encrypt_client_payload(
            &CLIENT,
            cfg.method(),
            cfg.key(),
            &dst.into(),
            &UdpSocketControlData::default(),
            &[],
            b"test",
            &mut packet,
        );
        let mut tampered = packet.to_vec();
        *tampered.last_mut().unwrap() ^= 1;
        assert!(decode(&listener.context, cfg, &mut tampered, None).is_none());
        assert!(decode(&listener.context, cfg, &mut packet.to_vec(), None).is_some());
        assert!(decode(&listener.context, cfg, &mut packet, None).is_none());

        let server = tokio::spawn(listener.serve());
        let stream = TcpStream::connect(addr).await?;
        let mut io = client(stream, method, pass, "127.0.0.1", dst.port()).await?;
        io.write_all(b"message").await?;
        let (mut peer, _) = origin.accept().await?;
        let mut buf = [0; 7];
        peer.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"message");
        peer.write_all(b"respond").await?;
        io.read_exact(&mut buf).await?;
        assert_eq!(&buf, b"respond");
        let endpoint = addr.to_string();
        let (flow, tx, replies) = super::super::test_flow().await;
        let request = associate(&endpoint, method, pass, "127.0.0.1", dst.port(), flow);
        let respond = async {
            tx.send(b"example".to_vec()).await.unwrap();
            let (n, from) = udp.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[..n], b"example");
            let mut frame = [0; 32];
            for reply in [b"first", b"again"] {
                udp.send_to(reply, from).await.unwrap();
                let (n, _) = replies.recv_from(&mut frame).await.unwrap();
                assert_eq!(&frame[10..n], reply);
                assert_eq!(&frame[8..10], &dst.port().to_be_bytes());
            }
            drop(tx);
        };
        let (result, ()) = tokio::join!(request, respond);
        result?;
        server.abort();
        Ok(())
    }

    #[test]
    fn udp_response_requires_matching_client_session_and_fresh_packet_id() {
        let peer: SocketAddr = LOCAL.parse().unwrap();
        let cfg = config(peer, "2022-blake3-aes-256-gcm", KEY_256).unwrap();
        let mut reply = BytesMut::new();
        let mut control = UdpSocketControlData::default();
        control.client_session_id = 2;
        control.server_session_id = rand::random();
        encrypt_server_payload(
            &CLIENT,
            cfg.method(),
            cfg.key(),
            &peer.into(),
            &control,
            b"response",
            &mut reply,
        );
        assert!(decode(&CLIENT, &cfg, &mut reply.to_vec(), Some(1)).is_none());
        assert!(decode(&CLIENT, &cfg, &mut reply.to_vec(), Some(2)).is_some());
        assert!(decode(&CLIENT, &cfg, &mut reply, Some(2)).is_none());
    }

    #[tokio::test]
    async fn udp_association_keeps_source_port_and_rejects_replayed_packets() -> io::Result<()> {
        let method = "2022-blake3-aes-128-gcm";
        let listener = bind(LOCAL.parse().unwrap(), method, KEY_128).await?;
        let addr = listener.udp.local_addr()?;
        let origin = UdpSocket::bind(LOCAL).await?;
        let dst = origin.local_addr()?;
        let cfg = config(addr, method, KEY_128)?;
        let peer = ProxySocket::connect(CLIENT.clone(), &cfg).await?;
        let mut ctrl = UdpSocketControlData::default();
        ctrl.client_session_id = rand::random();
        let server = tokio::spawn(listener.serve());
        let mut data = [0; 512];
        let mut association = None;
        for id in 0..2 {
            if id == 1 {
                peer.send_with_ctrl(&dst.into(), &ctrl, b"replay").await?;
            }
            ctrl.packet_id = id;
            peer.send_with_ctrl(&dst.into(), &ctrl, b"ping").await?;
            let (n, src) = timeout(CONNECT_TIMEOUT, origin.recv_from(&mut data)).await??;
            assert_eq!(&data[..n], b"ping");
            origin.send_to(b"pong", src).await?;
            let (n, _, _, reply) =
                timeout(CONNECT_TIMEOUT, peer.recv_with_ctrl(&mut data)).await??;
            let reply = reply.unwrap();
            assert_eq!(&data[..n], b"pong");
            assert_eq!(reply.client_session_id, ctrl.client_session_id);
            assert_eq!(reply.packet_id, id);
            let identity = (src, reply.server_session_id);
            assert_eq!(*association.get_or_insert(identity), identity);
        }
        server.abort();
        Ok(())
    }

    #[tokio::test]
    async fn invalid_credentials_are_rejected_before_forwarding() -> io::Result<()> {
        let addr: SocketAddr = LOCAL.parse().unwrap();
        for (method, key) in [
            ("none", "unsafe"),
            ("aes-256-gcm", ""),
            ("2022-blake3-aes-128-gcm", KEY_256),
        ] {
            assert!(bind(addr, method, key).await.is_err());
        }
        let chained_keys = format!("{KEY_128}:{KEY_128}");
        assert!(bind(addr, "2022-blake3-aes-128-gcm", &chained_keys)
            .await
            .is_err());
        assert!(target(&"x".repeat(256), 8080).is_err());
        assert!(matches!(
            target("test.invalid", 443)?,
            Address::DomainNameAddress(..)
        ));
        let server = Arc::new(bind(addr, "aes-128-gcm", "correct").await?);
        let stream = TcpStream::connect(server.tcp.local_addr()?).await?;
        let (inbound, _) = server.tcp.accept().await?;
        let origin = TcpListener::bind(addr).await?;
        let mut proxy = client(
            stream,
            "aes-128-gcm",
            "incorrect",
            "127.0.0.1",
            origin.local_addr()?.port(),
        )
        .await?;
        proxy.write_all(b"payload").await?;
        proxy.shutdown().await?;
        assert!(timeout(CONNECT_TIMEOUT, server.relay_tcp(inbound))
            .await?
            .is_err());
        Ok(())
    }
}
