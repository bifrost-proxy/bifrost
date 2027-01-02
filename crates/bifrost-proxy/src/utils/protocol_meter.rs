use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use bifrost_traffic::{MetricsCollector, TrafficType};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub(crate) fn ingress_traffic_type(protocol: &str) -> Option<TrafficType> {
    if protocol.eq_ignore_ascii_case("socks5") {
        Some(TrafficType::Socks5)
    } else {
        TrafficType::from_vpn_protocol(protocol)
    }
}

pub(crate) struct TypeOnlyConnGuard {
    collector: Option<Arc<MetricsCollector>>,
    traffic_type: TrafficType,
}

impl TypeOnlyConnGuard {
    pub(crate) fn new(collector: Option<Arc<MetricsCollector>>, traffic_type: TrafficType) -> Self {
        if let Some(ref c) = collector {
            c.increment_connections_type_only(traffic_type);
        }
        Self {
            collector,
            traffic_type,
        }
    }
}

impl Drop for TypeOnlyConnGuard {
    fn drop(&mut self) {
        if let Some(ref c) = self.collector {
            c.decrement_connections_type_only(self.traffic_type);
        }
    }
}

pub(crate) struct TypeOnlyMeterStream<T> {
    inner: T,
    collector: Option<Arc<MetricsCollector>>,
    traffic_type: TrafficType,
    track_connection: bool,
}

impl<T> TypeOnlyMeterStream<T> {
    pub(crate) fn new(
        inner: T,
        collector: Option<Arc<MetricsCollector>>,
        traffic_type: TrafficType,
        track_connection: bool,
    ) -> Self {
        if track_connection {
            if let Some(ref c) = collector {
                c.increment_connections_type_only(traffic_type);
            }
        }
        Self {
            inner,
            collector,
            traffic_type,
            track_connection,
        }
    }
}

impl<T> Drop for TypeOnlyMeterStream<T> {
    fn drop(&mut self) {
        if self.track_connection {
            if let Some(ref c) = self.collector {
                c.decrement_connections_type_only(self.traffic_type);
            }
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for TypeOnlyMeterStream<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        let read = buf.filled().len().saturating_sub(before);
        if read > 0 {
            if let Some(ref c) = self.collector {
                c.add_bytes_sent_type_only(self.traffic_type, read as u64);
            }
        }
        result
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for TypeOnlyMeterStream<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.inner).poll_write(cx, data);
        if let Poll::Ready(Ok(written)) = result {
            if written > 0 {
                if let Some(ref c) = self.collector {
                    c.add_bytes_received_type_only(self.traffic_type, written as u64);
                }
            }
        }
        result
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bifrost_traffic::MetricsCollector;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn protocol_meter_tracks_bytes_and_connections_without_mutating_totals() {
        assert_eq!(ingress_traffic_type("socks5"), Some(TrafficType::Socks5));
        assert_eq!(ingress_traffic_type("tuic"), Some(TrafficType::Tuic));
        assert_eq!(ingress_traffic_type("other"), None);

        let collector = Arc::new(MetricsCollector::new(8));
        let guard = TypeOnlyConnGuard::new(Some(Arc::clone(&collector)), TrafficType::Tuic);
        assert_eq!(collector.get_current().tuic.active_connections, 1);
        assert_eq!(collector.get_current().active_connections, 0);
        drop(guard);
        assert_eq!(collector.get_current().tuic.active_connections, 0);

        let (mut client, server) = tokio::io::duplex(256);
        let mut metered = TypeOnlyMeterStream::new(
            server,
            Some(Arc::clone(&collector)),
            TrafficType::HttpsProxy,
            true,
        );
        assert_eq!(collector.get_current().https_proxy.active_connections, 1);

        client.write_all(b"hello").await.unwrap();
        let mut buf = [0u8; 5];
        metered.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"hello");

        metered.write_all(b"world!").await.unwrap();
        metered.flush().await.unwrap();
        metered.shutdown().await.unwrap();
        let mut reply = [0u8; 6];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"world!");

        let mid = collector.get_current();
        assert_eq!(mid.https_proxy.bytes_sent, 5);
        assert_eq!(mid.https_proxy.bytes_received, 6);
        assert_eq!(mid.bytes_sent, 0);
        assert_eq!(mid.bytes_received, 0);
        drop(metered);
        assert_eq!(collector.get_current().https_proxy.active_connections, 0);
    }
}
