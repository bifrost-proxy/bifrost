//! Optimized UDP socket builder for QUIC endpoints (server and upstream client).
//!
//! 1. Explicitly sizes `SO_RCVBUF` and `SO_SNDBUF` (default 4 MiB, best-effort capped
//!    by OS limits with per-socket Linux receive headroom when permitted) instead of relying on tiny OS defaults
//!    (e.g. 212 KiB on Linux) that overflow under high-BDP QUIC bursts.
//! 2. On Apple platforms (`macos` / `ios`), bypasses `quinn-udp`'s `sendmsg_x`
//!    batch-transmit wrapper with a plain `tokio::net::UdpSocket` adapter. Live WAN
//!    testing from macOS to Linux virtio_net (Singapore) demonstrated that `sendmsg_x`
//!    triggers >30–50% UDP checksum corruption (`InCsumErrors`) across NAT/WAN paths,
//!    collapsing upload from ~10–15 MiB/s down to <1.8 MiB/s. Plain `sendto()`
//!    eliminates all checksum errors (`InCsumErrors = 0`) and restores full throughput.

use bifrost_storage::QuicTuning;
use quinn::{Endpoint, EndpointConfig, ServerConfig};
use socket2::{Domain, Protocol, Socket, Type};
use std::io;
use std::net::SocketAddr;
#[cfg(not(any(target_os = "linux", test)))]
use std::sync::Arc;
#[cfg(any(target_os = "linux", test))]
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

fn tuned_endpoint_config(max_udp_payload_size: u16) -> EndpointConfig {
    let mut cfg = EndpointConfig::default();
    let _ = cfg.max_udp_payload_size(max_udp_payload_size);
    cfg
}

/// Bind a `std::net::UdpSocket` with best-effort enlarged `SO_RCVBUF` / `SO_SNDBUF`.
pub(crate) fn bind_tuned_udp(
    addr: SocketAddr,
    buffer_bytes: u32,
) -> io::Result<std::net::UdpSocket> {
    let domain = if addr.is_ipv4() {
        Domain::IPV4
    } else {
        Domain::IPV6
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    if addr.is_ipv6() {
        let _ = sock.set_only_v6(false);
    }
    let buf_size = buffer_bytes as usize;
    let _ = sock.set_recv_buffer_size(buf_size);
    #[cfg(target_os = "linux")]
    super::super::receive_headroom(&sock, buf_size);
    let _ = sock.set_send_buffer_size(buf_size);
    sock.bind(&addr.into())?;
    Ok(sock.into())
}

/// Create a Quinn server `Endpoint` with tuned UDP buffers (and safe Apple socket / Linux GSO fallback).
pub(crate) fn bind_server_endpoint(
    config: ServerConfig,
    addr: SocketAddr,
    tuning: &QuicTuning,
) -> io::Result<Endpoint> {
    let std_sock = bind_tuned_udp(addr, tuning.udp_socket_buffer_bytes)?;
    build_endpoint(
        Some(config),
        std_sock,
        tuning.max_udp_payload_size,
        tuning.segmentation_offload,
    )
}

/// Create a Quinn client `Endpoint` with tuned UDP buffers (and safe Apple socket / Linux GSO fallback).
#[cfg(test)]
pub(crate) fn bind_client_endpoint(addr: SocketAddr, tuning: &QuicTuning) -> io::Result<Endpoint> {
    bind_upstream(
        addr,
        tuning,
        addr,
        &super::super::quic_client::Options::Plain,
    )
}
pub(crate) fn bind_upstream(
    addr: SocketAddr,
    tuning: &QuicTuning,
    remote: SocketAddr,
    options: &super::super::quic_client::Options,
) -> io::Result<Endpoint> {
    let wrap = |socket: Arc<dyn quinn::AsyncUdpSocket>| {
        let socket = match options {
            super::super::quic_client::Options::Hysteria(h) => h.wrap(remote, socket),
            _ => socket,
        };
        Endpoint::new_with_abstract_socket(
            tuned_endpoint_config(tuning.max_udp_payload_size),
            None,
            socket,
            Arc::new(quinn::TokioRuntime),
        )
    };
    if let Some(pipe) = crate::vpn_egress::circuit::Pipe::current() {
        return wrap(Arc::new(pipe));
    }
    let std_sock = bind_tuned_udp(addr, tuning.udp_socket_buffer_bytes)?;
    if let Ok(result) = crate::vpn_egress::UPLINK.try_with(|v| (v.bind)(&std_sock, v.index)) {
        result?;
    }
    if matches!(options, super::super::quic_client::Options::Hysteria(_)) {
        std_sock.set_nonblocking(true)?;
        return wrap(Arc::new(PlainUdpSocket {
            local: std_sock.local_addr()?,
            io: Arc::new(tokio::net::UdpSocket::from_std(std_sock)?),
        }));
    }
    build_endpoint(
        None,
        std_sock,
        tuning.max_udp_payload_size,
        tuning.segmentation_offload,
    )
}

#[cfg(target_vendor = "apple")]
fn build_endpoint(
    server_config: Option<ServerConfig>,
    std_sock: std::net::UdpSocket,
    max_udp_payload_size: u16,
    _segmentation_offload: bool,
) -> io::Result<Endpoint> {
    std_sock.set_nonblocking(true)?;
    let local = std_sock.local_addr()?;
    let tokio_sock = tokio::net::UdpSocket::from_std(std_sock)?;
    Endpoint::new_with_abstract_socket(
        tuned_endpoint_config(max_udp_payload_size),
        server_config,
        Arc::new(PlainUdpSocket {
            io: Arc::new(tokio_sock),
            local,
        }),
        Arc::new(quinn::TokioRuntime),
    )
}

#[cfg(target_os = "linux")]
fn build_endpoint(
    server_config: Option<ServerConfig>,
    std_sock: std::net::UdpSocket,
    max_udp_payload_size: u16,
    segmentation_offload: bool,
) -> io::Result<Endpoint> {
    use quinn::Runtime;
    let inner = quinn::TokioRuntime.wrap_udp_socket(std_sock)?;
    let wrapped = Arc::new(GsoFallbackSocket::new(inner, segmentation_offload));
    Endpoint::new_with_abstract_socket(
        tuned_endpoint_config(max_udp_payload_size),
        server_config,
        wrapped,
        Arc::new(quinn::TokioRuntime),
    )
}

#[cfg(all(not(target_vendor = "apple"), not(target_os = "linux")))]
fn build_endpoint(
    server_config: Option<ServerConfig>,
    std_sock: std::net::UdpSocket,
    max_udp_payload_size: u16,
    _segmentation_offload: bool,
) -> io::Result<Endpoint> {
    Endpoint::new(
        tuned_endpoint_config(max_udp_payload_size),
        server_config,
        std_sock,
        Arc::new(quinn::TokioRuntime),
    )
}

/// Detect kernel / virtual NIC errors indicating UDP GSO (`UDP_SEGMENT`) is unsupported.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn is_gso_unsupported(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported
    ) {
        return true;
    }
    #[cfg(unix)]
    if let Some(code) = err.raw_os_error() {
        return matches!(
            code,
            libc::EIO | libc::EINVAL | libc::ENOPROTOOPT | libc::EOPNOTSUPP | libc::ENOSYS
        );
    }
    false
}

/// Zero-overhead `AsyncUdpSocket` wrapper that enables UDP GSO when configured and
/// automatically falls back to single-segment UDP sends on the first runtime
/// `EIO`/`EINVAL`/`ENOPROTOOPT` failure without dropping the triggering batch.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug)]
pub(crate) struct GsoFallbackSocket {
    inner: Arc<dyn quinn::AsyncUdpSocket>,
    gso_enabled: AtomicBool,
    fallback_logged: AtomicBool,
}

#[cfg(any(target_os = "linux", test))]
impl GsoFallbackSocket {
    pub(crate) fn new(inner: Arc<dyn quinn::AsyncUdpSocket>, enable_gso: bool) -> Self {
        let supported = enable_gso && inner.max_transmit_segments() > 1;
        Self {
            inner,
            gso_enabled: AtomicBool::new(supported),
            fallback_logged: AtomicBool::new(false),
        }
    }

    #[cfg(test)]
    pub(crate) fn gso_enabled(&self) -> bool {
        self.gso_enabled.load(Ordering::Relaxed)
    }

    fn send_unsegmented(&self, transmit: &quinn::udp::Transmit, seg: usize) -> io::Result<()> {
        let step = seg.max(1);
        for (idx, chunk) in transmit.contents.chunks(step).enumerate() {
            let single = quinn::udp::Transmit {
                destination: transmit.destination,
                ecn: transmit.ecn,
                contents: chunk,
                segment_size: None,
                src_ip: transmit.src_ip,
            };
            if let Err(err) = self.inner.try_send(&single) {
                if idx > 0 && err.kind() == io::ErrorKind::WouldBlock {
                    return Ok(());
                }
                return Err(err);
            }
        }
        Ok(())
    }
}

#[cfg(any(target_os = "linux", test))]
impl quinn::AsyncUdpSocket for GsoFallbackSocket {
    fn create_io_poller(self: Arc<Self>) -> std::pin::Pin<Box<dyn quinn::UdpPoller>> {
        self.inner.clone().create_io_poller()
    }

    fn try_send(&self, transmit: &quinn::udp::Transmit) -> io::Result<()> {
        let Some(seg) = transmit.segment_size else {
            return self.inner.try_send(transmit);
        };
        if !self.gso_enabled.load(Ordering::Relaxed) {
            return self.send_unsegmented(transmit, seg);
        }
        match self.inner.try_send(transmit) {
            Ok(()) => Ok(()),
            Err(err) if is_gso_unsupported(&err) => {
                self.gso_enabled.store(false, Ordering::Relaxed);
                if !self.fallback_logged.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        error = %err,
                        "UDP GSO send failed; disabling segmentation_offload for this endpoint and falling back to single-segment UDP"
                    );
                }
                self.send_unsegmented(transmit, seg)
            }
            Err(err) => Err(err),
        }
    }

    fn poll_recv(
        &self,
        cx: &mut std::task::Context,
        bufs: &mut [io::IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> std::task::Poll<io::Result<usize>> {
        self.inner.poll_recv(cx, bufs, meta)
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    fn max_transmit_segments(&self) -> usize {
        if self.gso_enabled.load(Ordering::Relaxed) {
            self.inner.max_transmit_segments()
        } else {
            1
        }
    }

    fn max_receive_segments(&self) -> usize {
        self.inner.max_receive_segments()
    }

    fn may_fragment(&self) -> bool {
        self.inner.may_fragment()
    }
}

#[derive(Debug)]
struct PlainUdpSocket {
    io: Arc<tokio::net::UdpSocket>,
    local: SocketAddr,
}

impl quinn::AsyncUdpSocket for PlainUdpSocket {
    fn create_io_poller(self: Arc<Self>) -> std::pin::Pin<Box<dyn quinn::UdpPoller>> {
        Box::pin(PlainPoller {
            io: self.io.clone(),
        })
    }

    fn try_send(&self, transmit: &quinn::udp::Transmit) -> io::Result<()> {
        let seg = transmit.segment_size.unwrap_or(transmit.contents.len());
        let step = seg.max(1);
        for chunk in transmit.contents.chunks(step) {
            self.io.try_send_to(chunk, transmit.destination)?;
        }
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut std::task::Context,
        bufs: &mut [io::IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> std::task::Poll<io::Result<usize>> {
        let mut rb = tokio::io::ReadBuf::new(&mut bufs[0]);
        match self.io.poll_recv_from(cx, &mut rb) {
            std::task::Poll::Pending => std::task::Poll::Pending,
            std::task::Poll::Ready(Err(e)) => std::task::Poll::Ready(Err(e)),
            std::task::Poll::Ready(Ok(addr)) => {
                let len = rb.filled().len();
                meta[0] = quinn::udp::RecvMeta {
                    addr,
                    len,
                    stride: len,
                    ecn: None,
                    dst_ip: None,
                };
                std::task::Poll::Ready(Ok(1))
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local)
    }

    fn max_transmit_segments(&self) -> usize {
        1
    }

    fn max_receive_segments(&self) -> usize {
        1
    }
}

#[derive(Debug)]
struct PlainPoller {
    io: Arc<tokio::net::UdpSocket>,
}

impl quinn::UdpPoller for PlainPoller {
    fn poll_writable(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context,
    ) -> std::task::Poll<io::Result<()>> {
        self.io.poll_send_ready(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    #[tokio::test]
    async fn tuned_udp_socket_enlarges_buffers_and_binds_endpoints() {
        let default_tuning = QuicTuning::default();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let sock = bind_tuned_udp(addr, default_tuning.udp_socket_buffer_bytes).unwrap();
        let ref_sock = socket2::SockRef::from(&sock);
        let rcv = ref_sock.recv_buffer_size().unwrap();
        let snd = ref_sock.send_buffer_size().unwrap();
        // Kernel may clamp to sysctl maximum, but must be >= standard 64 KiB floor.
        assert!(rcv >= 65_536, "unexpected small SO_RCVBUF: {rcv}");
        assert!(snd >= 65_536, "unexpected small SO_SNDBUF: {snd}");

        // IPv6 bind path is also exercised when supported by host.
        let v6_addr = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), 0);
        let _ = bind_tuned_udp(v6_addr, default_tuning.udp_socket_buffer_bytes);

        let custom_tuning = QuicTuning {
            max_udp_payload_size: 1320,
            udp_socket_buffer_bytes: 512 * 1024,
            ..default_tuning.clone()
        };
        let ep = bind_client_endpoint(addr, &custom_tuning).unwrap();
        assert!(ep.local_addr().unwrap().port() > 0);
        assert_eq!(
            tuned_endpoint_config(default_tuning.max_udp_payload_size).get_max_udp_payload_size(),
            u64::from(default_tuning.max_udp_payload_size)
        );
        assert_eq!(
            tuned_endpoint_config(custom_tuning.max_udp_payload_size).get_max_udp_payload_size(),
            1320
        );
    }

    #[derive(Debug)]
    struct MockGsoSocket {
        max_segs: usize,
        fail_gso_code: Option<i32>,
        sent: std::sync::Mutex<Vec<(Vec<u8>, Option<usize>)>>,
    }

    impl quinn::AsyncUdpSocket for MockGsoSocket {
        fn create_io_poller(self: Arc<Self>) -> std::pin::Pin<Box<dyn quinn::UdpPoller>> {
            struct ReadyPoller;
            impl std::fmt::Debug for ReadyPoller {
                fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("ReadyPoller")
                }
            }
            impl quinn::UdpPoller for ReadyPoller {
                fn poll_writable(
                    self: std::pin::Pin<&mut Self>,
                    _cx: &mut std::task::Context,
                ) -> std::task::Poll<io::Result<()>> {
                    std::task::Poll::Ready(Ok(()))
                }
            }
            Box::pin(ReadyPoller)
        }

        fn try_send(&self, transmit: &quinn::udp::Transmit) -> io::Result<()> {
            if transmit.segment_size.is_some() {
                if let Some(code) = self.fail_gso_code {
                    return Err(io::Error::from_raw_os_error(code));
                }
            }
            self.sent
                .lock()
                .unwrap()
                .push((transmit.contents.to_vec(), transmit.segment_size));
            Ok(())
        }

        fn poll_recv(
            &self,
            _cx: &mut std::task::Context,
            _bufs: &mut [io::IoSliceMut<'_>],
            _meta: &mut [quinn::udp::RecvMeta],
        ) -> std::task::Poll<io::Result<usize>> {
            std::task::Poll::Pending
        }

        fn local_addr(&self) -> io::Result<SocketAddr> {
            Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000))
        }

        fn max_transmit_segments(&self) -> usize {
            self.max_segs
        }

        fn max_receive_segments(&self) -> usize {
            8
        }
    }

    #[test]
    fn gso_fallback_socket_passes_through_and_falls_back_cleanly_on_runtime_error() {
        use quinn::AsyncUdpSocket;
        let dest = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4433);

        // Healthy GSO passes segmented transmit through untouched.
        let healthy_mock = Arc::new(MockGsoSocket {
            max_segs: 16,
            fail_gso_code: None,
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let healthy = Arc::new(GsoFallbackSocket::new(healthy_mock.clone(), true));
        assert!(healthy.gso_enabled());
        assert_eq!(healthy.max_transmit_segments(), 16);
        assert_eq!(healthy.max_receive_segments(), 8);
        assert_eq!(healthy.local_addr().unwrap().port(), 40000);
        let _ = healthy.may_fragment();
        let _poller = healthy.clone().create_io_poller();
        // Unsegmented transmit passes directly to inner.
        healthy
            .try_send(&quinn::udp::Transmit {
                destination: dest,
                ecn: None,
                contents: b"plain",
                segment_size: None,
                src_ip: None,
            })
            .unwrap();
        let payload = [0xABu8; 2400];
        healthy
            .try_send(&quinn::udp::Transmit {
                destination: dest,
                ecn: None,
                contents: &payload,
                segment_size: Some(1200),
                src_ip: None,
            })
            .unwrap();
        assert_eq!(healthy_mock.sent.lock().unwrap().len(), 2);
        assert_eq!(healthy_mock.sent.lock().unwrap()[0].1, None);
        assert_eq!(healthy_mock.sent.lock().unwrap()[1].1, Some(1200));

        // EIO / EINVAL / ENOPROTOOPT disables GSO and immediately splits the batch without loss.
        #[cfg(unix)]
        for code in [libc::EIO, libc::EINVAL, libc::ENOPROTOOPT] {
            let failing_mock = Arc::new(MockGsoSocket {
                max_segs: 16,
                fail_gso_code: Some(code),
                sent: std::sync::Mutex::new(Vec::new()),
            });
            let sock = Arc::new(GsoFallbackSocket::new(failing_mock.clone(), true));
            assert!(sock.gso_enabled());
            sock.try_send(&quinn::udp::Transmit {
                destination: dest,
                ecn: None,
                contents: &payload,
                segment_size: Some(1000),
                src_ip: None,
            })
            .unwrap();
            assert!(!sock.gso_enabled());
            assert_eq!(sock.max_transmit_segments(), 1);
            let recorded = failing_mock.sent.lock().unwrap();
            assert_eq!(recorded.len(), 3);
            assert_eq!(recorded[0].0.len(), 1000);
            assert_eq!(recorded[1].0.len(), 1000);
            assert_eq!(recorded[2].0.len(), 400);
            assert!(recorded.iter().all(|(_, seg)| seg.is_none()));
        }

        // Explicitly disabled GSO reports max_transmit_segments == 1 and splits immediately.
        let disabled_mock = Arc::new(MockGsoSocket {
            max_segs: 16,
            fail_gso_code: None,
            sent: std::sync::Mutex::new(Vec::new()),
        });
        let disabled = GsoFallbackSocket::new(disabled_mock.clone(), false);
        assert!(!disabled.gso_enabled());
        assert_eq!(disabled.max_transmit_segments(), 1);
        disabled
            .try_send(&quinn::udp::Transmit {
                destination: dest,
                ecn: None,
                contents: &payload,
                segment_size: Some(1200),
                src_ip: None,
            })
            .unwrap();
        assert_eq!(disabled_mock.sent.lock().unwrap().len(), 2);

        // Non-GSO errors (e.g. WouldBlock) are not treated as GSO unsupported.
        assert!(!is_gso_unsupported(&io::Error::from(
            io::ErrorKind::WouldBlock
        )));
        assert!(is_gso_unsupported(&io::Error::from(
            io::ErrorKind::InvalidInput
        )));

        // Non-GSO send errors propagate without disabling GSO, and poll_recv delegates cleanly.
        #[cfg(unix)]
        {
            let perm_mock = Arc::new(MockGsoSocket {
                max_segs: 16,
                fail_gso_code: Some(libc::EACCES),
                sent: std::sync::Mutex::new(Vec::new()),
            });
            let perm_sock = GsoFallbackSocket::new(perm_mock, true);
            let err = perm_sock
                .try_send(&quinn::udp::Transmit {
                    destination: dest,
                    ecn: None,
                    contents: &payload,
                    segment_size: Some(1200),
                    src_ip: None,
                })
                .unwrap_err();
            assert_eq!(err.raw_os_error(), Some(libc::EACCES));
            assert!(perm_sock.gso_enabled());
            let mut rbuf = [0u8; 64];
            let mut rmeta = [quinn::udp::RecvMeta::default()];
            let waker = futures_util::task::noop_waker();
            let mut cx = std::task::Context::from_waker(&waker);
            let mut slices = [io::IoSliceMut::new(&mut rbuf)];
            assert!(perm_sock
                .poll_recv(&mut cx, &mut slices, &mut rmeta)
                .is_pending());
        }
    }

    #[cfg(target_vendor = "apple")]
    #[tokio::test]
    async fn apple_plain_udp_adapter_roundtrips() {
        let buf_bytes = QuicTuning::default().udp_socket_buffer_bytes;
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let s1 = bind_tuned_udp(addr, buf_bytes).unwrap();
        s1.set_nonblocking(true).unwrap();
        let a1 = s1.local_addr().unwrap();
        let p1 = Arc::new(PlainUdpSocket {
            io: Arc::new(tokio::net::UdpSocket::from_std(s1).unwrap()),
            local: a1,
        });

        let s2 = bind_tuned_udp(addr, buf_bytes).unwrap();
        s2.set_nonblocking(true).unwrap();
        let a2 = s2.local_addr().unwrap();
        let p2 = Arc::new(PlainUdpSocket {
            io: Arc::new(tokio::net::UdpSocket::from_std(s2).unwrap()),
            local: a2,
        });

        assert_eq!(quinn::AsyncUdpSocket::local_addr(p1.as_ref()).unwrap(), a1);
        assert_eq!(quinn::AsyncUdpSocket::max_transmit_segments(p1.as_ref()), 1);
        assert_eq!(quinn::AsyncUdpSocket::max_receive_segments(p1.as_ref()), 1);

        let mut poller = quinn::AsyncUdpSocket::create_io_poller(p1.clone());
        std::future::poll_fn(|cx| poller.as_mut().poll_writable(cx))
            .await
            .unwrap();

        let transmit = quinn::udp::Transmit {
            destination: a2,
            ecn: None,
            contents: b"hello-tuned-quic",
            segment_size: None,
            src_ip: None,
        };
        quinn::AsyncUdpSocket::try_send(p1.as_ref(), &transmit).unwrap();

        let mut buf = [0u8; 64];
        let mut meta = [quinn::udp::RecvMeta::default()];
        let count = std::future::poll_fn(|cx| {
            let mut slices = [io::IoSliceMut::new(&mut buf)];
            quinn::AsyncUdpSocket::poll_recv(p2.as_ref(), cx, &mut slices, &mut meta)
        })
        .await
        .unwrap();
        assert_eq!(count, 1);
        assert_eq!(&buf[..meta[0].len], b"hello-tuned-quic");
        assert_eq!(meta[0].addr, a1);
    }
}
