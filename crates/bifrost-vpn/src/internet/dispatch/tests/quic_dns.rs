use super::*;
use hyper::{
    body::{Buf, Bytes},
    Response,
};
use quinn::{crypto::rustls::QuicServerConfig, Endpoint};
use tokio_rustls::rustls;

pub(super) fn listener(ip: IpAddr, h3: bool) -> (Endpoint, String) {
    let cert = rcgen::generate_simple_self_signed(vec!["resolver.test".into()]).unwrap();
    let pem = cert.cert.pem();
    let mut cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![cert.cert.der().clone()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der()).into(),
    )
    .unwrap();
    cfg.alpn_protocols = vec![if h3 { b"h3".to_vec() } else { b"doq".to_vec() }];
    let server =
        quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(cfg).unwrap()));
    (
        Endpoint::server(server, SocketAddr::new(ip, 0)).unwrap(),
        pem,
    )
}

fn answer(bytes: &[u8]) -> Vec<u8> {
    let q = Message::from_vec(bytes).unwrap();
    assert_eq!(q.queries.len(), 1);
    policy::dns::local(&q, &["203.0.113.73".parse().unwrap()], false).unwrap()
}
async fn serve(server: Endpoint, h3: bool, expected: IpAddr) {
    let conn = server.accept().await.unwrap().await.unwrap();
    assert_eq!(conn.remote_address().ip(), expected);
    if h3 {
        let mut driver =
            h3::server::Connection::<_, Bytes>::new(h3_quinn::Connection::new(conn.clone()))
                .await
                .unwrap();
        let (req, mut stream) = driver
            .accept()
            .await
            .unwrap()
            .unwrap()
            .resolve_request()
            .await
            .unwrap();
        assert_eq!(req.method(), "POST");
        assert_eq!(req.uri().path(), "/alt");
        assert_eq!(req.uri().host(), Some("resolver.test"));
        assert_eq!(
            req.uri().port_u16(),
            Some(server.local_addr().unwrap().port())
        );
        assert_eq!(req.headers()["content-type"], "application/dns-message");
        let mut data = Vec::new();
        while let Some(mut part) = stream.recv_data().await.unwrap() {
            data.extend_from_slice(&part.copy_to_bytes(part.remaining()));
        }
        let reply = answer(&data);
        stream
            .send_response(
                Response::builder()
                    .header("content-type", "application/dns-message")
                    .body(())
                    .unwrap(),
            )
            .await
            .unwrap();
        for chunk in reply.chunks(13) {
            stream
                .send_data(Bytes::copy_from_slice(chunk))
                .await
                .unwrap();
        }
        stream.finish().await.unwrap();
        conn.closed().await;
    } else {
        let (mut tx, mut rx) = conn.accept_bi().await.unwrap();
        let data = rx.read_to_end(4096).await.unwrap();
        assert_eq!(
            data.len() - 2,
            usize::from(u16::from_be_bytes([data[0], data[1]]))
        );
        assert_eq!(&data[2..4], &[0, 0]);
        let reply = answer(&data[2..]);
        tx.write_all(&(reply.len() as u16).to_be_bytes())
            .await
            .unwrap();
        tx.write_all(&reply).await.unwrap();
        tx.finish().unwrap();
        conn.closed().await;
    }
}
#[tokio::test]
async fn authenticated_quic_transports_preserve_dns_identity() {
    for h3 in [false, true] {
        let ip = "127.0.0.1".parse().unwrap();
        let (endpoint, ca) = listener(ip, h3);
        let addr = endpoint.local_addr().unwrap();
        let mut exit = fixture("profile", Value::Null).await;
        let name = "resolver.test".into();
        let resolver = if h3 {
            Resolver::Https {
                h3,
                addr: policy::dns::Endpoint::Ip(addr),
                ca: Some(ca),
                path: "/alt".into(),
                name,
                proxy: false,
                detour: None,
            }
        } else {
            Resolver::Quic(addr, name, Some(ca))
        };
        Arc::get_mut(&mut exit.plan).unwrap().dns = policy::dns::Config::for_test(resolver);
        let mut q = question();
        q[..2].copy_from_slice(&[23, 42]);
        let task = tokio::spawn(serve(endpoint, h3, ip));
        let reply = timeout(Duration::from_secs(5), exit.resolve(addr, q.clone()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply, answer(&q));
        timeout(Duration::from_secs(5), task)
            .await
            .unwrap()
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "one-shot DNS peer for isolated Linux TUN tests"]
async fn isolated_quic_resolver() {
    assert_eq!(std::env::var("BIFROST_ISOLATED_GUEST").as_deref(), Ok("1"));
    let h3 = std::env::var("QUIC_KIND").unwrap() == "h3";
    let peer = std::env::var("QUIC_PEER").unwrap().parse().unwrap();
    let path = std::env::var("QUIC_READY").unwrap();
    let (endpoint, ca) = listener("192.0.2.1".parse().unwrap(), h3);
    let ready = json!({"ca":ca,"port":endpoint.local_addr().unwrap().port()});
    std::fs::write(format!("{path}.tmp"), ready.to_string()).unwrap();
    std::fs::rename(format!("{path}.tmp"), path).unwrap();
    timeout(Duration::from_secs(15), serve(endpoint, h3, peer))
        .await
        .unwrap();
}
