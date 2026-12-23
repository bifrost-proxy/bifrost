//! Hysteria 2 HTTP/3 authentication and TUIC v5 TLS-exporter authentication.
mod congestion;
mod probe;
pub(crate) use probe::Loopback;
mod web;
pub(crate) use web::Site;

use super::{
    invalid,
    packet::{self, Event, Reassembly},
    Flows, Routes, Session, HANDSHAKE, MAX_FLOWS,
};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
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
async fn hysteria(
    c: &Connection,
    accounts: &[bifrost_admin::policy::devices::Account],
    site: Option<&Site>,
) -> io::Result<(Option<String>, Http3)> {
    let mut http: Http3 = h3::server::builder()
        // DATAGRAM frames belong to Hysteria itself. Advertising HTTP/3
        // datagrams makes some clients start a competing reader.
        .enable_datagram(false)
        .send_grease(site.is_none())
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
    // Only the first request can enter relay mode. No public request handler
    // receives credentials, creates a Session, or reads QUIC datagrams.
    if req.method() == hyper::Method::POST
        && req.uri().path() == "/auth"
        && req.uri().host() == Some("hysteria")
    {
        let mut values = req.headers().get_all("hysteria-auth").iter();
        if let (Some(secret), None) = (values.next(), values.next()) {
            if let Some(account) = accounts.iter().find(|a| {
                !a.secret.is_empty() && bool::from(a.secret.as_bytes().ct_eq(secret.as_bytes()))
            }) {
                let response = hyper::Response::builder()
                    .status(233)
                    .header("hysteria-udp", "true")
                    .header("hysteria-cc-rx", "auto")
                    .body(())
                    .map_err(io::Error::other)?;
                stream
                    .send_response(response)
                    .await
                    .map_err(io::Error::other)?;
                stream.finish().await.map_err(io::Error::other)?;
                return Ok((Some(account.id.clone()), http));
            }
        }
    }
    web::respond(web::select(site, req), stream).await?;
    Ok((None, http))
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

pub(crate) fn transport(settings: bifrost_storage::QuicTuning) -> Arc<quinn::TransportConfig> {
    use bifrost_storage::CongestionControl;
    use quinn::congestion::{BbrConfig, CubicConfig, NewRenoConfig};
    let mut bbr = BbrConfig::default();
    bbr.initial_window(settings.bbr_initial_window_bytes.into());
    let mut config = quinn::TransportConfig::default();
    config
        .congestion_controller_factory(match settings.congestion_control {
            CongestionControl::Auto => Arc::new(congestion::Auto {
                bbr: Arc::new(bbr),
                max_rtt: std::time::Duration::from_millis(settings.auto_cubic_max_rtt_ms.into()),
            }),
            CongestionControl::Bbr => Arc::new(bbr),
            CongestionControl::Cubic => Arc::new(CubicConfig::default()),
            CongestionControl::NewReno => Arc::new(NewRenoConfig::default()),
        })
        .initial_rtt(std::time::Duration::from_millis(
            settings.initial_rtt_ms.into(),
        ))
        .packet_threshold(settings.packet_threshold)
        .time_threshold(settings.time_threshold_permille as f32 / 1000.0)
        .persistent_congestion_threshold(settings.persistent_congestion_threshold)
        .send_window(settings.send_window_bytes.into())
        .enable_segmentation_offload(settings.segmentation_offload)
        .max_concurrent_bidi_streams(128u32.into())
        .max_concurrent_uni_streams(32u32.into())
        .datagram_receive_buffer_size(Some(1024 * 1024));
    Arc::new(config)
}

pub(crate) async fn serve(
    endpoint: Endpoint,
    auth: Auth,
    routes: Routes,
    config: quinn::ServerConfig,
    site: Option<Arc<Site>>,
    probe: Arc<Loopback>,
) -> io::Result<()> {
    let mut routes = routes;
    if let Ok(bound) = endpoint.local_addr() {
        let scheme = match auth {
            Auth::Hysteria(_) => "hysteria2://",
            Auth::Tuic(_) => "tuic://",
        };
        routes.rules = super::super::routing::quic_listener_rules(routes.rules, scheme, bound);
    }
    let manager = routes
        .inspection
        .as_ref()
        .and_then(|i| i.state.config_manager.clone());
    let mut server_config = Arc::new(config);
    let mut applied = bifrost_storage::QuicTuning::default();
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
                // Capture one immutable policy per connection. No lock or config
                // parsing on the stream and datagram forwarding paths.
                if let Some(cm) = &manager {
                    let next = cm.vpn_quic().await;
                    let settings = match auth.as_ref() {
                        Auth::Hysteria(_) => next.hysteria2,
                        Auth::Tuic(_) => next.tuic,
                    };
                    if settings != applied {
                        Arc::make_mut(&mut server_config).transport_config(transport(settings));
                        applied = settings;
                    }
                }
                let config = server_config.clone();
                let accounts = auth.clone();
                let site = site.clone();
                let probe = probe.clone();
                let routes = routes.clone();
                sessions.spawn(async move {
                    let c = timeout(HANDSHAKE, incoming.accept_with(config)?).await??;
                    session(c, &accounts, routes, site.as_deref(), &probe).await
                });
            }
        }
    }
}
async fn session(
    c: Connection,
    auth: &Auth,
    routes: Routes,
    site: Option<&Site>,
    probe: &Loopback,
) -> io::Result<()> {
    // Dropping the HTTP/3 connection also closes its underlying QUIC connection.
    let accounts = routes.policies.devices.accounts(auth.protocol());
    let (user, _http) = match auth {
        Auth::Hysteria(_) => {
            let (user, http) = timeout(HANDSHAKE, hysteria(&c, &accounts, site)).await??;
            let Some(user) = user else {
                drop(accounts);
                return web::serve(site.ok_or_else(denied)?, http).await;
            };
            (user, Some(http))
        }
        Auth::Tuic(_) => {
            let users = accounts
                .iter()
                .filter_map(|a| Uuid::parse_str(&a.id).ok().map(|id| (id, a.secret.clone())))
                .collect();
            (timeout(HANDSHAKE, tuic(&c, &users)).await??, None)
        }
    };
    let mut ctx = routes.session(auth.protocol(), &user, c.remote_address());
    tracing::debug!(protocol = ctx.protocol, "QUIC client authenticated");
    let hy = matches!(auth, Auth::Hysteria(_));
    let account = accounts
        .into_iter()
        .find(|a| a.id == user)
        .ok_or_else(denied)?;
    if account.rules_only {
        let feed =
            bifrost_admin::policy::TuicRuleFeed::for_protocol(routes.policies, "wireguard", &user);
        return super::super::device::run(&account, serve_rules(c, feed)).await;
    }
    probe.authenticated(&user, &mut ctx);
    let meter = account.connect(c.remote_address());
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
    let mut prev = (0, 0);
    let mut record = || {
        let stats = c.stats();
        let totals = (stats.udp_rx.bytes, stats.udp_tx.bytes);
        meter.record(totals.0 - prev.0, totals.1 - prev.1);
        prev = totals;
    };
    let revoked = account.revoked();
    tokio::pin!(revoked);
    let mut streams = JoinSet::new();
    let mut uni = JoinSet::new();
    let mut flows = Flows::new();
    let mut fragments = Reassembly::default();
    let mut seq = 0u16;
    loop {
        let (data, reliable) = tokio::select! {
            _=&mut revoked=>{c.close(0u32.into(),b"");return Ok(())},
            _ = c.closed() => {record();return Ok(())},
            _ = tick.tick()=>{record();continue},
            Some(result) = streams.join_next() => {
                if let Ok(Err(e)) = result {
                    tracing::debug!(error=%e, "QUIC relay closed");
                }
                continue;
            }
            incoming = c.accept_bi(), if streams.len() < MAX_FLOWS => {
                let (send, recv) = incoming?;
                streams.spawn(tcp(ctx.clone(), send, recv, hy));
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

async fn tcp(ctx: Session, send: SendStream, mut recv: RecvStream, hy: bool) -> io::Result<()> {
    let dest = timeout(HANDSHAKE, packet::connect(&mut recv, hy)).await??;
    let stream = tokio::io::join(recv, send);
    ctx.tcp(stream, dest, hy).await
}

// Rule-only credentials have no path to a relay, datagram handler or resolver.
async fn serve_rules(c: Connection, feed: bifrost_admin::policy::TuicRuleFeed) -> io::Result<()> {
    let mut jobs = JoinSet::new();
    loop {
        tokio::select! {
            _=c.closed()=>return Ok(()),
            Some(_)=jobs.join_next()=>(),
            stream=c.accept_bi(),if jobs.len()<8=>{
                let (send,mut recv)=stream?;
                let feed=feed.clone();
                jobs.spawn(timeout(HANDSHAKE,async move{
                    if super::super::device::feed(&packet::connect(&mut recv,false).await?){
                        feed.serve(tokio::io::join(recv,send)).await?;
                    }
                    Ok::<_,io::Error>(())
                }));
            }
        }
    }
}
