//! One bounded QUIC endpoint per authenticated UDP association and destination.
//! No kernel sockets, synthetic CONNECT requests, or HTTP/3 downgrade.
use super::*;
use bytes::{Buf, Bytes};
use http_body_util::{BodyExt, StreamBody};
use quinn::{
    udp::{RecvMeta, Transmit},
    AsyncUdpSocket, UdpPoller,
};
use std::{
    collections::HashMap,
    io::IoSliceMut,
    pin::Pin,
    sync::Mutex,
    task::{Context, Poll},
};
use tokio::{sync::mpsc, task::JoinSet, time::timeout};

type Reply = mpsc::Sender<(Address, Vec<u8>)>;
#[derive(Default)]
pub(crate) struct Sessions {
    routes: HashMap<Address, mpsc::Sender<Vec<u8>>>,
    tasks: JoinSet<io::Result<()>>,
}

impl Sessions {
    pub(crate) fn forward(&mut self, dst: &Address, data: &[u8]) -> bool {
        if self.routes.is_empty() {
            return false;
        }
        let Some(tx) = self.routes.get(dst) else {
            return false;
        };
        if tx.is_closed() {
            self.routes.remove(dst);
            return false;
        }
        // A full UDP queue drops a packet. Never leak it to an unrelated direct flow.
        if let Ok(slot) = tx.try_reserve() {
            slot.send(data.to_vec());
        }
        true
    }

    pub(crate) fn open(
        &mut self,
        target: Address,
        http: Http,
        replies: Reply,
        held: Vec<Vec<u8>>,
        packet: &[u8],
    ) -> io::Result<()> {
        while self.tasks.try_join_next().is_some() {}
        self.routes.retain(|_, tx| !tx.is_closed());
        if self.tasks.len() >= 8 {
            return Ok(());
        }
        let tls = http
            .peer
            .inspector
            .tls
            .resolve_server_config(&http.host, &[b"h3".to_vec()])
            .map_err(io::Error::other)?;
        let crypto =
            quinn::crypto::rustls::QuicServerConfig::try_from(tls).map_err(io::Error::other)?;
        let mut cfg = quinn::ServerConfig::with_crypto(Arc::new(crypto));
        let mut transport = quinn::TransportConfig::default();
        // The abstract socket cannot observe path MTU errors. The inner
        // WireGuard link is 1280 bytes, including the IP and UDP headers.
        transport
            .initial_mtu(1200)
            .mtu_discovery_config(None)
            .max_idle_timeout(Some(quinn::IdleTimeout::from(quinn::VarInt::from_u32(
                30000,
            ))))
            .max_concurrent_bidi_streams(64u32.into())
            .max_concurrent_uni_streams(8u32.into())
            .receive_window((4u32 * 1024 * 1024).into());
        cfg.transport_config(Arc::new(transport));
        let (tx, rx) = mpsc::channel(64);
        let socket = Socket {
            target: target.clone(),
            replies,
            rx: Mutex::new(rx),
        };
        let endpoint = quinn::Endpoint::new_with_abstract_socket(
            Default::default(),
            Some(cfg),
            Arc::new(socket),
            Arc::new(quinn::TokioRuntime),
        )?;
        for pkt in held {
            let _ = tx.try_send(pkt);
        }
        let _ = tx.try_send(packet.to_vec());
        self.routes.insert(target, tx);
        self.tasks.spawn(run(endpoint, Arc::new(http)));
        Ok(())
    }
}

#[derive(Debug)]
struct Socket {
    target: Address,
    replies: Reply,
    rx: Mutex<mpsc::Receiver<Vec<u8>>>,
}
#[derive(Debug)]
struct Writable(tokio_util::sync::PollSender<(Address, Vec<u8>)>);
impl UdpPoller for Writable {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        std::task::ready!(self.0.poll_reserve(cx)).map_err(|_| io::ErrorKind::BrokenPipe)?;
        // Quinn retries try_send once notified. Release our reservation so
        // another stream sharing the same association can also make progress.
        self.0.abort_send();
        Poll::Ready(Ok(()))
    }
}
impl AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Writable(tokio_util::sync::PollSender::new(
            self.replies.clone(),
        )))
    }
    fn try_send(&self, msg: &Transmit<'_>) -> io::Result<()> {
        let slot = self.replies.try_reserve().map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => io::ErrorKind::WouldBlock,
            mpsc::error::TrySendError::Closed(_) => io::ErrorKind::BrokenPipe,
        })?;
        slot.send((self.target.clone(), msg.contents.to_vec()));
        Ok(())
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut rx = self.rx.lock().expect("QUIC input");
        loop {
            let Some(packet) = std::task::ready!(rx.poll_recv(cx)) else {
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            };
            let len = packet.len();
            if len == 0 || len > bufs[0].len() {
                continue;
            }
            bufs[0][..len].copy_from_slice(&packet);
            meta[0] = RecvMeta {
                addr: SocketAddr::from(([127, 0, 0, 1], 4433)),
                len,
                stride: len,
                ecn: None,
                dst_ip: None,
            };
            return Poll::Ready(Ok(1));
        }
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(SocketAddr::from(([127, 0, 0, 1], 443)))
    }
}

async fn run(endpoint: quinn::Endpoint, http: Arc<Http>) -> io::Result<()> {
    let mut registration = http.register();
    let mut active = JoinSet::new();
    loop {
        let incoming = tokio::select! {
            _ = &mut registration.cancel => return Ok(()),
            incoming = endpoint.accept() => match incoming {
                Some(c) => c,
                None => return Ok(()),
            },
            Some(_) = active.join_next() => continue,
            _ = tokio::time::sleep(Duration::from_secs(10)), if active.is_empty() => return Ok(()),
        };
        if active.len() >= 8 {
            incoming.refuse();
            continue;
        }
        let http = http.clone();
        active.spawn(async move {
            let conn = timeout(Duration::from_secs(10), incoming).await??;
            serve(conn, http).await
        });
    }
}
#[cfg(test)]
pub(super) fn request_body(
    recv: h3::server::RequestStream<h3_quinn::RecvStream, Bytes>,
) -> BoxBody {
    metered_request_body(recv, None, None)
}

fn metered_request_body(
    recv: h3::server::RequestStream<h3_quinn::RecvStream, Bytes>,
    ingress_type: Option<bifrost_traffic::TrafficType>,
    collector: Option<Arc<bifrost_traffic::MetricsCollector>>,
) -> BoxBody {
    use bifrost_core::BifrostError;
    use hyper::body::Frame;

    let frames = futures_util::stream::try_unfold(Some(recv), move |stream| {
        let collector = collector.clone();
        async move {
            let Some(mut recv) = stream else {
                return Ok::<_, BifrostError>(None);
            };
            if let Some(mut data) = recv
                .recv_data()
                .await
                .map_err(|_| BifrostError::Network("HTTP/3 request interrupted".into()))?
            {
                let bytes = data.copy_to_bytes(data.remaining());
                if let (Some(traffic_type), Some(collector)) = (ingress_type, collector.as_ref()) {
                    collector.add_bytes_sent_type_only(traffic_type, bytes.len() as u64);
                }
                return Ok(Some((Frame::data(bytes), Some(recv))));
            }
            // A request may end with a trailing HEADERS frame after its DATA.
            let trailers = recv
                .recv_trailers()
                .await
                .map_err(|_| BifrostError::Network("HTTP/3 request trailers interrupted".into()))?;
            Ok(trailers.map(|h| (Frame::trailers(h), None)))
        }
    });
    server::box_proxy_body(StreamBody::new(frames))
}

async fn serve(conn: quinn::Connection, http: Arc<Http>) -> io::Result<()> {
    // The UDP association can be reused, but the policy and certificate
    // selected for this endpoint belong to exactly one authority.
    let name = conn
        .handshake_data()
        .and_then(|d| d.downcast::<quinn::crypto::rustls::HandshakeData>().ok())
        .and_then(|d| d.server_name);
    if !name.is_some_and(|n| n.eq_ignore_ascii_case(&http.host)) {
        conn.close(0u32.into(), b"authority changed");
        return Ok(());
    }
    let ingress_type = crate::utils::protocol_meter::ingress_traffic_type(http.peer.protocol);
    let _conn_guard = ingress_type.map(|traffic_type| {
        crate::utils::protocol_meter::TypeOnlyConnGuard::new(
            Some(Arc::clone(&http.peer.inspector.state.metrics_collector)),
            traffic_type,
        )
    });
    let mut h3: h3::server::Connection<_, Bytes> = h3::server::builder()
        // aioquic 1.2 loses the end-of-stream event if the first response
        // finishes with an unknown frame. End on DATA or HEADERS instead.
        .send_grease(false)
        .max_field_section_size(256 * 1024)
        .build(h3_quinn::Connection::new(conn))
        .await
        .map_err(io::Error::other)?;
    let mut streams = JoinSet::new();
    loop {
        let next = tokio::select! {
            Some(_) = streams.join_next() => continue,
            next = h3.accept(), if streams.len() < 64 => next,
        };
        let Some(resolver) = next.map_err(io::Error::other)? else {
            return Ok(());
        };
        let http = http.clone();
        streams.spawn(async move {
            let (req, stream) = resolver.resolve_request().await.map_err(io::Error::other)?;
            let (mut send, recv) = stream.split();
            let collector = Arc::clone(&http.peer.inspector.state.metrics_collector);
            let req =
                req.map(|_| metered_request_body(recv, ingress_type, Some(Arc::clone(&collector))));
            let resp = http.h3_request(req).await?;
            let (mut parts, mut body) = resp.into_parts();
            for field in [
                "connection",
                "keep-alive",
                "transfer-encoding",
                "upgrade",
                "proxy-connection",
            ] {
                parts.headers.remove(field);
            }
            parts.version = hyper::Version::HTTP_3;
            send.send_response(Response::from_parts(parts, ()))
                .await
                .map_err(io::Error::other)?;
            while let Some(frame) = body.frame().await {
                match frame.map_err(io::Error::other)?.into_data() {
                    Ok(data) => {
                        if let Some(traffic_type) = ingress_type {
                            collector.add_bytes_received_type_only(traffic_type, data.len() as u64);
                        }
                        send.send_data(data).await.map_err(io::Error::other)?;
                    }
                    Err(frame) => {
                        if let Ok(h) = frame.into_trailers() {
                            send.send_trailers(h).await.map_err(io::Error::other)?
                        }
                    }
                }
            }
            send.finish().await.map_err(io::Error::other)
        });
    }
}
impl Http {
    async fn h3_request(&self, mut req: Request<BoxBody>) -> io::Result<Response<BoxBody>> {
        if !self.allowed(&req) {
            return Ok(rejected());
        }
        if let Some(traffic_type) =
            crate::utils::protocol_meter::ingress_traffic_type(self.peer.protocol)
        {
            self.peer
                .inspector
                .state
                .metrics_collector
                .increment_requests_type_only(traffic_type);
        }
        *req.version_mut() = hyper::Version::HTTP_3;
        let ctx = self.context();
        let i = &self.peer.inspector;
        let s = &i.state;
        let unsafe_ssl = s.runtime_config.read().await.unsafe_ssl;
        let badge = s
            .config_manager
            .as_ref()
            .and_then(|m| m.try_config())
            .is_some_and(|c| c.traffic.inject_bifrost_badge);
        http::handle_decoded_request(
            req,
            &self.host,
            self.port,
            ctx.id_str(),
            Some(s.clone()),
            self.peer.rules.clone(),
            i.verbose,
            s.get_max_body_buffer_size(),
            s.get_max_body_probe_size(),
            unsafe_ssl,
            ctx.client_ip.clone(),
            None,
            None,
            None,
            ctx.account_name.clone(),
            ctx.port,
            i.push.clone(),
            badge,
        )
        .await
        .map_err(io::Error::other)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn vpn_inspection_h3_applies_backpressure_and_drops_stale_routes() {
        let (replies, mut output) = mpsc::channel(1);
        let (input, rx) = mpsc::channel(1);
        let target = Address::SocketAddress("192.0.2.2:443".parse().unwrap());
        let socket = Arc::new(Socket {
            target: target.clone(),
            replies,
            rx: Mutex::new(rx),
        });
        let mut waiter = socket.clone().create_io_poller();
        let msg = Transmit {
            destination: socket.local_addr().unwrap(),
            ecn: None,
            contents: b"reply",
            segment_size: None,
            src_ip: None,
        };
        socket.try_send(&msg).unwrap();
        assert_eq!(
            socket.try_send(&msg).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let wait = std::future::poll_fn(|cx| waiter.as_mut().poll_writable(cx));
        tokio::pin!(wait);
        assert!(futures_util::poll!(&mut wait).is_pending());
        assert_eq!(
            output.recv().await.unwrap(),
            (target.clone(), b"reply".to_vec())
        );
        timeout(Duration::from_secs(1), wait)
            .await
            .unwrap()
            .unwrap();
        socket.try_send(&msg).unwrap();
        drop(output);
        assert_eq!(
            socket.try_send(&msg).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );

        let mut sessions = Sessions::default();
        sessions.routes.insert(target.clone(), input);
        let other = Address::SocketAddress("192.0.2.3:443".parse().unwrap());
        assert!(!sessions.forward(&other, b"other"));
        assert!(sessions.forward(&target, b"frame"));
        assert!(sessions.forward(&target, b"overflow"));
        let mut buf = [0u8; 8];
        let mut bufs = [IoSliceMut::new(&mut buf)];
        let mut meta = [RecvMeta::default()];
        let n = std::future::poll_fn(|cx| socket.poll_recv(cx, &mut bufs, &mut meta))
            .await
            .unwrap();
        assert_eq!(n, 1);
        assert_eq!(&buf[..meta[0].len], b"frame");
        drop(socket);
        assert!(!sessions.forward(&target, b"closed"));
        assert!(sessions.routes.is_empty());
    }
}
