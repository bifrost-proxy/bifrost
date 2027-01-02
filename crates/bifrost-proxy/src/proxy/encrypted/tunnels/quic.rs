//! Hysteria 2 HTTP/3 authentication and TUIC v5 TLS-exporter authentication.
pub(super) mod adaptive;
mod congestion;
mod probe;
pub(crate) use probe::Loopback;
pub(crate) mod socket;
mod web;
pub(crate) use web::Site;

use super::{
    flows::{Admission, BlockedPacket},
    invalid,
    packet::{self, Event, Reassembly},
    Flows, Routes, Session, HANDSHAKE, MAX_FLOWS,
};
use bifrost_vpn_control::quic_metrics::{
    QuicConnectionHandle, QuicConnectionMeta, QuicHopRole, QuicProtocol, TransportSnapshot,
    SAMPLE_INTERVAL_SECS,
};
use futures_util::{stream::FuturesUnordered, StreamExt};
use quinn::{Connection, Endpoint, RecvStream, SendStream};
use std::{collections::HashMap, io, sync::Arc, time::Instant};
use subtle::ConstantTimeEq;
use tokio::{task::JoinSet, time::timeout};
use uuid::Uuid;

pub(crate) fn snapshot_connection(c: &Connection) -> TransportSnapshot {
    snapshot_stats(c.stats())
}

fn snapshot_stats(stats: quinn::ConnectionStats) -> TransportSnapshot {
    let rtt_us = stats.path.rtt.as_micros();
    let min_rtt_us = stats.path.min_rtt.as_micros();
    TransportSnapshot {
        rtt_us: (rtt_us > 0).then_some(rtt_us.min(u128::from(u64::MAX)) as u64),
        min_rtt_us: (min_rtt_us > 0).then_some(min_rtt_us.min(u128::from(u64::MAX)) as u64),
        cwnd_bytes: (stats.path.cwnd > 0).then_some(stats.path.cwnd),
        current_mtu: (stats.path.current_mtu > 0).then_some(stats.path.current_mtu),
        sent_packets: stats.path.sent_packets,
        lost_packets: stats.path.lost_packets,
        lost_bytes: stats.path.lost_bytes,
        congestion_events: stats.path.congestion_events,
        udp_rx_bytes: stats.udp_rx.bytes,
        udp_tx_bytes: stats.udp_tx.bytes,
        udp_rx_datagrams: stats.udp_rx.datagrams,
        udp_tx_datagrams: stats.udp_tx.datagrams,
        tx_data_blocked_frames: stats
            .frame_tx
            .data_blocked
            .saturating_add(stats.frame_tx.stream_data_blocked),
        rx_data_blocked_frames: stats
            .frame_rx
            .data_blocked
            .saturating_add(stats.frame_rx.stream_data_blocked),
        tx_stream_data_blocked_frames: stats.frame_tx.stream_data_blocked,
        rx_stream_data_blocked_frames: stats.frame_rx.stream_data_blocked,
        tx_connection_data_blocked_frames: stats.frame_tx.data_blocked,
        rx_connection_data_blocked_frames: stats.frame_rx.data_blocked,
        bytes_in_flight: None,
        flow_control_blocked_ms: None,
        recovery_events: None,
    }
}

fn congestion_label(cc: bifrost_storage::CongestionControl) -> &'static str {
    match cc {
        bifrost_storage::CongestionControl::Auto => "auto",
        bifrost_storage::CongestionControl::Bbr => "bbr",
        bifrost_storage::CongestionControl::Cubic => "cubic",
        bifrost_storage::CongestionControl::NewReno => "newreno",
    }
}

// sing-box opens a unidirectional stream per reliable TUIC datagram. It can
// close an entire UDP association when a nonblocking open runs out of credit.
// Allow about one 100 Mbps × 100 ms flight of MTU-sized packets. Advertise
// this in the handshake: clients can enqueue their first burst with auth.
// Credit bounds streams in flight, not the number of simultaneous reader tasks.
pub(super) const TUIC_RELAY_CREDIT: u32 = 1024;
const UNI_READERS: usize = 32;

// TUIC packet header, maximum domain/address and a complete UDP payload.
const MAX_FRAME: usize = 10 + 259 + u16::MAX as usize;

pub(crate) enum Auth {
    Hysteria(Vec<(String, String)>),
    Tuic(HashMap<Uuid, String>),
}
impl Auth {
    pub(crate) fn transport(
        &self,
        settings: &bifrost_storage::QuicTuning,
    ) -> Arc<quinn::TransportConfig> {
        match self {
            Self::Tuic(_) => transport_with_credit(settings, TUIC_RELAY_CREDIT),
            Self::Hysteria(_) => transport(settings),
        }
    }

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
fn format_hysteria_cc_rx(cc_rx_bps: u64) -> String {
    if cc_rx_bps > 0 {
        cc_rx_bps.to_string()
    } else {
        "auto".to_string()
    }
}

async fn hysteria(
    c: &Connection,
    accounts: &[bifrost_policy::policy::devices::Account],
    site: Option<&Site>,
    cc_rx_bps: u64,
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
                    .header("hysteria-cc-rx", format_hysteria_cc_rx(cc_rx_bps))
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

pub(crate) fn transport(settings: &bifrost_storage::QuicTuning) -> Arc<quinn::TransportConfig> {
    transport_with_credit(settings, 32)
}

fn transport_with_credit(
    settings: &bifrost_storage::QuicTuning,
    uni_credit: u32,
) -> Arc<quinn::TransportConfig> {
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
                brutal_target_bps: (settings.hysteria_cc_rx_bps > 0)
                    .then_some(settings.hysteria_cc_rx_bps),
            }),
            CongestionControl::Bbr => Arc::new(bbr),
            CongestionControl::Cubic => Arc::new(CubicConfig::default()),
            CongestionControl::NewReno => Arc::new(NewRenoConfig::default()),
        })
        .initial_rtt(std::time::Duration::from_millis(
            settings.initial_rtt_ms.into(),
        ))
        .initial_mtu(settings.initial_mtu)
        .mtu_discovery_config(Some({
            let mut mtu = quinn::MtuDiscoveryConfig::default();
            mtu.upper_bound(settings.mtu_upper_bound);
            mtu
        }))
        .packet_threshold(settings.packet_threshold)
        .time_threshold(settings.time_threshold_permille as f32 / 1000.0)
        .persistent_congestion_threshold(settings.persistent_congestion_threshold)
        .send_window(settings.send_window_bytes.into())
        .stream_receive_window(settings.stream_receive_window_bytes.into())
        .receive_window(settings.receive_window_bytes.into())
        .send_fairness(true)
        .enable_segmentation_offload(settings.segmentation_offload)
        .max_concurrent_bidi_streams(128u32.into())
        .max_concurrent_uni_streams(uni_credit.into())
        .datagram_receive_buffer_size(Some(4 * 1024 * 1024))
        .datagram_send_buffer_size(4 * 1024 * 1024)
        .max_idle_timeout(
            quinn::IdleTimeout::try_from(std::time::Duration::from_secs(
                settings.max_idle_timeout_secs.into(),
            ))
            .ok(),
        )
        .keep_alive_interval(
            (settings.keep_alive_interval_secs > 0)
                .then(|| std::time::Duration::from_secs(settings.keep_alive_interval_secs.into())),
        );
    if settings.congestion_control == CongestionControl::Auto {
        // Quinn sends ACK_FREQUENCY only to peers advertising support.
        // Keep frequent feedback for startup and shorten the wait for a
        // partial flight without requesting an ACK on every packet.
        let mut feedback = quinn::AckFrequencyConfig::default();
        feedback
            .ack_eliciting_threshold(1u32.into())
            .max_ack_delay(Some(std::time::Duration::from_millis(5)))
            .reordering_threshold(2u32.into());
        config.ack_frequency_config(Some(feedback));
    }
    Arc::new(config)
}

pub(crate) async fn serve(
    endpoint: Endpoint,
    auth: Auth,
    routes: Routes,
    config: quinn::ServerConfig,
    initial_tuning: bifrost_storage::QuicTuning,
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
    let mut applied = initial_tuning;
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
                let tunnel_tuning = if let Some(cm) = &manager {
                    let next = cm.vpn_quic().await;
                    let settings = match auth.as_ref() {
                        Auth::Hysteria(_) => next.hysteria2,
                        Auth::Tuic(_) => next.tuic,
                    };
                    if settings != applied {
                        Arc::make_mut(&mut server_config)
                            .transport_config(auth.transport(&settings));
                        applied = settings;
                    }
                    cm.vpn_tunnel().await
                } else {
                    bifrost_storage::TunnelTuning::default()
                };
                let tuning = applied.clone();
                let config = server_config.clone();
                let accounts = auth.clone();
                let site = site.clone();
                let probe = probe.clone();
                let routes = routes.clone();
                let applied_cc = congestion_label(applied.congestion_control);
                let registry = routes
                    .inspection
                    .as_ref()
                    .map(|i| i.state.quic_metrics.clone());
                let protocol = match auth.as_ref() {
                    Auth::Hysteria(_) => QuicProtocol::Hysteria2,
                    Auth::Tuic(_) => QuicProtocol::Tuic,
                };
                sessions.spawn(async move {
                    let handle = registry.as_ref().map(|reg| {
                        reg.register(QuicConnectionMeta {
                            role: QuicHopRole::Inbound,
                            protocol,
                            node: "listener".to_string(),
                            config_version: reg.current_config_version(),
                            congestion_control: applied_cc.to_string(),
                        })
                    });
                    let hs_start = Instant::now();
                    let accepted = match incoming.accept_with(config) {
                        Ok(connecting) => {
                            if tuning.zero_rtt_handshake {
                                match connecting.into_0rtt() {
                                    Ok((conn, zero_rtt)) => Ok(Ok((conn, Some(zero_rtt)))),
                                    Err(connecting) => timeout(HANDSHAKE, connecting)
                                        .await
                                        .map(|r| r.map(|conn| (conn, None))),
                                }
                            } else {
                                timeout(HANDSHAKE, connecting)
                                    .await
                                    .map(|r| r.map(|conn| (conn, None)))
                            }
                        }
                        Err(e) => {
                            if let Some(h) = &handle {
                                h.mark_closed("handshake_failed");
                            }
                            return Err(e.into());
                        }
                    };
                    let (c, zero_rtt) = match accepted {
                        Ok(Ok(pair)) => {
                            if let Some(h) = &handle {
                                h.mark_handshake_ok(hs_start.elapsed().as_millis() as u64);
                                h.record_sample(snapshot_connection(&pair.0));
                            }
                            pair
                        }
                        Ok(Err(e)) => {
                            if let Some(h) = &handle {
                                h.mark_closed(&e.to_string());
                            }
                            return Err(e.into());
                        }
                        Err(e) => {
                            if let Some(h) = &handle {
                                h.mark_closed("idle_timeout");
                            }
                            return Err(e.into());
                        }
                    };
                    let result = session(
                        c.clone(),
                        zero_rtt,
                        &accounts,
                        routes,
                        site.as_deref(),
                        &probe,
                        handle.clone(),
                        tuning,
                        tunnel_tuning,
                    )
                    .await;
                    if let Some(h) = &handle {
                        h.record_sample(snapshot_connection(&c));
                        let reason = match &result {
                            Ok(()) => c
                                .close_reason()
                                .map(|r| r.to_string())
                                .unwrap_or_else(|| "closed".to_string()),
                            Err(e) => e.to_string(),
                        };
                        h.mark_closed(&reason);
                    }
                    result
                });
            }
        }
    }
}
#[allow(clippy::too_many_arguments)]
async fn session(
    c: Connection,
    zero_rtt: Option<quinn::ZeroRttAccepted>,
    auth: &Auth,
    routes: Routes,
    site: Option<&Site>,
    probe: &Loopback,
    metrics: Option<QuicConnectionHandle>,
    tuning: bifrost_storage::QuicTuning,
    tunnel_tuning: bifrost_storage::TunnelTuning,
) -> io::Result<()> {
    // Dropping the HTTP/3 connection also closes its underlying QUIC connection.
    let accounts = routes.policies.devices.accounts(auth.protocol());
    let auth_start = Instant::now();
    let (user, _http) = match auth {
        Auth::Hysteria(_) => {
            // Allow idempotent Hysteria2 POST /auth in 0-RTT, then require full 1-RTT
            // TLS handshake completion before admitting any relay streams or datagrams.
            let (user, http) = timeout(
                HANDSHAKE,
                hysteria(&c, &accounts, site, tuning.hysteria_cc_rx_bps),
            )
            .await??;
            if let Some(accepted) = zero_rtt {
                let confirmed = timeout(HANDSHAKE, accepted).await?;
                if !confirmed && c.close_reason().is_some() {
                    return Err(denied());
                }
            }
            let Some(user) = user else {
                drop(accounts);
                return web::serve(site.ok_or_else(denied)?, http).await;
            };
            (user, Some(http))
        }
        Auth::Tuic(_) => {
            if let Some(accepted) = zero_rtt {
                let confirmed = timeout(HANDSHAKE, accepted).await?;
                if !confirmed && c.close_reason().is_some() {
                    return Err(denied());
                }
            }
            let users = accounts
                .iter()
                .filter_map(|a| Uuid::parse_str(&a.id).ok().map(|id| (id, a.secret.clone())))
                .collect();
            (timeout(HANDSHAKE, tuic(&c, &users)).await??, None)
        }
    };
    if let Some(h) = &metrics {
        h.mark_auth_ok(auth_start.elapsed().as_millis() as u64);
    }
    let mut ctx = routes.session(auth.protocol(), &user, c.remote_address());
    tracing::debug!(protocol = ctx.protocol, "QUIC client authenticated");
    let hy = matches!(auth, Auth::Hysteria(_));
    let account = accounts
        .into_iter()
        .find(|a| a.id == user)
        .ok_or_else(denied)?;
    if account.rules_only {
        let feed =
            bifrost_policy::policy::TuicRuleFeed::for_protocol(routes.policies, "wireguard", &user);
        return super::super::device::run(&account, serve_rules(c, feed)).await;
    }
    ctx.feed = ctx.feed.authenticated(&account);
    ctx.private_identity = routes
        .policies
        .devices
        .private_identity(auth.protocol(), &account)
        .map(|identity| (routes.policies.clone(), identity));
    probe.authenticated(&user, &mut ctx);
    let _adaptive = adaptive::monitor(
        &c,
        &tuning,
        ("inbound", auth.protocol(), &user, c.local_ip()),
        metrics.clone(),
    );
    let meter = account.connect(c.remote_address());
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(SAMPLE_INTERVAL_SECS));
    let mut prev = (0, 0);
    let mut record = |active_udp: u32| {
        let stats = c.stats();
        let totals = (stats.udp_rx.bytes, stats.udp_tx.bytes);
        meter.record(
            totals.0.saturating_sub(prev.0),
            totals.1.saturating_sub(prev.1),
        );
        prev = totals;
        if let Some(h) = &metrics {
            h.set_active_udp_flows(active_udp);
            h.record_sample(snapshot_connection(&c));
        }
    };
    let session_cm = routes
        .inspection
        .as_ref()
        .and_then(|i| i.state.config_manager.clone());
    let revoked = account.revoked();
    tokio::pin!(revoked);
    let mut streams = JoinSet::new();
    // Only poll a bounded number of writers. A blocked open_uni must
    // neither take TCP slots nor cause the next reliable reply to be dropped.
    let mut replies = FuturesUnordered::new();
    let mut uni = JoinSet::new();
    // Stop consuming completed reads at the bound. Continue servicing replies,
    // TCP, native datagrams and revocation while a relay drains its channel.
    let mut blocked = FuturesUnordered::new();
    let mut flows = Flows::new_with_tuning(hy, tunnel_tuning);
    let mut fragments = Reassembly::default();
    let mut seq = 0u16;
    loop {
        let can_write = replies.len() < MAX_FLOWS;
        let (data, reliable) = tokio::select! {
            _=&mut revoked=>{
                record(flows.active_len());
                if let Some(h) = &metrics {
                    h.mark_closed("account_revoked");
                }
                c.close(0u32.into(),b"");
                return Ok(())
            },
            _ = c.closed() => {record(flows.active_len());return Ok(())},
            _ = tick.tick()=>{
                record(flows.active_len());
                if let Some(cm) = &session_cm {
                    let _ = cm.vpn_tunnel().await;
                }
                continue
            },
            Some(result) = replies.next(), if !replies.is_empty() => {
                match result {
                    Ok(len) => {
                        if let Some(h) = &metrics {
                            h.add_payload_bytes(0, len);
                        }
                    }
                    Err(e) => tracing::debug!(error=%e, "TUIC reply failed"),
                }
                continue;
            }
            Some(result) = streams.join_next() => {
                if let Ok(Err(e)) = result {
                    tracing::debug!(error=%e, "QUIC relay closed");
                }
                continue;
            }
            incoming = c.accept_bi(), if streams.len() < MAX_FLOWS => {
                let (send, recv) = incoming?;
                let reorder_eligible = tuning.congestion_control
                    == bifrost_storage::CongestionControl::Auto
                    && tuning.stream_receive_window_bytes == 4 * 1024 * 1024
                    && c.rtt() >= std::time::Duration::from_millis(15);
                streams.spawn(tcp(
                    ctx.clone(),
                    send,
                    recv,
                    hy,
                    reorder_eligible,
                    metrics.clone(),
                ));
                continue;
            }
            incoming = c.accept_uni(), if !hy && uni.len() < UNI_READERS => {
                let mut stream = incoming?;
                uni.spawn(async move { timeout(HANDSHAKE, stream.read_to_end(MAX_FRAME)).await });
                continue;
            }
            Some(()) = blocked.next(), if !blocked.is_empty() => continue,
            Some(result) = uni.join_next(), if blocked.len() < UNI_READERS => {
                let Ok(Ok(Ok(data))) = result else { continue };
                (bytes::Bytes::from(data), true)
            }
            data = c.read_datagram() => (data?, false),
            Some(((id, reliable), (addr, payload, permit))) = flows.receive_ready(can_write) => {
                if permit.as_ref().is_some_and(|permit| !permit.permitted()) { continue; }
                let payload_len = payload.len() as u64;
                seq = seq.wrapping_add(1);
                let size = if reliable { MAX_FRAME } else { c.max_datagram_size().unwrap_or_default() };
                let Ok(packets) = packet::encode(hy, id, seq, &addr, &payload, size) else {
                    if let Some(h) = &metrics {
                        h.record_datagram_drop();
                    }
                    continue;
                };
                let mut sent_any = false;
                for pkt in packets {
                    if permit.as_ref().is_some_and(|permit| !permit.permitted()) { break; }
                    if !reliable {
                        let result = if let Some(permit) = &permit {
                            let Some(result) = permit.with_delivery(|| c.send_datagram(pkt.into())) else { break };
                            result
                        } else {
                            c.send_datagram(pkt.into())
                        };
                        if let Err(err) = result {
                            if let Some(h) = &metrics {
                                h.record_datagram_drop();
                            }
                            tracing::debug!(%err, "QUIC datagram dropped");
                        } else {
                            sent_any = true;
                        }
                    } else {
                        // MAX_FRAME fits a complete TUIC reply in one stream.
                        let send = send_uni(c.clone(), pkt, permit.clone());
                        replies.push(async move { send.await.map(|()| payload_len) });
                    }
                }
                if sent_any {
                    flows.delivered((id, reliable),addr);
                    if let Some(h) = &metrics {
                        h.add_payload_bytes(0, payload_len);
                    }
                }
                continue;
            }
        };
        match fragments.parse(&data, hy).await {
            Ok(Event::Packet(id, (addr, data))) => {
                let payload_len = data.len() as u64;
                let result = flows.try_forward(&ctx, (id, reliable), addr, data, reliable);
                handle_admission(result, reliable, payload_len, metrics.as_ref(), |packet| {
                    blocked.push(retry_packet(packet, metrics.clone()));
                });
                if let Some(h) = &metrics {
                    h.set_active_udp_flows(flows.active_len());
                }
            }
            Ok(Event::Close(id)) => {
                flows.remove((id, true));
                flows.remove((id, false));
                if let Some(h) = &metrics {
                    h.set_active_udp_flows(flows.active_len());
                }
            }
            _ => {}
        }
    }
}

fn handle_admission(
    result: Result<Admission, BlockedPacket>,
    reliable: bool,
    payload_len: u64,
    metrics: Option<&QuicConnectionHandle>,
    defer: impl FnOnce(BlockedPacket),
) {
    let admission = match result {
        Ok(admission) => admission,
        Err(packet) if reliable => return defer(packet),
        Err(_) => Admission::Busy,
    };
    if let Some(h) = metrics {
        match admission {
            Admission::Accepted => h.add_payload_bytes(payload_len, 0),
            Admission::Reclaimed => {
                h.record_udp_reclaim();
                h.add_payload_bytes(payload_len, 0);
            }
            Admission::Full => h.record_udp_capacity_drop(),
            Admission::Busy => h.record_udp_queue_overflow(),
        }
    }
}

async fn retry_packet(packet: BlockedPacket, metrics: Option<QuicConnectionHandle>) {
    let bytes = packet.data.len() as u64;
    let result = packet
        .tx
        .send_timeout(packet.data, std::time::Duration::from_millis(10))
        .await;
    if let Some(h) = metrics {
        if result.is_ok() {
            h.add_payload_bytes(bytes, 0);
        } else {
            h.record_udp_queue_overflow();
        }
    }
}

async fn send_uni(
    c: Connection,
    pkt: Vec<u8>,
    permit: Option<super::wireguard::bridge::BridgePermit>,
) -> io::Result<()> {
    timeout(HANDSHAKE, async {
        let mut out = if let Some(permit) = &permit {
            if !permit.permitted() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            tokio::select! {
                biased;
                _ = permit.revoked() => return Err(io::ErrorKind::PermissionDenied.into()),
                stream = c.open_uni() => stream?,
            }
        } else {
            c.open_uni().await?
        };
        if let Some(permit) = &permit {
            if !permit.permitted() {
                let _ = out.reset(0u32.into());
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let mut out = ResetOnDropSend::new(out);
            let result = {
                use tokio::io::AsyncWriteExt;
                let mut guarded =
                    super::super::private_reply_io::GuardedIo::new(&mut out, permit.clone());
                tokio::select! {
                    biased;
                    _ = permit.revoked() => Err(io::ErrorKind::PermissionDenied.into()),
                    result = guarded.write_all(&pkt) => result,
                }
            };
            result?;
            return match permit.with_delivery(|| out.finish()) {
                Some(result) => result,
                None => Err(io::ErrorKind::PermissionDenied.into()),
            };
        } else {
            out.write_all(&pkt).await?;
        }
        out.finish().map_err(io::Error::other)
    })
    .await?
}

struct ReorderRecvStream {
    recv: RecvStream,
    reader: super::quic_client::reorder::Reader,
}

impl tokio::io::AsyncRead for ReorderRecvStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let this = &mut *self;
        this.reader.poll_read(&mut this.recv, cx, buf)
    }
}

async fn tcp(
    ctx: Session,
    send: SendStream,
    recv: RecvStream,
    hy: bool,
    reorder_eligible: bool,
    metrics: Option<QuicConnectionHandle>,
) -> io::Result<()> {
    let mut recv = ReorderRecvStream {
        recv,
        reader: super::quic_client::reorder::Reader::new(reorder_eligible),
    };
    let dest = timeout(HANDSHAKE, packet::connect(&mut recv, hy)).await??;
    if ctx.rules.private_network_reserved()
        && super::super::routing::is_private_overlay_host(&dest.host())
    {
        let stream = tokio::io::join(recv, ResetOnDropSend::new(send));
        ctx.tcp_metered(stream, dest, hy, metrics).await
    } else {
        let stream = tokio::io::join(recv, send);
        ctx.tcp_metered(stream, dest, hy, metrics).await
    }
}

// An unfinished private response must reset, rather than let Quinn's
// Drop implicitly FIN previously buffered bytes.
struct ResetOnDropSend {
    inner: SendStream,
    finished: bool,
}
impl ResetOnDropSend {
    fn new(inner: SendStream) -> Self {
        Self {
            inner,
            finished: false,
        }
    }
    fn finish(&mut self) -> io::Result<()> {
        self.inner.finish().map_err(io::Error::other)?;
        self.finished = true;
        Ok(())
    }
}
impl Drop for ResetOnDropSend {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.inner.reset(0u32.into());
        }
    }
}
impl tokio::io::AsyncWrite for ResetOnDropSend {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        tokio::io::AsyncWrite::poll_write(std::pin::Pin::new(&mut self.inner), cx, buf)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        tokio::io::AsyncWrite::poll_flush(std::pin::Pin::new(&mut self.inner), cx)
    }
    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        let result = tokio::io::AsyncWrite::poll_shutdown(std::pin::Pin::new(&mut self.inner), cx);
        if matches!(result, std::task::Poll::Ready(Ok(()))) {
            self.finished = true;
        }
        result
    }
}

// Rule-only credentials have no path to a relay, datagram handler or resolver.
async fn serve_rules(c: Connection, feed: bifrost_policy::policy::TuicRuleFeed) -> io::Result<()> {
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

#[cfg(test)]
mod transport_tuning_tests {
    use super::*;

    #[test]
    fn separate_stream_and_connection_credit_from_combined_totals() {
        let mut stats = quinn::ConnectionStats::default();
        stats.frame_tx.data_blocked = 2;
        stats.frame_tx.stream_data_blocked = 11;
        stats.frame_rx.data_blocked = 3;
        stats.frame_rx.stream_data_blocked = 7;
        let sample = snapshot_stats(stats);
        assert_eq!(sample.tx_data_blocked_frames, 13);
        assert_eq!(sample.rx_data_blocked_frames, 10);
        assert_eq!(sample.tx_connection_data_blocked_frames, 2);
        assert_eq!(sample.rx_connection_data_blocked_frames, 3);
        assert_eq!(sample.tx_stream_data_blocked_frames, 11);
        assert_eq!(sample.rx_stream_data_blocked_frames, 7);
        assert_eq!(sample.flow_control_blocked_ms, None);
        stats.frame_tx.stream_data_blocked = u64::MAX;
        assert_eq!(snapshot_stats(stats).tx_data_blocked_frames, u64::MAX);
    }

    #[tokio::test(start_paused = true)]
    async fn reliable_packet_waits_for_capacity_but_expires_on_stall() {
        use bifrost_vpn_control::quic_metrics::QuicMetricsRegistry;
        let registry = QuicMetricsRegistry::new();
        let handle = registry.register(QuicConnectionMeta {
            role: QuicHopRole::Inbound,
            protocol: QuicProtocol::Tuic,
            node: "listener".into(),
            config_version: 1,
            congestion_control: "auto".into(),
        });
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let packet = |b| BlockedPacket {
            tx: tx.clone(),
            data: vec![b],
        };
        tx.try_send(vec![1]).unwrap();
        let blocked = FuturesUnordered::new();
        let defer = |packet| blocked.push(retry_packet(packet, Some(handle.clone())));
        handle_admission(Err(packet(0)), false, 1, Some(&handle), defer);
        assert!(blocked.is_empty());
        assert_eq!(
            registry
                .detail(handle.id())
                .unwrap()
                .summary
                .udp_queue_overflows,
            1
        );
        handle_admission(Err(packet(2)), true, 1, Some(&handle), defer);
        assert_eq!(blocked.len(), 1);
        let retry = tokio::spawn(blocked.collect::<Vec<_>>());
        tokio::task::yield_now().await;
        assert!(!retry.is_finished());
        assert_eq!(rx.recv().await.unwrap(), vec![1]);
        retry.await.unwrap();
        retry_packet(packet(3), Some(handle.clone())).await;
        assert_eq!(rx.try_recv().unwrap(), vec![2]);
        assert!(rx.try_recv().is_err());
        for outcome in [Admission::Accepted, Admission::Reclaimed, Admission::Full] {
            handle_admission(Ok(outcome), true, 8, Some(&handle), |_| {
                panic!("unexpected retry")
            });
        }
        let summary = registry.detail(handle.id()).unwrap().summary;
        assert_eq!(summary.udp_queue_overflows, 2);
        assert_eq!(summary.udp_reclaims, 1);
        assert_eq!(summary.udp_capacity_drops, 1);
        // Only the successful retry and two admitted packets count as upload.
        let sample = handle.record_sample(TransportSnapshot::default());
        assert_eq!(sample.direction.client_upload_payload_bytes, 17);
    }

    #[tokio::test]
    async fn only_tuic_listeners_advertise_burst_credit_during_handshake() {
        let settings = bifrost_storage::QuicTuning::default();
        check_credit(Auth::Tuic(HashMap::new()).transport(&settings), 1024).await;
        check_credit(Auth::Hysteria(Vec::new()).transport(&settings), 32).await;
        check_credit(transport(&settings), 32).await;
    }

    async fn check_credit(transport: Arc<quinn::TransportConfig>, limit: usize) {
        use std::time::Duration;
        crate::ensure_crypto_provider();
        let leaf = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
        let mut trust = rustls::RootCertStore::empty();
        trust.add(leaf.cert.der().clone()).unwrap();
        let mut config = quinn::ServerConfig::with_single_cert(
            vec![leaf.cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(leaf.signing_key.serialize_der()).into(),
        )
        .unwrap();
        config.transport_config(transport);
        let addr = "127.0.0.1:0".parse().unwrap();
        let server = Endpoint::server(config, addr).unwrap();
        let mut client = Endpoint::client(addr).unwrap();
        client.set_default_client_config(
            quinn::ClientConfig::with_root_certificates(Arc::new(trust)).unwrap(),
        );
        let dial = client
            .connect(server.local_addr().unwrap(), "localhost")
            .unwrap();
        let (sender, receiver) = tokio::join!(dial, async {
            server.accept().await.unwrap().await.unwrap()
        });
        let sender = sender.unwrap();
        timeout(Duration::from_secs(3), async {
            while sender.stats().frame_rx.ack_frequency == 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("auto should negotiate ACK frequency with capable peers");
        assert!(receiver.stats().frame_tx.ack_frequency > 0);
        if limit == 1024 {
            use bifrost_vpn_control::quic_metrics::QuicMetricsRegistry;
            let h = QuicMetricsRegistry::new().register(QuicConnectionMeta {
                role: QuicHopRole::Inbound,
                protocol: QuicProtocol::Tuic,
                node: "listener".into(),
                config_version: 1,
                congestion_control: "auto".into(),
            });
            let fixed = bifrost_storage::QuicTuning {
                congestion_control: bifrost_storage::CongestionControl::Cubic,
                ..Default::default()
            };
            assert!(adaptive::monitor(&sender, &fixed, 1, None).is_empty());
            let _tasks = adaptive::monitor(&sender, &Default::default(), 1, Some(h.clone()));
            timeout(Duration::from_secs(3), async {
                loop {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    if let Some(decision) = h.record_sample(snapshot_connection(&sender)).adaptive {
                        assert_eq!(decision.reason, "baseline");
                        break;
                    }
                }
            })
            .await
            .unwrap();
        }
        // Don't accept or release any streams: test the actual peer-visible credit.
        let mut held = Vec::new();
        timeout(Duration::from_secs(3), async {
            for _ in 0..limit {
                held.push(sender.open_uni().await.unwrap());
            }
        })
        .await
        .expect("initial stream credit is too small");
        assert!(timeout(Duration::from_millis(50), sender.open_uni())
            .await
            .is_err());
    }

    #[test]
    fn hysteria_cc_rx_formats_auto_and_explicit_cap() {
        assert_eq!(format_hysteria_cc_rx(0), "auto");
        assert_eq!(format_hysteria_cc_rx(12_500_000), "12500000");
    }

    #[test]
    fn transport_config_accepts_idle_timeout_and_keepalive_variants() {
        let mut settings = bifrost_storage::QuicTuning::default();
        let _default_cfg = transport(&settings);
        settings.max_idle_timeout_secs = 180;
        settings.keep_alive_interval_secs = 0;
        let _no_keepalive_cfg = transport(&settings);
        settings.keep_alive_interval_secs = 25;
        settings.congestion_control = bifrost_storage::CongestionControl::Bbr;
        let _bbr_cfg = transport(&settings);
    }
}
