//! Hysteria 2 HTTP/3 authentication and TUIC v5 TLS-exporter authentication.
use super::{
    invalid,
    packet::{self, Event, Reassembly},
    Flows, Routes, Session, HANDSHAKE, MAX_FLOWS,
};
use bifrost_admin::policy::TuicRuleFeed;
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use shadowsocks::relay::socks5::Address;
use std::{collections::HashMap, io, sync::Arc};
use subtle::ConstantTimeEq;
use tokio::{task::JoinSet, time::timeout};
use uuid::Uuid;

// TUIC packet header, maximum domain/address and a complete UDP payload.
const MAX_FRAME: usize = 10 + 259 + u16::MAX as usize;

pub(crate) enum Auth {
    Hysteria(Vec<(String, String)>),
    Tuic(HashMap<Uuid, String>),
}
impl Auth {
    pub(crate) fn tuic(users: Vec<(String, String)>) -> io::Result<Self> {
        let mut map = HashMap::new();
        for (name, password) in users {
            let id = Uuid::parse_str(&name).map_err(|_| invalid())?;
            if map.insert(id, password).is_some() {
                return Err(invalid());
            }
        }
        if map.is_empty() {
            return Err(invalid());
        }
        Ok(Self::Tuic(map))
    }
    pub(crate) fn protocol(&self) -> &'static str {
        match self {
            Self::Hysteria(_) => "hysteria2",
            Self::Tuic(_) => "tuic",
        }
    }
}

type Http3 = h3::server::Connection<h3_quinn::Connection, bytes::Bytes>;
fn denied() -> io::Error {
    io::ErrorKind::PermissionDenied.into()
}
async fn hysteria(c: &Connection, accounts: &[(String, String)]) -> io::Result<(String, Http3)> {
    let mut http: Http3 = h3::server::builder()
        // DATAGRAM frames belong to Hysteria itself. Advertising HTTP/3
        // datagrams makes some clients start a competing reader.
        .enable_datagram(false)
        .max_field_section_size(16384)
        .build(h3_quinn::Connection::new(c.clone()))
        .await
        .map_err(io::Error::other)?;
    let request = http
        .accept()
        .await
        .map_err(io::Error::other)?
        .ok_or_else(denied)?;
    let (req, mut stream) = request.resolve_request().await.map_err(io::Error::other)?;
    let secret = req
        .headers()
        .get("hysteria-auth")
        .map(|x| x.as_bytes())
        .unwrap_or_default();
    let user = accounts
        .iter()
        .find(|(_, p)| bool::from(p.as_bytes().ct_eq(secret)));
    let ok = req.method() == hyper::Method::POST
        && req.uri().path() == "/auth"
        && req.uri().host() == Some("hysteria")
        && user.is_some();
    let mut builder = hyper::Response::builder().status(if ok { 233 } else { 404 });
    if ok {
        builder = builder
            .header("hysteria-udp", "true")
            .header("hysteria-cc-rx", "auto");
    }
    stream
        .send_response(builder.body(()).map_err(io::Error::other)?)
        .await
        .map_err(io::Error::other)?;
    stream.finish().await.map_err(io::Error::other)?;
    if !ok {
        return Err(denied());
    }
    Ok((user.ok_or_else(denied)?.0.clone(), http))
}

async fn tuic(c: &Connection, users: &HashMap<Uuid, String>) -> io::Result<String> {
    let mut stream = c.accept_uni().await?;
    let mut auth = [0; 50];
    stream
        .read_exact(&mut auth)
        .await
        .map_err(io::Error::other)?;
    if auth[..2] != [5, 0] {
        return Err(denied());
    }
    let uuid = Uuid::from_slice(&auth[2..18]).map_err(|_| denied())?;
    let secret = users.get(&uuid).ok_or_else(denied)?;
    let mut token = [0; 32];
    c.export_keying_material(&mut token, uuid.as_bytes(), secret.as_bytes())
        .map_err(|_| denied())?;
    if !bool::from(token.ct_eq(&auth[18..])) {
        return Err(denied());
    }
    Ok(uuid.to_string())
}

pub(crate) async fn serve(endpoint: Endpoint, auth: Auth, routes: Routes) -> io::Result<()> {
    let auth = Arc::new(auth);
    let mut sessions = JoinSet::new();
    loop {
        tokio::select! {
            Some(result) = sessions.join_next() => {
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => tracing::debug!(protocol=auth.protocol(), error=%e, "QUIC session ended"),
                    Err(e) => tracing::warn!(error=%e, "QUIC session task failed"),
                }
            }
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { return Ok(()) };
                if sessions.len() >= MAX_FLOWS {
                    incoming.refuse();
                    continue;
                }
                let accounts = auth.clone();
                let routes = routes.clone();
                sessions.spawn(async move {
                    let c = timeout(HANDSHAKE, incoming).await??;
                    session(c, &accounts, routes).await
                });
            }
        }
    }
}
async fn session(c: Connection, auth: &Auth, routes: Routes) -> io::Result<()> {
    // Dropping the HTTP/3 connection also closes its underlying QUIC connection.
    let (user, _http) = match auth {
        Auth::Hysteria(users) => {
            let (user, http) = timeout(HANDSHAKE, hysteria(&c, users)).await??;
            (user, Some(http))
        }
        Auth::Tuic(users) => (timeout(HANDSHAKE, tuic(&c, users)).await??, None),
    };
    let ctx = routes.session(auth.protocol(), &user, c.remote_address());
    tracing::debug!(protocol = ctx.protocol, "QUIC client authenticated");
    let hy = matches!(auth, Auth::Hysteria(_));
    let feed = (!hy).then(|| TuicRuleFeed::new(routes.policies, &user));
    let mut streams = JoinSet::new();
    let mut uni = JoinSet::new();
    let mut flows = Flows::new();
    let mut fragments = Reassembly::default();
    let mut seq = 0u16;
    loop {
        let (data, reliable) = tokio::select! {
            _ = c.closed() => return Ok(()),
            Some(result) = streams.join_next() => {
                if let Ok(Err(e)) = result {
                    tracing::debug!(error=%e, "QUIC relay closed");
                }
                continue;
            }
            incoming = c.accept_bi(), if streams.len() < MAX_FLOWS => {
                let (send, recv) = incoming?;
                streams.spawn(tcp(ctx.clone(), send, recv, feed.clone()));
                continue;
            }
            incoming = c.accept_uni(), if !hy && uni.len() < 32 => {
                let mut stream = incoming?;
                uni.spawn(async move { timeout(HANDSHAKE, stream.read_to_end(MAX_FRAME)).await });
                continue;
            }
            Some(result) = uni.join_next() => {
                let Ok(Ok(Ok(data))) = result else { continue };
                (bytes::Bytes::from(data), true)
            }
            data = c.read_datagram() => (data?, false),
            Some(((id, reliable), (addr, payload))) = flows.rx.recv() => {
                seq = seq.wrapping_add(1);
                let size = if reliable { MAX_FRAME } else { c.max_datagram_size().unwrap_or_default() };
                let Ok(packets) = packet::encode(hy, id, seq, &addr, &payload, size) else { continue };
                for pkt in packets {
                    if !reliable {
                        if let Err(err) = c.send_datagram(pkt.into()) {
                            tracing::debug!(%err, "QUIC datagram dropped");
                        }
                    } else if streams.len() < MAX_FLOWS {
                        streams.spawn(send_uni(c.clone(), pkt));
                    }
                }
                continue;
            }
        };
        match fragments.parse(&data, hy).await {
            Ok(Event::Packet(id, (addr, data))) => flows.forward(&ctx, (id, reliable), addr, data),
            Ok(Event::Close(id)) => {
                flows.remove((id, true));
                flows.remove((id, false));
            }
            _ => {}
        }
    }
}
async fn send_uni(c: Connection, pkt: Vec<u8>) -> io::Result<()> {
    timeout(HANDSHAKE, async {
        let mut out = c.open_uni().await?;
        out.write_all(&pkt).await?;
        out.finish().map_err(io::Error::other)
    })
    .await?
}

async fn tcp(
    ctx: Session,
    send: SendStream,
    mut recv: RecvStream,
    feed: Option<TuicRuleFeed>,
) -> io::Result<()> {
    let hy = feed.is_none();
    let dest = timeout(HANDSHAKE, packet::connect(&mut recv, hy)).await??;
    let stream = tokio::io::join(recv, send);
    // Resolve the reserved destination inside the authenticated stream.
    // No DNS lookup, loopback service or fallback to a network connection.
    if let (Some(feed), Address::DomainNameAddress(host, 80)) = (feed, &dest) {
        if host.eq_ignore_ascii_case("rules.bifrost.invalid") {
            return timeout(HANDSHAKE, feed.serve(stream)).await?;
        }
    }
    ctx.tcp(stream, dest, hy).await
}
