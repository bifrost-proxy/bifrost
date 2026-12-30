//! The stack owns retransmission and TIME_WAIT. A relay owns only application I/O.
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub(super) struct LocalTcp(pub netstack_smoltcp::TcpStream);

impl AsyncRead for LocalTcp {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}
impl AsyncWrite for LocalTcp {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, data)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        // netstack-smoltcp 0.2.5 synchronously requests Close and notifies its
        // runner before returning Pending. The runner drains the entire ring
        // before FIN, but the write waker may wait until the socket is reaped.
        // This is specific to this concrete stream. Keep polling the reverse
        // direction until its own EOF, even if the remote half closed first.
        match Pin::new(&mut self.0).poll_shutdown(cx) {
            Poll::Ready(result) => Poll::Ready(result),
            Poll::Pending => Poll::Ready(Ok(())),
        }
    }
}

#[tokio::test]
async fn shutdown_releases_relay_before_remote_fin() {
    use etherparse::PacketBuilder;
    use futures_util::{SinkExt, StreamExt};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut stack, engine, _, tcp) = netstack_smoltcp::StackBuilder::default()
        .enable_tcp(true)
        .build()
        .unwrap();
    let mut syn = vec![];
    PacketBuilder::ipv4([198, 18, 0, 1], [192, 0, 2, 1], 64)
        .tcp(2001, 443, 100, 4096)
        .syn()
        .write(&mut syn, &[])
        .unwrap();
    let task = tokio::spawn(engine.unwrap());
    stack.send(syn).await.unwrap();
    let mut io = LocalTcp(tcp.unwrap().next().await.unwrap().0);
    io.write_all(b"pending").await.unwrap();
    io.flush().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_millis(500), io.shutdown())
        .await
        .unwrap()
        .unwrap();
    // A local FIN must not turn a still-open reverse half into EOF.
    let mut buf = [0];
    let read = io.read(&mut buf);
    tokio::pin!(read);
    assert!(futures_util::poll!(read).is_pending());
    task.abort();
}
