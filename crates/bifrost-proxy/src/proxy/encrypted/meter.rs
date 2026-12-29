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
}
impl<T> Stream<T> {
    pub(super) fn track(mut self, feedback: crate::SelectionFeedback) -> Self {
        self.reservation = feedback;
        self
    }
    pub(super) fn new(inner: T, peer: Option<&Peer>, host: &str, port: u16) -> Self {
        Self {
            inner,
            reservation: None,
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
