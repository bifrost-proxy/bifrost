use bifrost_policy::policy::devices::{Account, Connection};
use shadowsocks::relay::socks5::Address;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub(super) fn feed(dest: &Address) -> bool {
    matches!(dest,Address::DomainNameAddress(host,80) if host.eq_ignore_ascii_case("rules.bifrost.invalid"))
}

pub(super) async fn run(
    account: &Account,
    job: impl std::future::Future<Output = io::Result<()>>,
) -> io::Result<()> {
    tokio::select! {biased;
        _=account.revoked()=>Ok(()),
        result=job=>result,
    }
}

pub(super) struct Meter<T>(pub T, pub Connection);
impl<T: AsyncRead + Unpin> AsyncRead for Meter<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let n = buf.filled().len();
        let result = Pin::new(&mut self.0).poll_read(cx, buf);
        if buf.filled().len() > n {
            self.1.record((buf.filled().len() - n) as u64, 0);
        }
        result
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for Meter<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let result = Pin::new(&mut self.0).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = result {
            self.1.record(0, n as u64);
        }
        result
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}
