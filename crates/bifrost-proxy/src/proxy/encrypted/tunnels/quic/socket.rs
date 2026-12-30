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
use std::sync::Arc;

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

/// Create a Quinn server `Endpoint` with tuned UDP buffers (and safe Apple socket).
pub(crate) fn bind_server_endpoint(
    config: ServerConfig,
    addr: SocketAddr,
    tuning: QuicTuning,
) -> io::Result<Endpoint> {
    let std_sock = bind_tuned_udp(addr, tuning.udp_socket_buffer_bytes)?;
    build_endpoint(Some(config), std_sock, tuning.max_udp_payload_size)
}

/// Create a Quinn client `Endpoint` with tuned UDP buffers (and safe Apple socket).
#[cfg(test)]
pub(crate) fn bind_client_endpoint(addr: SocketAddr, tuning: QuicTuning) -> io::Result<Endpoint> {
    bind_upstream(
        addr,
        tuning,
        addr,
        &super::super::quic_client::Options::Plain,
    )
}
pub(crate) fn bind_upstream(
    addr: SocketAddr,
    tuning: QuicTuning,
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
    build_endpoint(None, std_sock, tuning.max_udp_payload_size)
}

#[cfg(target_vendor = "apple")]
fn build_endpoint(
    server_config: Option<ServerConfig>,
    std_sock: std::net::UdpSocket,
    max_udp_payload_size: u16,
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

#[cfg(not(target_vendor = "apple"))]
fn build_endpoint(
    server_config: Option<ServerConfig>,
    std_sock: std::net::UdpSocket,
    max_udp_payload_size: u16,
) -> io::Result<Endpoint> {
    Endpoint::new(
        tuned_endpoint_config(max_udp_payload_size),
        server_config,
        std_sock,
        Arc::new(quinn::TokioRuntime),
    )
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
            ..default_tuning
        };
        let ep = bind_client_endpoint(addr, custom_tuning).unwrap();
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
