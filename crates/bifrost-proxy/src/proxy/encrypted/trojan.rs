//! Trojan CONNECT and UDP ASSOCIATE inside an authenticated TLS transport.
use super::{
    routing::{self, DatagramRouter, MAX_UDP_PEERS},
    target as address, UdpFlow,
};
use crate::server::RulesResolver;
use sha2::{Digest, Sha224};
use shadowsocks::relay::socks5::Address;
use std::{
    collections::HashMap,
    io::{self, ErrorKind},
    net::SocketAddr,
    sync::Arc,
    time::Duration,
};
use subtle::{Choice, ConditionallySelectable, ConstantTimeEq};
use tokio::{
    io::{copy_bidirectional_with_sizes, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{lookup_host, TcpListener, UdpSocket},
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::TlsAcceptor;

const CONNECT: u8 = 1;
const UDP_ASSOCIATE: u8 = 3;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const UDP_IDLE: Duration = Duration::from_secs(120);
const MAX_CONNECTIONS: usize = 512;

fn token(password: &str) -> io::Result<String> {
    if password.is_empty() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "Empty Trojan password",
        ));
    }
    Ok(format!("{:x}", Sha224::digest(password)))
}

pub(crate) async fn handshake<S: AsyncWrite + Unpin>(
    stream: &mut S,
    password: &str,
    host: &str,
    port: u16,
    udp: bool,
) -> io::Result<()> {
    let mut request = token(password)?.into_bytes();
    request.extend_from_slice(b"\r\n");
    request.push(if udp { UDP_ASSOCIATE } else { CONNECT });
    address(host, port)?.write_to_buf(&mut request);
    request.extend_from_slice(b"\r\n");
    stream.write_all(&request).await?;
    stream.flush().await
}

async fn expect_crlf(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<()> {
    if reader.read_u16().await? != u16::from_be_bytes(*b"\r\n") {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "Invalid Trojan delimiter",
        ));
    }
    Ok(())
}

async fn read_request(
    reader: &mut (impl AsyncRead + Unpin),
    expected: &[String],
) -> io::Result<(u8, Address, usize)> {
    let mut supplied = [0; 56];
    reader.read_exact(&mut supplied).await?;
    // Compare every token so the position of a matching user stays private.
    let mut matched = Choice::from(0);
    let mut index = 0u64;
    for (i, candidate) in expected.iter().enumerate() {
        let same = supplied.as_slice().ct_eq(candidate.as_bytes());
        index.conditional_assign(&(i as u64), same);
        matched |= same;
    }
    if !bool::from(matched) {
        return Err(ErrorKind::PermissionDenied.into());
    }
    expect_crlf(reader).await?;
    let command = reader.read_u8().await?;
    if !matches!(command, CONNECT | UDP_ASSOCIATE) {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "Unknown Trojan command",
        ));
    }
    let target = Address::read_from(reader).await?;
    expect_crlf(reader).await?;
    Ok((command, target, index as usize))
}

async fn write_packet(
    writer: &mut (impl AsyncWrite + Unpin),
    peer: &Address,
    data: &[u8],
) -> io::Result<()> {
    let length = u16::try_from(data.len()).map_err(|_| ErrorKind::InvalidInput)?;
    let mut header = Vec::with_capacity(peer.serialized_len() + 4);
    peer.write_to_buf(&mut header);
    header.extend_from_slice(&length.to_be_bytes());
    header.extend_from_slice(b"\r\n");
    writer.write_all(&header).await?;
    writer.write_all(data).await?;
    writer.flush().await
}

async fn read_packet(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<(Address, Vec<u8>)> {
    let peer = Address::read_from(reader).await?;
    let length = reader.read_u16().await?;
    expect_crlf(reader).await?;
    let mut data = vec![0; usize::from(length)];
    reader.read_exact(&mut data).await?;
    Ok((peer, data))
}

pub(super) async fn resolve(peer: Address) -> io::Result<SocketAddr> {
    match peer {
        Address::SocketAddress(addr) => Ok(addr),
        Address::DomainNameAddress(host, port) => lookup_host((host.as_str(), port))
            .await?
            .next()
            .ok_or_else(|| ErrorKind::AddrNotAvailable.into()),
    }
}

pub(crate) async fn associate<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    password: &str,
    host: &str,
    port: u16,
    mut flow: UdpFlow,
) -> io::Result<()> {
    let destination = address(host, port)?;
    timeout(
        HANDSHAKE_TIMEOUT,
        handshake(&mut stream, password, host, port, true),
    )
    .await??;
    let (mut reader, mut writer) = tokio::io::split(stream);
    loop {
        // Preserve partial reply bytes when the local client sends another datagram.
        let next = read_packet(&mut reader);
        tokio::pin!(next);
        let (peer, data) = loop {
            tokio::select! {
                reply = &mut next => break reply?,
                packet = flow.rx.recv() => {
                    let Some(payload) = packet else { return Ok(()); };
                    timeout(HANDSHAKE_TIMEOUT, write_packet(&mut writer, &destination, &payload)).await??;
                    flow.sent(payload.len());
                }
                _ = tokio::time::sleep(UDP_IDLE) => return Ok(()),
            }
        };
        flow.reply(&peer, &destination, &data).await?;
    }
}

async fn receive(socket: &Option<UdpSocket>, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
    match socket {
        Some(socket) => socket.recv_from(buf).await,
        None => std::future::pending().await,
    }
}

async fn relay_udp(
    stream: impl AsyncRead + AsyncWrite + Unpin,
    rules: &dyn RulesResolver,
    dns: &crate::dns::DnsResolver,
    client: SocketAddr,
    peer: Option<super::inspect::Peer>,
) -> io::Result<()> {
    let mut router = DatagramRouter::new().with_peer(peer);
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut sockets = [None, None];
    let mut peers: HashMap<SocketAddr, Option<bifrost_admin::usage::Meter>> = HashMap::new();
    let mut v4 = vec![0; u16::MAX as usize];
    let mut v6 = vec![0; u16::MAX as usize];
    loop {
        // A reply can arrive partway through a frame. Keep the read future alive across replies.
        let next = read_packet(&mut reader);
        tokio::pin!(next);
        let (target, data) = loop {
            let (received, buf) = tokio::select! {
                packet = &mut next => break packet?,
                Some((peer, data)) = router.replies.recv() => {
                    timeout(HANDSHAKE_TIMEOUT, write_packet(&mut writer, &peer, &data)).await??;
                    continue;
                }
                reply = receive(&sockets[0], &mut v4) => (reply?, &v4),
                reply = receive(&sockets[1], &mut v6) => (reply?, &v6),
                _ = tokio::time::sleep(UDP_IDLE) => return Ok(()),
            };
            let (size, source) = received;
            if let Some(meter) = peers.get(&source) {
                if let Some(m) = meter {
                    m.add(0, size as u64);
                }
                timeout(
                    HANDSHAKE_TIMEOUT,
                    write_packet(&mut writer, &source.into(), &buf[..size]),
                )
                .await??;
            }
        };
        let Some((target, held)) = router.direct(rules, dns, client, target, &data).await? else {
            continue;
        };
        let packets = held.iter().chain(std::iter::once(&data));
        let peer = timeout(HANDSHAKE_TIMEOUT, resolve(target)).await??;
        if !peers.contains_key(&peer) && peers.len() >= MAX_UDP_PEERS {
            return Err(io::Error::new(ErrorKind::InvalidData, "Too many UDP peers"));
        }
        let meter = peers.entry(peer).or_insert_with(|| router.direct_meter());
        let slot = &mut sockets[usize::from(peer.is_ipv6())];
        let socket = match slot {
            Some(socket) => socket,
            None => slot.insert(
                UdpSocket::bind(if peer.is_ipv6() {
                    "[::]:0"
                } else {
                    "0.0.0.0:0"
                })
                .await?,
            ),
        };
        for packet in packets {
            let n = socket.send_to(packet, peer).await?;
            if let Some(m) = meter.as_ref() {
                m.add(n as u64, 0);
            }
        }
    }
}

pub(crate) async fn serve(
    listener: TcpListener,
    acceptor: TlsAcceptor,
    (passwords, endpoint): (
        Vec<(String, String)>,
        bifrost_admin::policy::devices::Endpoint,
    ),
    inspection: Option<Arc<super::inspect::Inspector>>,
    policies: Arc<bifrost_admin::policy::Center>,
    rules: Arc<dyn RulesResolver>,
    dns: Arc<crate::dns::DnsResolver>,
) -> io::Result<()> {
    let rules = routing::listener_rules(rules, "trojan://", &listener)?;
    policies
        .devices
        .attach("trojan", listener.local_addr()?.port(), endpoint, passwords);
    let mut sessions = JoinSet::<io::Result<()>>::new();
    let mut backoff = super::accept::Backoff::default();
    loop {
        tokio::select! {
            Some(done) = sessions.join_next(), if !sessions.is_empty() => {
                match done {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => tracing::debug!(kind = ?error.kind(), "Trojan session closed"),
                    Err(error) => tracing::warn!("Trojan session task failed: {error}"),
                }
            }
            incoming = backoff.accept(|| listener.accept()), if sessions.len() < MAX_CONNECTIONS => {
                let (tcp, client) = incoming?;
                let _ = tcp.set_nodelay(true);
                let rules = rules.clone();
                let dns = dns.clone();
                let acceptor = acceptor.clone();

                let policies = policies.clone();

                let inspector=inspection.clone();
                sessions.spawn(async move {
                    let accounts=policies.devices.accounts("trojan");
                    let expected=accounts.iter().map(|a|token(&a.secret)).collect::<io::Result<Vec<_>>>()?;
                    let (tls, command, target, index) = timeout(HANDSHAKE_TIMEOUT, async {
                        let mut tls = acceptor.accept(tcp).await?;
                        let (command, target, index) = read_request(&mut tls, &expected).await?;
                        Ok::<_, io::Error>((tls, command, target, index))
                    }).await??;
                    let account=&accounts[index];
                    super::device::run(account,async {
                    let mut tls=super::device::Meter(tls,account.connect(client));
                    if command==CONNECT&&super::device::feed(&target){
                        return timeout(HANDSHAKE_TIMEOUT,bifrost_admin::policy::TuicRuleFeed::for_protocol(policies,"trojan",&account.id).serve(tls)).await?;
                    }
                    let rules = routing::scoped(rules, policies, "trojan", &account.id);
                    let peer=super::inspect::peer(&inspector,&rules,"trojan",&account.id,client);
                    if command == UDP_ASSOCIATE {
                        return relay_udp(tls, rules.as_ref(), &dns, client,peer).await;
                    }
                    let (mut upstream,prefix)=match routing::connect(&mut tls,rules.as_ref(),&dns,target,"trojan",peer.as_ref()).await?{
                        routing::Next::Relay(up,n)=>(up,n),
                        routing::Next::Inspect(http)=>return http.tcp(tls).await,
                    };
                    // Read up to one full TLS record per direction.
                    let (sent, received) = copy_bidirectional_with_sizes(&mut tls, &mut upstream, 16 * 1024, 16 * 1024).await?;
                    tracing::debug!(protocol="trojan", uploaded=sent+prefix, downloaded=received, "encrypted relay finished");
                    Ok(())
                    }).await
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        routing::{dial, upstream},
        Downstream,
    };
    use super::*;
    use bifrost_tls::{generate_root_ca, DynamicCertGenerator, TlsConfig};
    use tokio::net::TcpStream;
    use tokio_rustls::TlsConnector;

    #[tokio::test]
    async fn request_header_matches_wire_format_and_preserves_following_bytes() {
        let mut bytes = Vec::new();
        handshake(&mut bytes, "password", "example.org", 443, false)
            .await
            .unwrap();
        assert_eq!(bytes, b"d63dc919e201d7bc4c825630d2cf25fdc93d4b2f0d46706d29038d01\r\n\x01\x03\x0bexample.org\x01\xbb\r\n");
        bytes.extend_from_slice(b"payload");
        let mut input = bytes.as_slice();
        let expected = [token("password").unwrap()];
        let (cmd, peer, _) = read_request(&mut input, &expected).await.unwrap();
        assert_eq!(cmd, CONNECT);
        assert_eq!(peer, Address::DomainNameAddress("example.org".into(), 443));
        assert_eq!(input, b"payload");
        assert_eq!(
            address("[::1]", 53).unwrap(),
            Address::SocketAddress("[::1]:53".parse().unwrap())
        );
        assert!(resolve(address("localhost", 53).unwrap())
            .await
            .unwrap()
            .ip()
            .is_loopback());
    }

    #[tokio::test]
    async fn rejects_bad_auth_and_malformed_frames() {
        assert!(token("").is_err());
        assert!(address("", 443).is_err());
        assert!(address(&"a".repeat(256), 443).is_err());
        let expected = [token("demo").unwrap()];
        let mut valid = Vec::new();
        handshake(&mut valid, "demo", "127.0.0.1", 80, false)
            .await
            .unwrap();
        let other = [token("other").unwrap()];
        for users in [&other[..], &[]] {
            let denied = read_request(&mut valid.as_slice(), users)
                .await
                .unwrap_err();
            assert_eq!(denied.kind(), ErrorKind::PermissionDenied);
            assert!(
                denied.get_ref().is_none(),
                "auth errors must carry no credentials"
            );
        }
        for (offset, value) in [(56, 0), (58, 2), (59, 255), (valid.len() - 1, 0)] {
            let mut invalid = valid.clone();
            invalid[offset] = value;
            assert!(read_request(&mut invalid.as_slice(), &expected)
                .await
                .is_err());
        }
        for n in [0, 10, 56, 58, 59, 60, valid.len() - 1] {
            assert!(read_request(&mut &valid[..n], &expected).await.is_err());
        }
        let peer = address("127.0.0.1", 53).unwrap();
        let mut packet = Vec::new();
        assert!(write_packet(&mut packet, &peer, &vec![0; 65_536])
            .await
            .is_err());
        write_packet(&mut packet, &peer, b"data").await.unwrap();
        packet.pop();
        assert!(read_packet(&mut packet.as_slice()).await.is_err());
        packet[9] = 0;
        assert_eq!(
            read_packet(&mut packet.as_slice())
                .await
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidData
        );
    }

    #[tokio::test]
    async fn partial_udp_reply_survives_outgoing_datagram_and_original_domain_is_preserved() {
        timeout(Duration::from_secs(5), async {
            let (mut server, client) = tokio::io::duplex(2);
            let (flow, tx, replies) = super::super::test_flow().await;
            let task = tokio::spawn(associate(client, "demo", "example.org", 53, flow));
            let peer = address("example.org", 53).unwrap();
            let request = read_request(&mut server, &[token("demo").unwrap()])
                .await
                .unwrap();
            assert_eq!(request, (UDP_ASSOCIATE, peer.clone(), 0));

            let mut frame = Vec::new();
            write_packet(&mut frame, &address("127.0.0.1", 53).unwrap(), b"reply")
                .await
                .unwrap();
            server.write_all(&frame[..3]).await.unwrap();
            tx.send(b"question".to_vec()).await.unwrap();
            assert_eq!(
                read_packet(&mut server).await.unwrap(),
                (peer.clone(), b"question".to_vec())
            );
            server.write_all(&frame[3..]).await.unwrap();
            let mut buf = [0; 32];
            let (n, _) = replies.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[10..n], b"reply");

            write_packet(&mut server, &peer, b"domain").await.unwrap();
            let (n, _) = replies.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[..n], b"\0\0\0\x03\x0bexample.org\x00\x35domain");
            let wrong = address("other.test", 53).unwrap();
            write_packet(&mut server, &wrong, b"invalid").await.unwrap();
            assert_eq!(
                task.await.unwrap().unwrap_err().kind(),
                ErrorKind::InvalidData
            );
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn tls_server_accepts_both_users_for_tcp_and_udp_and_rejects_unknown_users() {
        crate::ensure_crypto_provider();
        let ca = generate_root_ca().unwrap();
        let connector = TlsConnector::from(
            TlsConfig::build_client_config_with_custom_ca(vec![ca.certificate_der().unwrap()])
                .unwrap(),
        );
        let key = DynamicCertGenerator::issue_proxy_identity(ca.into(), "localhost").unwrap();
        let acceptor = TlsAcceptor::from(TlsConfig::build_server_config(&key).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let users = ["first-user", "second-user"];
        let server = tokio::spawn(serve(
            listener,
            acceptor,
            (
                users.map(|u| (u.into(), u.into())).into(),
                bifrost_admin::policy::devices::Endpoint::ReadOnly,
            ),
            None,
            Default::default(),
            Arc::new(crate::server::NoOpRulesResolver),
            Arc::new(crate::dns::DnsResolver::new(false)),
        ));
        let connect = || async {
            let stream = TcpStream::connect(addr).await.unwrap();
            connector
                .connect("localhost".try_into().unwrap(), stream)
                .await
                .unwrap()
        };
        timeout(Duration::from_secs(10), async {
            let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = target.local_addr().unwrap().port();
            let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let destination = udp.local_addr().unwrap();
            for (udp_request, target_port) in [(false, port), (true, destination.port())] {
                let mut bad = connect().await;
                let mut request = Vec::new();
                handshake(
                    &mut request,
                    "unregistered",
                    "127.0.0.1",
                    target_port,
                    udp_request,
                )
                .await
                .unwrap();
                if udp_request {
                    write_packet(&mut request, &destination.into(), b"rejected")
                        .await
                        .unwrap();
                }
                bad.write_all(&request).await.unwrap();
                assert!(bad.read_u8().await.is_err());
            }

            for user in users {
                let mut client = connect().await;
                handshake(&mut client, user, "127.0.0.1", port, false)
                    .await
                    .unwrap();
                let (mut peer, _) = target.accept().await.unwrap();
                client.write_u8(1).await.unwrap();
                assert_eq!(peer.read_u8().await.unwrap(), 1);
                peer.write_u8(2).await.unwrap();
                assert_eq!(client.read_u8().await.unwrap(), 2);
                client.shutdown().await.unwrap();
                peer.shutdown().await.unwrap();

                let (flow, tx, replies) = super::super::test_flow().await;
                let task = tokio::spawn(associate(
                    connect().await,
                    user,
                    "127.0.0.1",
                    destination.port(),
                    flow,
                ));
                let mut buf = [0; 32];
                let mut remote = None;
                for packet in [b"first".as_slice(), b"next"] {
                    tx.send(packet.to_vec()).await.unwrap();
                    let (n, relay) = udp.recv_from(&mut buf).await.unwrap();
                    assert_eq!(&buf[..n], packet);
                    assert_eq!(*remote.get_or_insert(relay), relay);
                    for reply in [b"a", b"b"] {
                        udp.send_to(reply, relay).await.unwrap();
                        let (n, _) = replies.recv_from(&mut buf).await.unwrap();
                        assert_eq!(&buf[8..10], &destination.port().to_be_bytes());
                        assert_eq!(&buf[10..n], reply);
                    }
                }
                drop(tx);
                task.await.unwrap().unwrap();
            }
        })
        .await
        .unwrap();
        server.abort();
    }

    struct Route<'a>(&'a str, crate::server::ResolvedRules);

    impl RulesResolver for Route<'_> {
        fn resolve_with_context(
            &self,
            url: &str,
            method: &str,
            _: &std::collections::HashMap<String, String>,
            _: &std::collections::HashMap<String, String>,
        ) -> crate::server::ResolvedRules {
            assert_eq!(url, self.0);
            assert!(matches!(method, "GET" | "CONNECT"));
            self.1.clone()
        }
    }

    #[tokio::test]
    async fn routing_uses_authority_and_never_retries_direct_after_proxy_error() {
        let dns = crate::dns::DnsResolver::new(false);
        let mut rules = Route(
            "https://chat.example:443/",
            crate::server::ResolvedRules {
                proxy: Some("invalid host".into()),
                ..Default::default()
            },
        );
        let target = address("chat.example", 443).unwrap();
        assert_eq!(
            upstream(&rules, &dns, &mut target.clone(), true, None)
                .await
                .unwrap()
                .0,
            rules.1.proxy
        );
        assert!(dial(&rules, &dns, target.clone(), None).await.is_err());
        let mut rewritten = target.clone();
        rules.1.host = Some("other.example:9000".into());
        assert_eq!(
            upstream(&rules, &dns, &mut rewritten, false, None)
                .await
                .unwrap()
                .0,
            None
        );
        assert_eq!(rewritten, address("other.example", 9000).unwrap());
        rules.1.host = Some("invalid host".into());
        assert!(upstream(&rules, &dns, &mut target.clone(), false, None)
            .await
            .is_err());
        rules.1.ignored.host = true;
        assert_eq!(
            upstream(&rules, &dns, &mut target.clone(), false, None)
                .await
                .unwrap()
                .0,
            rules.1.proxy
        );
        rules.1.ignored.all = true;
        assert_eq!(
            upstream(&rules, &dns, &mut target.clone(), false, None)
                .await
                .unwrap()
                .0,
            None
        );
        rules.0 = "http://[::1]:8080/";
        assert_eq!(
            upstream(
                &rules,
                &dns,
                &mut address("::1", 8080).unwrap(),
                false,
                None
            )
            .await
            .unwrap()
            .0,
            None
        );
        for host in ["a@b", "a/b", "a\r\nb", "a:443"] {
            assert!(
                upstream(&rules, &dns, &mut address(host, 443).unwrap(), true, None)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn udp_reply_channel_preserves_address_and_closes_with_ingress() {
        let (tx, mut replies) = tokio::sync::mpsc::channel(1);
        let flow = UdpFlow {
            downstream: Downstream::Encrypted(tx, None),
            rx: tokio::sync::mpsc::channel(1).1,
        };
        let dest = address("chat.example", 443).unwrap();
        flow.sent(4);
        flow.reply(&dest, &dest, b"pong").await.unwrap();
        assert_eq!(
            replies.recv().await.unwrap(),
            (dest.clone(), b"pong".to_vec())
        );
        drop(replies);
        assert!(flow.reply(&dest, &dest, b"pong").await.is_err());
    }

    #[tokio::test]
    async fn unsupported_and_unavailable_udp_routes_do_not_fall_back() {
        let target = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = target.local_addr().unwrap();
        let dest = Address::SocketAddress(addr);
        for proxy in [
            "http://localhost:8080",
            "trojan://localhost:1234?env=UNCONFIGURED_TEST",
        ] {
            let (mut client, server) = tokio::io::duplex(512);
            let url = format!("http://{addr}/");
            let rules = Route(
                &url,
                crate::server::ResolvedRules {
                    proxy: Some(proxy.into()),
                    ..Default::default()
                },
            );
            write_packet(&mut client, &dest, b"drop").await.unwrap();
            client.shutdown().await.unwrap();

            let err = relay_udp(
                server,
                &rules,
                &crate::dns::DnsResolver::new(false),
                addr,
                None,
            )
            .await
            .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::UnexpectedEof);
            assert_eq!(
                target.try_recv(&mut [0; 8]).unwrap_err().kind(),
                ErrorKind::WouldBlock
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn idle_udp_association_closes() {
        let (_client, server) = tokio::io::duplex(64);
        let server_task = tokio::spawn(async move {
            relay_udp(
                server,
                &crate::server::NoOpRulesResolver,
                &crate::dns::DnsResolver::new(false),
                "127.0.0.1:12345".parse().unwrap(),
                None,
            )
            .await
        });
        let (flow, _tx, _replies) = super::super::test_flow().await;
        let (client, _server) = tokio::io::duplex(128);
        let client_task = tokio::spawn(associate(client, "demo", "127.0.0.1", 53, flow));
        tokio::task::yield_now().await;
        tokio::time::advance(UDP_IDLE).await;
        server_task.await.unwrap().unwrap();
        client_task.await.unwrap().unwrap();
    }
}
