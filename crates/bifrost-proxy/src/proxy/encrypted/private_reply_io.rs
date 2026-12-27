//! Fence each nonblocking client-facing write. The gate protects enqueue
//! rather than transport packets already accepted by a TLS/QUIC/OS buffer.
use super::tunnels::wireguard::bridge::BridgePermit;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub(super) trait DeliveryGate {
    fn delivery<R>(&self, action: impl FnOnce() -> R) -> Option<R>;
}
impl DeliveryGate for BridgePermit {
    fn delivery<R>(&self, action: impl FnOnce() -> R) -> Option<R> {
        self.with_delivery(action)
    }
}

pub(super) struct GuardedIo<T, G = BridgePermit> {
    inner: T,
    permit: G,
}
impl<T, G> GuardedIo<T, G> {
    pub(super) fn new(inner: T, permit: G) -> Self {
        Self { inner, permit }
    }
}
fn denied<T>() -> Poll<io::Result<T>> {
    Poll::Ready(Err(io::ErrorKind::PermissionDenied.into()))
}
impl<T: AsyncRead + Unpin, G: Unpin> AsyncRead for GuardedIo<T, G> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}
impl<T: AsyncWrite + Unpin, G: DeliveryGate + Unpin> AsyncWrite for GuardedIo<T, G> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        this.permit
            .delivery(|| Pin::new(&mut this.inner).poll_write(cx, buf))
            .unwrap_or_else(denied)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        this.permit
            .delivery(|| Pin::new(&mut this.inner).poll_flush(cx))
            .unwrap_or_else(denied)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = &mut *self;
        this.permit
            .delivery(|| Pin::new(&mut this.inner).poll_shutdown(cx))
            .unwrap_or_else(denied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::AsyncReadExt;

    #[derive(Clone)]
    struct Gate(Arc<Mutex<bool>>);
    impl DeliveryGate for Gate {
        fn delivery<R>(&self, action: impl FnOnce() -> R) -> Option<R> {
            let lock = self.0.lock().unwrap();
            (*lock).then(action)
        }
    }

    #[tokio::test]
    async fn queued_write_cannot_resume_after_revocation() {
        let gate = Gate(Arc::new(Mutex::new(true)));
        let (local, mut remote) = tokio::io::duplex(1);
        let mut stream = GuardedIo::new(local, gate.clone());
        std::future::poll_fn(|cx| {
            assert!(matches!(
                Pin::new(&mut stream).poll_write(cx, b"a"),
                Poll::Ready(Ok(1))
            ));
            assert!(matches!(
                Pin::new(&mut stream).poll_write(cx, b"b"),
                Poll::Pending
            ));
            *gate.0.lock().unwrap() = false;
            Poll::Ready(())
        })
        .await;
        assert_eq!(remote.read_u8().await.unwrap(), b'a');
        std::future::poll_fn(|cx| {
            for result in [
                Pin::new(&mut stream).poll_write(cx, b"b").map(|r| r.map(|_| ())),
                Pin::new(&mut stream).poll_flush(cx),
                Pin::new(&mut stream).poll_shutdown(cx),
            ] {
                assert!(matches!(result, Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::PermissionDenied));
            }
            Poll::Ready(())
        }).await;
        drop(stream);
        assert_eq!(remote.read(&mut [0; 1]).await.unwrap(), 0);
    }
}
