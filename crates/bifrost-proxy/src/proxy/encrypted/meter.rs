//! Count successful reads/writes at the forwarding boundary. Prefix replay,
//! partial writes and cancellation all go through the same counters.
use super::inspect::Peer;
use crate::proxy::http::proxy_transport::ProxyStream;
use bifrost_traffic::usage::Meter;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub(super) struct Stream<T = ProxyStream> {
    inner: T,
    reservation: crate::SelectionFeedback,
    meter: Option<Meter>,
    revoked: Option<Pin<Box<dyn std::future::Future<Output = ()> + Send + Sync>>>,
}
impl<T> Stream<T> {
    pub(super) fn track(mut self, feedback: crate::SelectionFeedback) -> Self {
        if let Some(mut permit) = feedback.as_ref().and_then(|f| f.pool_permit()) {
            self.revoked = Some(Box::pin(async move {
                let _ = permit.changed().await;
            }));
        }
        self.reservation = feedback;
        self
    }
    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        if let Some(revoked) = &mut self.revoked {
            if revoked.as_mut().poll(cx).is_ready() {
                self.revoked = Some(Box::pin(std::future::ready(())));
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        Ok(())
    }
    pub(super) fn new(inner: T, peer: Option<&Peer>, host: &str, port: u16) -> Self {
        Self {
            inner,
            reservation: None,
            revoked: None,
            meter: peer.map(|p| p.flow(host, bifrost_traffic::usage::Transport::Tcp(port))),
        }
    }
}
impl<T: AsyncRead + Unpin> AsyncRead for Stream<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.check(cx)?;
        let before = buf.filled().len();
        let result = Pin::new(&mut self.inner).poll_read(cx, buf);
        if let Some(m) = &self.meter {
            m.add(0, (buf.filled().len() - before) as u64);
        }
        result
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for Stream<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check(cx)?;
        let result = Pin::new(&mut self.inner).poll_write(cx, data);
        if let (Some(m), Poll::Ready(Ok(n))) = (&self.meter, &result) {
            m.add(*n as u64, 0);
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
    use crate::server::UpstreamFeedback;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Debug)]
    struct Permit(tokio::sync::watch::Receiver<()>);
    impl UpstreamFeedback for Permit {
        fn pool_permit(&self) -> Option<tokio::sync::watch::Receiver<()>> {
            Some(self.0.clone())
        }
        fn failed(&self) {
            panic!("revocation must not mark the exit unhealthy")
        }
    }

    #[tokio::test]
    async fn revoked_stream_fails_repeated_reads_and_writes_without_forwarding() {
        let (sender, receiver) = tokio::sync::watch::channel(());
        let (socket, mut peer) = tokio::io::duplex(32);
        let mut stream = Stream::new(socket, None, "local", 80)
            .track(Some(std::sync::Arc::new(Permit(receiver))));
        stream.write_u8(1).await.unwrap();
        assert_eq!(peer.read_u8().await.unwrap(), 1);
        peer.write_u8(2).await.unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), 2);
        drop(sender);
        for _ in 0..2 {
            assert_eq!(
                stream.write_u8(3).await.unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
            assert_eq!(
                stream.read_u8().await.unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        drop(stream);
        assert_eq!(peer.read(&mut [0; 1]).await.unwrap(), 0);
    }
}
