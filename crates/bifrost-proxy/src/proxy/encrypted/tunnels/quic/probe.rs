//! A fresh, certificate-verified local client for each explicit admin request.
//! The test account must already exist. A successful TLS handshake does not
//! imply application authentication, and neither implies a useful relay.
use super::{denied, invalid, packet, Connection, Endpoint, Session};
use crate::server::{ResolvedRules, RulesResolver};
use bifrost_policy::policy::{devices::Account, Center};
use bifrost_vpn_control::health::{Layer, Probe, Reason, Report};
use bytes::Bytes;
use futures_util::future::BoxFuture;
use rustls::pki_types::CertificateDer;
use shadowsocks::relay::socks5::Address;
use std::{
    collections::HashMap,
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UdpSocket},
    sync::oneshot,
    time::{timeout, Instant},
};

const STAGE: Duration = Duration::from_secs(2);

pub(crate) struct Loopback {
    protocol: &'static str,
    listener: SocketAddr,
    name: String,
    ca: CertificateDer<'static>,
    user: Option<String>,
    policies: Arc<Center>,
    pending: Mutex<Option<Pending>>,
}

struct Pending {
    client: SocketAddr,
    tcp: SocketAddr,
    udp: SocketAddr,
    accepted: oneshot::Sender<()>,
}

// No detached tasks. Cancellation must also forget the ephemeral client port.
struct Registration<'a>(&'a Mutex<Option<Pending>>);
impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

impl Loopback {
    pub(crate) fn new(
        protocol: &'static str,
        listener: SocketAddr,
        name: String,
        ca: CertificateDer<'static>,
        user: Option<String>,
        policies: Arc<Center>,
    ) -> Self {
        Self {
            protocol,
            listener,
            name,
            ca,
            user,
            policies,
            pending: Mutex::new(None),
        }
    }

    // TUIC v5 has no authentication reply. Correlate this one local socket
    // only after normal authentication and the rules-only account check.
    pub(super) fn authenticated(&self, user: &str, session: &mut Session) {
        if !session.client.ip().is_loopback() || self.user.as_deref() != Some(user) {
            return;
        }
        let Some(p) = self
            .pending
            .try_lock()
            .ok()
            .and_then(|mut pending| pending.take_if(|p| p.client == session.client))
        else {
            return;
        };
        session.rules = Arc::new(LocalOnly {
            inner: session.rules.clone(),
            tcp: format!("http://{}/", p.tcp),
            udp: format!("http://{}/", p.udp),
        });
        let _ = p.accepted.send(());
    }

    fn connect(&self, addr: SocketAddr) -> io::Result<(Endpoint, quinn::Connecting)> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(self.ca.clone()).map_err(io::Error::other)?;
        let mut tls = rustls::ClientConfig::builder_with_provider(bifrost_tls::crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("TLS 1.3 supported")
            .with_root_certificates(roots)
            .with_no_client_auth();
        tls.alpn_protocols = vec![b"h3".to_vec()];
        let crypto =
            quinn::crypto::rustls::QuicClientConfig::try_from(tls).map_err(io::Error::other)?;
        let ep = Endpoint::client(SocketAddr::new(addr.ip(), 0))?;
        let conn = ep
            .connect_with(quinn::ClientConfig::new(Arc::new(crypto)), addr, &self.name)
            .map_err(io::Error::other)?;
        Ok((ep, conn))
    }

    async fn check(&self, out: &mut Report) -> io::Result<()> {
        let Some(addr) = loopback(self.listener) else {
            out.reason = Some(Reason::NoLoopback);
            return Ok(());
        };
        let (ep, mut connecting) = self.connect(addr)?;
        let start = Instant::now();
        let Some(conn) = measure(&mut out.quic_tls, async {
            connecting
                .handshake_data()
                .await
                .map_err(io::Error::other)?;
            out.client = passed(start);
            connecting.await.map_err(io::Error::other)
        })
        .await
        else {
            return Ok(());
        };
        let account = self
            .policies
            .devices
            .accounts(self.protocol)
            .into_iter()
            .find(|a| !a.rules_only && self.user.as_ref() == Some(&a.id));
        let Some(account) = account else {
            out.reason = Some(Reason::NoTestAccount);
            return Ok(());
        };
        let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let (accepted, rx) = oneshot::channel();
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some(Pending {
            client: ep.local_addr()?,
            tcp: tcp.local_addr()?,
            udp: udp.local_addr()?,
            accepted,
        });
        let _registration = Registration(&self.pending);
        let hy = self.protocol == "hysteria2";
        let Some(_http) = measure(&mut out.auth, async {
            let http = authenticate(&conn, hy, &account).await?;
            tokio::select! {
                result = rx => result.map_err(io::Error::other)?,
                _ = conn.closed() => return Err(denied()),
            }
            Ok(http)
        })
        .await
        else {
            return Ok(());
        };
        tokio::join!(
            measure(&mut out.tcp, check_tcp(&conn, hy, tcp)),
            measure(&mut out.udp, check_udp(&conn, hy, udp))
        );
        conn.close(0u32.into(), b"");
        Ok(())
    }
}

impl Probe for Loopback {
    fn run(&self) -> BoxFuture<'_, Report> {
        Box::pin(async {
            let mut report = Report::default();
            if self.check(&mut report).await.is_err() {
                report.reason = Some(Reason::Unavailable);
            }
            report
        })
    }
}

fn loopback(mut addr: SocketAddr) -> Option<SocketAddr> {
    if addr.ip().is_unspecified() {
        addr.set_ip(if addr.is_ipv4() {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        });
    }
    addr.ip().is_loopback().then_some(addr)
}

fn passed(start: Instant) -> Layer {
    Layer::Passed {
        elapsed_ms: start.elapsed().as_millis() as u64,
    }
}

async fn measure<T>(layer: &mut Layer, action: impl Future<Output = io::Result<T>>) -> Option<T> {
    let start = Instant::now();
    *layer = match timeout(STAGE, action).await {
        Ok(Ok(value)) => {
            *layer = passed(start);
            return Some(value);
        }
        Ok(Err(_)) => Layer::Failed,
        Err(_) => Layer::Timeout,
    };
    None
}

// The ordinary policy still runs. Refuse any rewrite, upstream proxy, or
// other destination instead of letting a diagnostic escape loopback.
struct LocalOnly {
    inner: Arc<dyn RulesResolver>,
    tcp: String,
    udp: String,
}
impl RulesResolver for LocalOnly {
    fn network_features(&self) -> crate::server::NetworkFeatures {
        // An echo probe has no application hostname or inspection path.
        crate::server::NetworkFeatures {
            sniff: Some(false),
            process_info: Some(false),
        }
    }

    fn resolve_with_context(
        &self,
        url: &str,
        method: &str,
        headers: &HashMap<String, String>,
        cookies: &HashMap<String, String>,
    ) -> ResolvedRules {
        if (method == "CONNECT" && url == self.tcp) || (method == "GET" && url == self.udp) {
            let selected = self
                .inner
                .resolve_with_context(url, method, headers, cookies);
            if selected.host.is_none() && selected.proxy.is_none() {
                return selected;
            }
        }
        ResolvedRules {
            route_unavailable: true,
            ..Default::default()
        }
    }
}

type HttpClient = (
    h3::client::Connection<h3_quinn::Connection, Bytes>,
    h3::client::SendRequest<h3_quinn::OpenStreams, Bytes>,
);

async fn authenticate(
    c: &Connection,
    hy: bool,
    account: &Account,
) -> io::Result<Option<HttpClient>> {
    if hy {
        let (driver, mut sender) = h3::client::new(h3_quinn::Connection::new(c.clone()))
            .await
            .map_err(io::Error::other)?;
        let mut secret =
            hyper::header::HeaderValue::from_str(&account.secret).map_err(|_| invalid())?;
        secret.set_sensitive(true);
        let request = hyper::Request::post("https://hysteria/auth")
            .header("hysteria-auth", secret)
            .body(())
            .map_err(|_| invalid())?;
        let mut stream = sender
            .send_request(request)
            .await
            .map_err(io::Error::other)?;
        stream.finish().await.map_err(io::Error::other)?;
        if stream
            .recv_response()
            .await
            .map_err(io::Error::other)?
            .status()
            != 233
        {
            return Err(denied());
        }
        return Ok(Some((driver, sender)));
    }
    let id = uuid::Uuid::parse_str(&account.id).map_err(|_| invalid())?;
    let mut frame = [0; 50];
    frame[..2].copy_from_slice(&[5, 0]);
    frame[2..18].copy_from_slice(id.as_bytes());
    c.export_keying_material(&mut frame[18..], id.as_bytes(), account.secret.as_bytes())
        .map_err(|_| denied())?;
    let mut stream = c.open_uni().await?;
    stream.write_all(&frame).await?;
    stream.finish().map_err(io::Error::other)?;
    Ok(None)
}

async fn check_tcp(c: &Connection, hy: bool, tcp: TcpListener) -> io::Result<()> {
    let payload: [u8; 16] = rand::random();
    let origin = async {
        let (mut peer, _) = tcp.accept().await?;
        let mut buf = [0; 16];
        peer.read_exact(&mut buf).await?;
        if buf != payload {
            return Err(invalid());
        }
        peer.write_all(&buf).await
    };
    let client = async {
        let (mut send, mut recv) = c.open_bi().await?;
        let mut frame = if hy { vec![0x44, 1] } else { vec![5, 1] };
        frame.extend(packet::encode_addr(
            hy,
            &Address::SocketAddress(tcp.local_addr()?),
        ));
        if hy {
            frame.push(0);
        }
        send.write_all(&frame).await?;
        if hy {
            let mut status = [0; 3];
            recv.read_exact(&mut status)
                .await
                .map_err(io::Error::other)?;
            if status != [0; 3] {
                return Err(denied());
            }
        }
        // A waiting Hysteria client sends no application bytes before success.
        send.write_all(&payload).await?;
        send.finish().map_err(io::Error::other)?;
        let mut reply = [0; 16];
        recv.read_exact(&mut reply)
            .await
            .map_err(io::Error::other)?;
        if reply != payload {
            return Err(invalid());
        }
        Ok(())
    };
    tokio::try_join!(origin, client)?;
    Ok(())
}

async fn check_udp(c: &Connection, hy: bool, udp: UdpSocket) -> io::Result<()> {
    let payload: [u8; 16] = rand::random();
    let addr = Address::SocketAddress(udp.local_addr()?);
    let frame = packet::encode(hy, 1, 0, &addr, &payload, 1200)?
        .pop()
        .ok_or_else(invalid)?;
    c.send_datagram(frame.into()).map_err(io::Error::other)?;
    let mut buf = [0; 17];
    let (n, from) = udp.recv_from(&mut buf).await?;
    if !from.ip().is_loopback() || buf[..n] != payload {
        return Err(invalid());
    }
    udp.send_to(&payload, from).await?;
    let data = c.read_datagram().await?;
    match packet::Reassembly::default().parse(&data, hy).await? {
        packet::Event::Packet(1, (src, bytes)) if src == addr && bytes == payload => Ok(()),
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn quic_health_has_explicit_deadlines_and_no_outbound_rewrite() {
        let mut layer = Layer::Unknown;
        assert_eq!(
            measure(&mut layer, std::future::pending::<io::Result<()>>()).await,
            None
        );
        assert_eq!(layer, Layer::Timeout);
        assert_eq!(
            measure(&mut layer, async { Err::<(), _>(invalid()) }).await,
            None
        );
        assert_eq!(layer, Layer::Failed);
        assert_eq!(
            loopback("[::]:8080".parse().unwrap()).unwrap().to_string(),
            "[::1]:8080"
        );
        assert_eq!(
            loopback("0.0.0.0:8081".parse().unwrap())
                .unwrap()
                .to_string(),
            "127.0.0.1:8081"
        );
        struct Redirect;
        impl RulesResolver for Redirect {
            fn resolve_with_context(
                &self,
                _: &str,
                method: &str,
                _: &HashMap<String, String>,
                _: &HashMap<String, String>,
            ) -> ResolvedRules {
                if method == "GET" {
                    ResolvedRules {
                        host: Some("other.test".into()),
                        ..Default::default()
                    }
                } else {
                    ResolvedRules {
                        proxy: Some("http://other.test:8080".into()),
                        ..Default::default()
                    }
                }
            }
        }
        let local = LocalOnly {
            inner: Arc::new(Redirect),
            tcp: "tcp".into(),
            udp: "udp".into(),
        };
        assert_eq!(local.network_features().sniff, Some(false));
        for (url, method) in [("tcp", "CONNECT"), ("udp", "GET"), ("other", "GET")] {
            let rules = local.resolve(url, method);
            assert!(rules.check_route().is_err());
            assert!(rules.proxy.is_none() && rules.host.is_none());
        }
    }
}
