use super::*;
use parking_lot::Mutex as SyncMutex;

const MAX_HYSTERIA_TICKET_ENTRIES: usize = 128;

// Strictly isolated by PoolKey (protocol, endpoint, server_name, credentials, CA, pins, tuning).
// Populated only AFTER a verified 1-RTT handshake, pin check, and HTTP 233 authentication.
static HYSTERIA_TICKETS: LazyLock<SyncMutex<HashMap<PoolKey, quinn::ClientConfig>>> =
    LazyLock::new(|| SyncMutex::new(HashMap::new()));

pub(super) fn clear_hysteria_tickets() {
    HYSTERIA_TICKETS.lock().clear();
}

pub(super) fn cache_hysteria_config(key: PoolKey, cfg: quinn::ClientConfig) {
    let mut map = HYSTERIA_TICKETS.lock();
    if map.len() >= MAX_HYSTERIA_TICKET_ENTRIES && !map.contains_key(&key) {
        map.clear();
    }
    map.insert(key, cfg);
}

// The immutable VPN client owns the ticket cache. Never share a verifier
// across profiles, different roots, pins or credentials.
pub(super) fn config(
    spec: &QuicUpstreamSpec,
    key: &PoolKey,
) -> Result<(quinn::ClientConfig, bool)> {
    if let Options::TuicEarly(cache) = &spec.options {
        if let Some(cfg) = cache.get() {
            return Ok((cfg.clone(), true));
        }
        let cfg = build_client_config(spec)?;
        return Ok((cache.get_or_init(|| cfg).clone(), false));
    }
    if matches!(spec.protocol, QuicUpstreamProtocol::Hysteria2) && spec.tuning.zero_rtt_handshake {
        if let Some(cfg) = HYSTERIA_TICKETS.lock().get(key).cloned() {
            return Ok((cfg, true));
        }
    }
    Ok((build_client_config(spec)?, false))
}

pub(super) async fn handshake(
    connecting: quinn::Connecting,
    options: &Options,
    dial_timeout: Duration,
) -> Result<Connection> {
    timeout(dial_timeout, async {
        let connecting = if matches!(options, Options::TuicEarly(_)) {
            match connecting.into_0rtt() {
                Ok((connection, accepted)) => {
                    // TUIC v5 heartbeat is idempotent. Do not replay an application
                    // request or derive authentication material from early secrets.
                    let _ = connection.send_datagram(Bytes::from_static(&[5, 4]));
                    let resumed = accepted.await;
                    tracing::debug!(resumed, "TUIC early handshake completed");
                    if let Some(e) = connection.close_reason() {
                        return Err(e);
                    }
                    return Ok(connection);
                }
                Err(first) => first,
            }
        } else {
            connecting
        };
        connecting.await
    })
    .await
    .map_err(|_| BifrostError::Network("QUIC upstream handshake timed out".into()))?
    .map_err(|e| BifrostError::Tls(format!("QUIC upstream handshake failed: {e}")))
}

fn verify_connection_pins(connection: &Connection, pins: &[[u8; 32]]) -> Result<()> {
    if pins.is_empty() {
        return Ok(());
    }
    let certs = connection
        .peer_identity()
        .and_then(|v| v.downcast::<Vec<CertificateDer<'static>>>().ok());
    crate::vpn_egress::verify_key(pins, certs.as_deref().map(Vec::as_slice))
        .map_err(|e| BifrostError::Tls(e.to_string()))
}

/// Complete Hysteria 2 QUIC handshake + HTTP/3 POST /auth.
/// When a verified per-profile session ticket is available and `zero_rtt` is enabled,
/// sends the idempotent H3 SETTINGS + POST /auth in the 0-RTT flight and waits for
/// BOTH full 1-RTT TLS confirmation (`accepted`) + pin check AND HTTP 233 before
/// returning, so no application stream can ever run on unverified 0-RTT state.
pub(super) async fn hysteria_handshake_and_auth(
    connecting: quinn::Connecting,
    password: &str,
    pins: &[[u8; 32]],
    zero_rtt: bool,
    dial_timeout: Duration,
) -> Result<(Connection, H3ClientKeepalive)> {
    if zero_rtt {
        match connecting.into_0rtt() {
            Ok((connection, accepted)) => {
                let auth_fut = authenticate_hysteria2(&connection, password);
                let (resumed, auth_res) =
                    timeout(dial_timeout, async { tokio::join!(accepted, auth_fut) })
                        .await
                        .map_err(|_| {
                            BifrostError::Network(
                                "Hysteria 2 0-RTT handshake/auth timed out".into(),
                            )
                        })?;
                tracing::debug!(resumed, "Hysteria 2 0-RTT handshake completed");
                if let Some(reason) = connection.close_reason() {
                    return Err(BifrostError::Tls(format!(
                        "Hysteria 2 connection closed during 0-RTT handshake: {reason}"
                    )));
                }
                verify_connection_pins(&connection, pins)?;
                let h3 = if resumed {
                    auth_res?
                } else {
                    match auth_res {
                        Ok(h3) => h3,
                        Err(_) => {
                            // Server declined 0-RTT early data; the 1-RTT QUIC connection is
                            // now established, so cleanly re-run H3 auth over 1-RTT.
                            timeout(dial_timeout, authenticate_hysteria2(&connection, password))
                                .await
                                .map_err(|_| {
                                    BifrostError::Network(
                                        "Hysteria 2 upstream auth timed out".into(),
                                    )
                                })??
                        }
                    }
                };
                return Ok((connection, h3));
            }
            Err(first) => {
                let connection = timeout(dial_timeout, first)
                    .await
                    .map_err(|_| BifrostError::Network("QUIC upstream handshake timed out".into()))?
                    .map_err(|e| {
                        BifrostError::Tls(format!("QUIC upstream handshake failed: {e}"))
                    })?;
                verify_connection_pins(&connection, pins)?;
                let h3 = timeout(dial_timeout, authenticate_hysteria2(&connection, password))
                    .await
                    .map_err(|_| {
                        BifrostError::Network("Hysteria 2 upstream auth timed out".into())
                    })??;
                return Ok((connection, h3));
            }
        }
    }
    let connection = timeout(dial_timeout, connecting)
        .await
        .map_err(|_| BifrostError::Network("QUIC upstream handshake timed out".into()))?
        .map_err(|e| BifrostError::Tls(format!("QUIC upstream handshake failed: {e}")))?;
    verify_connection_pins(&connection, pins)?;
    let h3 = timeout(dial_timeout, authenticate_hysteria2(&connection, password))
        .await
        .map_err(|_| BifrostError::Network("Hysteria 2 upstream auth timed out".into()))??;
    Ok((connection, h3))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn tuic_ticket_is_reused_only_after_a_verified_first_connection() {
        crate::ensure_crypto_provider();
        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let mut tls = bifrost_tls::server_config_builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der())
                    .into(),
            )
            .unwrap();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        tls.max_early_data_size = u32::MAX;
        let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls.clone()).unwrap();
        let server = Endpoint::server(
            quinn::ServerConfig::with_crypto(Arc::new(crypto)),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let addr = server.local_addr().unwrap();
        let mut spec = QuicUpstreamSpec {
            protocol: QuicUpstreamProtocol::Tuic,
            host: "127.0.0.1".into(),
            port: addr.port(),
            server_name: "localhost".into(),
            uuid: Some(Uuid::new_v4()),
            password: "secret".into(),
            ech: None,
            ca_pem: Some(leaf.cert.pem()),
            pins: vec![],
            options: Options::Plain,
            udp_relay_mode: TuicUdpRelayMode::Native,
            tuning: Default::default(),
        };
        let plain = spec.pool_key();
        spec.options = Options::Hysteria(Arc::new(
            HysteriaOptions::new(Some("test".into()), vec![], Duration::from_secs(30)).unwrap(),
        ));
        let hy = spec.pool_key();
        assert_ne!(plain, hy);
        spec.options = Options::TuicEarly(Default::default());
        assert_ne!(plain, spec.pool_key());
        assert_ne!(hy, spec.pool_key());
        let exchange = async {
            for attempt in 0..3 {
                if attempt == 2 {
                    // The client still has a valid ticket. Rotate server state and
                    // decline early data, requiring an ordinary authenticated dial.
                    tls.max_early_data_size = 0;
                    tls.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
                    let fresh =
                        quinn::crypto::rustls::QuicServerConfig::try_from(tls.clone()).unwrap();
                    server
                        .set_server_config(Some(quinn::ServerConfig::with_crypto(Arc::new(fresh))));
                }
                let listen = async {
                    let peer = server.accept().await.unwrap().await.unwrap();
                    if attempt == 1 {
                        assert_eq!(peer.read_datagram().await.unwrap().as_ref(), &[5, 4]);
                    }
                    let mut stream = peer.accept_uni().await.unwrap();
                    let auth = stream.read_to_end(50).await.unwrap();
                    assert_eq!(&auth[..2], &[5, 0]);
                    assert_eq!(peer.stats().frame_rx.datagram, u64::from(attempt == 1));
                    let mut request = peer.accept_uni().await.unwrap();
                    assert_eq!(request.read_to_end(8).await.unwrap(), b"once");
                    peer.send_datagram(Bytes::from_static(b"ok")).unwrap();
                    assert!(peer.accept_uni().await.is_err());
                };
                let client = async {
                    let conn = dial_fresh(&spec, spec.port, CONNECT_TIMEOUT).await.unwrap();
                    assert_eq!(
                        conn.connection.stats().frame_tx.datagram,
                        u64::from(attempt != 0)
                    );
                    let mut stream = conn.connection.open_uni().await.unwrap();
                    stream.write_all(b"once").await.unwrap();
                    stream.finish().unwrap();
                    assert_eq!(conn.connection.read_datagram().await.unwrap(), b"ok"[..]);
                    conn.connection.close(0u32.into(), b"done");
                    conn._endpoint.wait_idle().await;
                };
                tokio::join!(listen, client);
            }
        };
        timeout(Duration::from_secs(8), exchange).await.unwrap();
    }

    #[tokio::test]
    async fn hysteria2_zero_rtt_resumes_after_verified_auth_and_handles_rejection() {
        crate::ensure_crypto_provider();
        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let mut tls = bifrost_tls::server_config_builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der())
                    .into(),
            )
            .unwrap();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        tls.send_tls13_tickets = 2;
        tls.max_early_data_size = u32::MAX;
        let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls.clone()).unwrap();
        let server = Endpoint::server(
            quinn::ServerConfig::with_crypto(Arc::new(crypto)),
            "127.0.0.1:0".parse().unwrap(),
        )
        .unwrap();
        let addr = server.local_addr().unwrap();
        let spec = QuicUpstreamSpec {
            protocol: QuicUpstreamProtocol::Hysteria2,
            host: "127.0.0.1".into(),
            port: addr.port(),
            server_name: "localhost".into(),
            uuid: None,
            password: "hy2-0rtt-secret".into(),
            ech: None,
            ca_pem: Some(leaf.cert.pem()),
            pins: vec![],
            options: Options::Plain,
            udp_relay_mode: TuicUdpRelayMode::Native,
            tuning: bifrost_storage::QuicTuning {
                zero_rtt_handshake: true,
                ..Default::default()
            },
        };
        let key = spec.pool_key();
        clear_hysteria_tickets();

        let exchange = async {
            for attempt in 0..3 {
                if attempt == 2 {
                    // Reject 0-RTT on attempt 2 and verify seamless 1-RTT fallback.
                    tls.max_early_data_size = 0;
                    tls.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
                    let fresh =
                        quinn::crypto::rustls::QuicServerConfig::try_from(tls.clone()).unwrap();
                    server
                        .set_server_config(Some(quinn::ServerConfig::with_crypto(Arc::new(fresh))));
                }
                let listen = async {
                    let incoming = server.accept().await.unwrap();
                    let connecting = incoming.accept().unwrap();
                    let (peer, zero_rtt) = match connecting.into_0rtt() {
                        Ok((conn, accepted)) => (conn, Some(accepted)),
                        Err(connecting) => (connecting.await.unwrap(), None),
                    };
                    let mut h3 = h3::server::Connection::<_, Bytes>::new(
                        h3_quinn::Connection::new(peer.clone()),
                    )
                    .await
                    .unwrap();
                    let (req, mut stream) = h3
                        .accept()
                        .await
                        .unwrap()
                        .unwrap()
                        .resolve_request()
                        .await
                        .unwrap();
                    assert_eq!(
                        req.headers().get("hysteria-auth").unwrap(),
                        "hy2-0rtt-secret"
                    );
                    stream
                        .send_response(hyper::Response::builder().status(233).body(()).unwrap())
                        .await
                        .unwrap();
                    stream.finish().await.unwrap();
                    if let Some(accepted) = zero_rtt {
                        accepted.await;
                    }
                    // Yield briefly so TLS 1.3 NewSessionTicket reaches client before close.
                    let _ = peer.closed().await;
                };
                let client = async {
                    let conn = dial_fresh(&spec, spec.port, CONNECT_TIMEOUT).await.unwrap();
                    // Wait slightly on attempt 0 so the server's post-handshake ticket arrives.
                    if attempt == 0 {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        assert!(HYSTERIA_TICKETS.lock().contains_key(&key));
                    }
                    conn.connection.close(0u32.into(), b"done");
                    conn._endpoint.wait_idle().await;
                };
                tokio::join!(listen, client);
            }
        };
        timeout(Duration::from_secs(8), exchange).await.unwrap();
    }
}
