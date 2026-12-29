//! Count successful reads/writes at the forwarding boundary. Prefix replay,
//! partial writes and cancellation all go through the same counters.
use super::inspect::Peer;
use crate::proxy::http::proxy_transport::ProxyStream;
use bifrost_admin::usage::Meter;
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
            meter: peer.map(|p| p.flow(host, bifrost_admin::usage::Transport::Tcp(port))),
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
