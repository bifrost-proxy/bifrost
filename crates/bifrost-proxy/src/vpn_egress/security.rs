//! Extra checks applied after normal certificate and name verification and before sending credentials.
use super::*;
use futures_util::{future::ready, SinkExt, StreamExt};
use tokio_tungstenite::{
    client_async_with_config,
    tungstenite::{protocol::WebSocketConfig, Message},
};
use tokio_util::io::{CopyToBytes, SinkWriter, StreamReader};

pub(crate) fn verify_key(
    pins: &[[u8; 32]],
    certs: Option<&[CertificateDer<'_>]>,
) -> io::Result<()> {
    use sha2::{Digest, Sha256};
    if pins.is_empty() {
        return Ok(());
    }
    let error = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Gateway certificate public key mismatch",
        )
    };
    let cert = certs.and_then(|c| c.first()).ok_or_else(error)?;
    let (_, cert) = x509_parser::parse_x509_certificate(cert).map_err(|_| error())?;
    let digest: [u8; 32] = Sha256::digest(cert.public_key().raw).into();
    if !pins.contains(&digest) {
        return Err(error());
    }
    Ok(())
}

pub(super) async fn websocket(stream: Connection, url: &str) -> io::Result<Connection> {
    let config = WebSocketConfig::default()
        .write_buffer_size(0)
        .max_frame_size(Some(4 << 20))
        .max_message_size(Some(4 << 20));
    let (ws, _) = client_async_with_config(url, stream, Some(config))
        .await
        .map_err(|_| io::Error::other("Trojan WebSocket handshake failed"))?;
    let (writer, reader) = ws.split();
    let sink = writer
        .with(|b: bytes::Bytes| {
            ready(Ok::<_, tokio_tungstenite::tungstenite::Error>(
                Message::Binary(b),
            ))
        })
        .sink_map_err(io::Error::other);
    let data = reader.filter_map(|m| {
        ready(match m {
            Ok(Message::Binary(b)) => Some(Ok(b)),
            Ok(Message::Close(_) | Message::Ping(_) | Message::Pong(_)) => None,
            Ok(_) => Some(Err(io::Error::other("Expected binary WebSocket data"))),
            Err(e) => Some(Err(io::Error::other(e))),
        })
    });
    Ok(Box::new(tokio::io::join(
        StreamReader::new(data),
        SinkWriter::new(CopyToBytes::new(sink)),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::PublicKeyData;
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn pinned_trojan_checks_the_key_before_websocket_or_password() {
        crate::ensure_crypto_provider();
        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let pin: [u8; 32] = Sha256::digest(leaf.signing_key.subject_public_key_info()).into();
        let mut config = bifrost_tls::server_config_builder()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.cert.der().clone()],
                rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der())
                    .into(),
            )
            .unwrap();
        // The probe and the rejected client close immediately after the handshake.
        // Do not race that close with post-handshake ticket writes on Windows.
        config.send_tls13_tickets = 0;
        let accept = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let client = |p, ws| {
            Client::new(
                addr,
                "localhost".into(),
                "pw".into(),
                Some(leaf.cert.pem()),
                Transport::Trojan,
                Uplink {
                    index: 0,
                    bind: |_, _| Ok(()),
                    tcp: |_, _, _| Ok(()),
                },
            )
            .with_tls_options(vec![p], ws)
        };
        let server = async {
            for step in 0..3 {
                let mut stream = accept.accept(l.accept().await.unwrap().0).await.unwrap();
                if step == 2 {
                    let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                    let bytes = socket.next().await.unwrap().unwrap().into_data();
                    assert!(bytes.windows(11).any(|b| b == b"target.test"));
                    socket.send(Message::binary(b"ok".to_vec())).await.unwrap();
                } else {
                    let mut first = [0; 1];
                    match stream.read(&mut first).await {
                        Ok(n) => assert_eq!(n, 0),
                        Err(e) => assert!(
                            matches!(
                                e.kind(),
                                io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset
                            ),
                            "step {step} {e:?}"
                        ),
                    }
                }
            }
        };
        let clients = async {
            let url = Some("wss://localhost/test".to_string());
            client(pin, None).ready().await.unwrap();
            let rejected = client([0; 32], url.clone()).tcp("target.test", 443).await;
            assert!(matches!(rejected, Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
            let mut s = client(pin, url).tcp("target.test", 443).await.unwrap();
            let mut buf = [0; 2];
            s.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ok");
        };
        timeout(Duration::from_secs(6), async {
            tokio::join!(server, clients)
        })
        .await
        .unwrap();
    }
    #[test]
    fn leaf_key_rotation_requires_a_matching_spki() {
        let a = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let b = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let pin =
            |k: &rcgen::KeyPair| -> [u8; 32] { Sha256::digest(k.subject_public_key_info()).into() };
        let first = pin(&a.signing_key);
        let second = pin(&b.signing_key);
        let chain = [a.cert.der().clone(), b.cert.der().clone()];
        assert!(verify_key(&[], None).is_ok());
        assert!(verify_key(&[first], None).is_err());
        assert!(verify_key(&[second], Some(&chain)).is_err());
        assert!(verify_key(&[second, first], Some(&chain)).is_ok());
        assert!(verify_key(&[first, second], Some(&chain[1..])).is_ok());
        assert!(verify_key(&[first], Some(&[CertificateDer::from(vec![0])])).is_err());
    }

    #[tokio::test]
    async fn binary_only_and_failed_upgrade() {
        let (client, peer) = tokio::io::duplex(8192);
        let server = async {
            let mut ws = tokio_tungstenite::accept_async(peer).await.unwrap();
            assert_eq!(
                ws.next().await.unwrap().unwrap(),
                Message::binary(b"hello".to_vec())
            );
            for message in [
                Message::Ping(bytes::Bytes::new()),
                Message::binary(vec![1, 2]),
                Message::binary(vec![3, 4]),
                Message::text("error"),
            ] {
                ws.send(message).await.unwrap();
            }
            while ws.next().await.is_some() {}
        };
        let task = async {
            let mut stream = websocket(Box::new(client), "wss://test.invalid/a")
                .await
                .unwrap();
            stream.write_all(b"hello").await.unwrap();
            stream.flush().await.unwrap();
            let mut b = [0; 4];
            stream.read_exact(&mut b).await.unwrap();
            assert_eq!(b, [1, 2, 3, 4]);
            assert!(stream.read(&mut b).await.is_err());
        };
        timeout(Duration::from_secs(4), async { tokio::join!(task, server) })
            .await
            .unwrap();
        let (client, peer) = tokio::io::duplex(1024);
        drop(peer);
        assert!(websocket(Box::new(client), "wss://test.invalid/")
            .await
            .is_err());
    }
}
