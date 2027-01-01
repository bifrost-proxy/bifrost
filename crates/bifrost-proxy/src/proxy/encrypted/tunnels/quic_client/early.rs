use super::*;

// The immutable VPN client owns the ticket cache. Never share a verifier
// across profiles, different roots, pins or credentials.
pub(super) fn config(spec: &QuicUpstreamSpec) -> Result<quinn::ClientConfig> {
    let Options::TuicEarly(cache) = &spec.options else {
        return build_client_config(spec);
    };
    if let Some(cfg) = cache.get() {
        return Ok(cfg.clone());
    }
    let cfg = build_client_config(spec)?;
    Ok(cache.get_or_init(|| cfg).clone())
}

pub(super) async fn handshake(
    connecting: quinn::Connecting,
    options: &Options,
) -> Result<Connection> {
    timeout(CONNECT_TIMEOUT, async {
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
                    let conn = dial_fresh(&spec).await.unwrap();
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
}
