//! The transport owns one TCP socket. Queued process lookups retain only
//! a Weak reference and borrow the original socket for each getsockopt.
//! The FD walk, retries and metadata lookups never hold the transport.
use super::*;
use std::io::{self, IoSlice};
use std::os::fd::{AsFd, BorrowedFd};
use std::pin::Pin;
use std::task::{ready, Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

pub(crate) struct PeerStream(Option<Arc<TcpStream>>);

impl PeerStream {
    fn socket(&self) -> &TcpStream {
        self.0.as_deref().expect("live TCP transport")
    }

    pub(crate) async fn peek(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket().peek(buf).await
    }

    pub(crate) fn split(
        &mut self,
    ) -> (
        tokio::io::ReadHalf<&mut Self>,
        tokio::io::WriteHalf<&mut Self>,
    ) {
        tokio::io::split(self)
    }

    fn write_ready(
        &self,
        cx: &mut Context<'_>,
        mut write: impl FnMut(&TcpStream) -> io::Result<usize>,
    ) -> Poll<io::Result<usize>> {
        loop {
            ready!(self.socket().poll_write_ready(cx))?;
            match write(self.socket()) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                result => return Poll::Ready(result),
            }
        }
    }
}

impl AsyncRead for PeerStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        loop {
            ready!(self.socket().poll_read_ready(cx))?;
            match self.socket().try_read_buf(buf) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                result => return Poll::Ready(result.map(|_| ())),
            }
        }
    }
}

impl AsyncWrite for PeerStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.write_ready(cx, |tcp| tcp.try_write(buf))
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.write_ready(cx, |tcp| tcp.try_write_vectored(bufs))
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(socket2::SockRef::from(self.socket()).shutdown(std::net::Shutdown::Write))
    }
}

impl Drop for PeerStream {
    fn drop(&mut self) {
        // Atomically exclude new borrowers. If a system call already has a
        // reference, send FIN now instead of waiting for its last Arc to drop.
        if let Err(tcp) = Arc::try_unwrap(self.0.take().expect("live TCP transport")) {
            let _ = socket2::SockRef::from(tcp.as_ref()).shutdown(std::net::Shutdown::Write);
        }
    }
}

// XNU socket_fdinfo begins with proc_fileinfo. PROC_FP_SHARED reports
// multiple references to the fileglob, including dup and inherited FDs.
// It cannot distinguish two descriptors in one PID from distinct PIDs.
pub(super) fn unshared_file(info: &[u8]) -> bool {
    const PROC_FP_SHARED: u32 = 1;
    info.get(4..8)
        .and_then(|bytes| bytes.try_into().ok())
        .is_some_and(|status| u32::from_ne_bytes(status) & PROC_FP_SHARED == 0)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Unsupported,
    Unknown,
    Verified(u32),
}

impl ConnectionProcessState {
    pub(crate) fn bind_peer(&self, stream: TcpStream, peer: SocketAddr) -> PeerStream {
        let tcp = Arc::new(stream);
        if peer.ip().is_loopback() {
            assert!(self.peer.set(Arc::downgrade(&tcp)).is_ok());
        }
        PeerStream(Some(tcp))
    }
    fn sample_peer(
        &self,
        key: ConnKey,
        deadline: Instant,
        mut read: impl FnMut(BorrowedFd<'_>) -> std::io::Result<i32>,
        verify: impl FnOnce(u32, &ConnKey) -> bool,
    ) -> Outcome {
        let Some(handle) = self.peer.get() else {
            return Outcome::Unsupported;
        };
        let Some((_, socket)) = self.accepted.get() else {
            return Outcome::Unknown;
        };
        let live = || socket.strong_count() != 0 && Instant::now() < deadline;
        if self.ambiguous_owner()
            || key.proxy_addr.is_none()
            || !key.client_addr.ip().is_loopback()
            || !live()
        {
            return Outcome::Unknown;
        }
        let mut sample = || {
            let peer = handle.upgrade()?;
            let result = read(peer.as_fd());
            drop(peer);
            if result.is_err() {
                trace!(?key, ?result, "TCP_PEER_PID read failed");
            }
            Some(result)
        };
        let pid = match sample() {
            Some(Ok(pid)) if pid > 0 => pid,
            Some(Err(err))
                if matches!(
                    err.raw_os_error(),
                    Some(libc::ENOPROTOOPT | libc::EOPNOTSUPP)
                ) =>
            {
                return Outcome::Unsupported;
            }
            _ => return Outcome::Unknown,
        };
        // XNU reports last_pid. Check *that PID's* live FD against the full
        // reverse tuple and reject ownership changes during the observation.
        if !live() || !verify(pid as u32, &key) || !live() {
            return Outcome::Unknown;
        }
        let Some(Ok(current)) = sample() else {
            return Outcome::Unknown;
        };
        if current != pid {
            self.mark_ambiguous();
            return Outcome::Unknown;
        }
        if !live() || self.ambiguous_owner() {
            return Outcome::Unknown;
        }
        Outcome::Verified(pid as u32)
    }

    #[cfg(target_os = "macos")]
    pub(super) fn peer_owner(&self, key: ConnKey, deadline: Instant) -> Outcome {
        let outcome =
            self.sample_peer(
                key,
                deadline,
                read_pid,
                |pid, key| match macos::socket_ownership(pid, key) {
                    Some(true) => true,
                    Some(false) => {
                        self.mark_ambiguous();
                        false
                    }
                    None => false,
                },
            );
        trace!(?key, ?outcome, "TCP_PEER_PID live socket verification");
        outcome
    }
}

#[cfg(target_os = "macos")]
fn read_pid(fd: BorrowedFd<'_>) -> std::io::Result<i32> {
    use std::os::fd::AsRawFd;
    // XNU bsd/netinet/tcp_private.h and tcp_usrreq.c (tcp_lookup_peer_pid_locked).
    // This option is not in the public SDK. Older kernels can reject it.
    const TCP_PEER_PID: libc::c_int = 0x204;
    let mut pid: libc::pid_t = -1;
    let mut len = std::mem::size_of_val(&pid) as libc::socklen_t;
    // SAFETY: fd is borrowed for this call and both output pointers refer
    // to writable, correctly sized stack values.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::IPPROTO_TCP,
            TCP_PEER_PID,
            std::ptr::addr_of_mut!(pid).cast(),
            &mut len,
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of_val(&pid) {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(pid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    struct Pair {
        state: ConnectionProcessState,
        key: ConnKey,
        token: Option<Arc<()>>,
        server: PeerStream,
        _client: TcpStream,
    }

    fn pair(ip: &str) -> Pair {
        let listener = TcpListener::bind((ip, 0)).unwrap();
        let proxy = listener.local_addr().unwrap();
        let client = TcpStream::connect(proxy).unwrap();
        let (server, addr) = listener.accept().unwrap();
        let state = ConnectionProcessState::default();
        server.set_nonblocking(true).unwrap();
        let server = state.bind_peer(tokio::net::TcpStream::from_std(server).unwrap(), addr);
        let token = Some(state.bind_socket());
        Pair {
            state,
            key: ConnKey::from_connection(&addr, &proxy),
            token,
            server,
            _client: client,
        }
    }

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(2)
    }

    #[tokio::test]
    async fn twelve_peers_in_both_orders_verify_only_the_socket_candidate() {
        for reverse in [false, true] {
            for index in 0..24 {
                let p = pair("127.0.0.1");
                let expected = if reverse {
                    912 - index % 12
                } else {
                    901 + index % 12
                };
                let mut calls = 0;
                let result = p.state.sample_peer(
                    p.key,
                    deadline(),
                    |_| {
                        calls += 1;
                        Ok(expected)
                    },
                    |pid, key| pid == expected as u32 && key == &p.key,
                );
                assert_eq!(result, Outcome::Verified(expected as u32));
                assert_eq!(calls, 2);
                assert_eq!(p.state.peer.get().unwrap().strong_count(), 1);
            }
        }
    }

    #[tokio::test]
    async fn denied_invalid_changed_or_unverified_peer_is_unknown() {
        let p = pair("::1");
        for code in [
            libc::EACCES,
            libc::EPERM,
            libc::ENOTCONN,
            libc::EHOSTUNREACH,
            libc::ENOPROTOOPT,
            libc::EOPNOTSUPP,
        ] {
            let result = p.state.sample_peer(
                p.key,
                deadline(),
                |_| Err(std::io::Error::from_raw_os_error(code)),
                |_, _| panic!("no candidate"),
            );
            assert_eq!(
                result,
                if matches!(code, libc::ENOPROTOOPT | libc::EOPNOTSUPP) {
                    Outcome::Unsupported
                } else {
                    Outcome::Unknown
                }
            );
        }
        for pid in [-1, 0] {
            assert_eq!(
                p.state
                    .sample_peer(p.key, deadline(), |_| Ok(pid), |_, _| panic!("invalid PID")),
                Outcome::Unknown
            );
        }
        let mut ids = [71, 72].into_iter();
        assert_eq!(
            p.state
                .sample_peer(p.key, deadline(), |_| Ok(ids.next().unwrap()), |_, _| true),
            Outcome::Unknown
        );
        assert!(p.state.ambiguous_owner());
        assert_eq!(
            p.state
                .sample_peer(p.key, deadline(), |_| panic!("ambiguous"), |_, _| true),
            Outcome::Unknown
        );
        let p = pair("::1");
        assert_eq!(
            p.state
                .sample_peer(p.key, deadline(), |_| Ok(71), |_, _| false),
            Outcome::Unknown
        );
        assert_eq!(
            p.state.sample_peer(
                ConnKey::from_peer_addr(&p.key.client_addr),
                deadline(),
                |_| panic!("incomplete key"),
                |_, _| true
            ),
            Outcome::Unknown
        );
        assert_eq!(
            p.state
                .sample_peer(p.key, Instant::now(), |_| panic!("expired"), |_, _| true),
            Outcome::Unknown
        );
    }

    #[tokio::test]
    async fn only_initial_unsupported_reads_allow_fallback() {
        let p = pair("127.0.0.1");
        assert_eq!(
            p.state.sample_peer(
                p.key,
                deadline(),
                |_| Err(io::ErrorKind::InvalidData.into()),
                |_, _| panic!("invalid result length"),
            ),
            Outcome::Unknown
        );
        // After a candidate PID is known, a failed confirmation can never
        // turn into permission to use an older snapshot.
        for code in [
            libc::ENOPROTOOPT,
            libc::EOPNOTSUPP,
            libc::EACCES,
            libc::EPERM,
        ] {
            let mut readings = [Ok(71), Err(io::Error::from_raw_os_error(code))].into_iter();
            assert_eq!(
                p.state.sample_peer(
                    p.key,
                    deadline(),
                    |_| readings.next().unwrap(),
                    |pid, key| pid == 71 && key == &p.key,
                ),
                Outcome::Unknown
            );
            assert!(readings.next().is_none());
            assert!(p.state.cached().is_none());
        }
    }

    #[tokio::test]
    async fn peer_sampling_requires_a_bound_live_transport_through_the_last_read() {
        use tokio::io::AsyncReadExt;
        let mut p = pair("127.0.0.1");
        let unbound = ConnectionProcessState::default();
        assert_eq!(
            unbound.sample_peer(p.key, deadline(), |_| panic!("unbound"), |_, _| false),
            Outcome::Unsupported
        );
        unbound
            .peer
            .set(p.state.peer.get().unwrap().clone())
            .unwrap();
        assert_eq!(
            unbound.sample_peer(p.key, deadline(), |_| panic!("not accepted"), |_, _| false),
            Outcome::Unknown
        );
        let read = tokio::time::timeout(Duration::from_secs(1), p.server.read(&mut [])).await;
        assert_eq!(read.unwrap().unwrap(), 0);

        let mut reads = 0;
        assert_eq!(
            p.state.sample_peer(
                p.key,
                deadline(),
                |_| {
                    reads += 1;
                    if reads == 2 {
                        drop(p.token.take());
                    }
                    Ok(17)
                },
                |_, _| true,
            ),
            Outcome::Unknown
        );
        assert_eq!(reads, 2);
        assert!(p.state.cached().is_none());
    }

    #[tokio::test]
    async fn queued_or_inflight_peer_lookup_cannot_follow_socket_close() {
        let mut p = pair("127.0.0.1");
        assert_eq!(
            p.state.sample_peer(
                p.key,
                deadline(),
                |_| Ok(17),
                |_, _| {
                    drop(p.token.take());
                    true
                }
            ),
            Outcome::Unknown
        );
        drop(p.server);
        assert!(p.state.peer.get().unwrap().upgrade().is_none());
        assert_eq!(
            p.state
                .sample_peer(p.key, deadline(), |_| panic!("closed"), |_, _| true),
            Outcome::Unknown
        );
    }

    #[test]
    fn shared_or_missing_file_status_cannot_supply_a_peer() {
        for (flags, unique) in [(0u32, true), (1, false), (2, true), (3, false), (9, false)] {
            let mut info = [0u8; 24];
            info[4..8].copy_from_slice(&flags.to_ne_bytes());
            assert_eq!(unshared_file(&info), unique);
        }
        assert!(!unshared_file(&[0; 7]));
    }

    #[tokio::test]
    async fn idle_and_failed_probes_use_no_additional_descriptors() {
        // Count in a fresh child so concurrently running tests cannot change
        // the process FD count. Both ends of every loopback connection count.
        const CHILD: &str = "BIFROST_TEST_PEER_FD_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg("utils::process_info::peer::tests::idle_and_failed_probes_use_no_additional_descriptors")
                .env(CHILD, "1")
                .status().unwrap();
            assert!(status.success());
            return;
        }
        let count = || std::fs::read_dir("/dev/fd").unwrap().count();
        drop(pair("127.0.0.1"));
        let baseline = count();
        let pairs: Vec<_> = (0..32).map(|_| pair("127.0.0.1")).collect();
        let connected = baseline + 2 * pairs.len();
        assert_eq!(count(), connected);
        for p in &pairs {
            for err in [libc::EACCES, libc::ENOPROTOOPT] {
                let _ = p.state.sample_peer(
                    p.key,
                    deadline(),
                    |_| Err(io::Error::from_raw_os_error(err)),
                    |_, _| unreachable!(),
                );
            }
            assert_eq!(p.state.peer.get().unwrap().strong_count(), 1);
        }
        assert_eq!(count(), connected);
        // A later request can still introduce a genuine consumer.
        for p in &pairs {
            assert_eq!(
                p.state
                    .sample_peer(p.key, deadline(), |_| Ok(42), |_, _| true),
                Outcome::Verified(42)
            );
        }
        assert_eq!(count(), connected);
        drop(pairs);
        assert_eq!(count(), baseline);
    }

    #[tokio::test]
    async fn in_flight_probe_cannot_delay_fin_or_claim_a_closed_connection() {
        use std::io::Read;
        let mut p = pair("127.0.0.1");
        p._client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (entered, wait) = std::sync::mpsc::channel();
        let (resume, release) = std::sync::mpsc::channel();
        let state = &p.state;
        let key = p.key;
        std::thread::scope(|scope| {
            let worker = scope.spawn(move || {
                state.sample_peer(
                    key,
                    deadline(),
                    |_| {
                        entered.send(()).unwrap();
                        release.recv_timeout(Duration::from_secs(4)).unwrap();
                        Ok(17)
                    },
                    |_, _| false,
                )
            });
            wait.recv_timeout(Duration::from_secs(2)).unwrap();
            drop(p.token.take());
            drop(p.server);
            // Require EOF while the system-call substitute still owns its Arc.
            let eof = p._client.read(&mut [0; 1]);
            resume.send(()).unwrap();
            assert_eq!(eof.unwrap(), 0);
            assert_eq!(worker.join().unwrap(), Outcome::Unknown);
            assert!(state.peer.get().unwrap().upgrade().is_none());
        });
    }

    #[tokio::test]
    async fn peer_stream_preserves_vectored_writes_peek_and_half_close() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let p = pair("::1");
        p._client.set_nonblocking(true).unwrap();
        let mut client = tokio::net::TcpStream::from_std(p._client).unwrap();
        let mut server = p.server;
        tokio::time::timeout(Duration::from_secs(2), async {
            client.write_all(b"ping").await.unwrap();
            let mut data = [0; 4];
            assert!(server.peek(&mut data).await.unwrap() > 0);
            let (mut reader, mut writer) = server.split();
            reader.read_exact(&mut data).await.unwrap();
            assert_eq!(&data, b"ping");
            assert_eq!(
                writer
                    .write_vectored(&[IoSlice::new(b"po"), IoSlice::new(b"ng")])
                    .await
                    .unwrap(),
                4
            );
            writer.shutdown().await.unwrap();
            let mut response = vec![];
            client.read_to_end(&mut response).await.unwrap();
            assert_eq!(response, b"pong");
            client.write_all(b"tail").await.unwrap();
            client.shutdown().await.unwrap();
            let mut tail = vec![];
            reader.read_to_end(&mut tail).await.unwrap();
            assert_eq!(tail, b"tail");
        })
        .await
        .unwrap();
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn duplicated_client_fd_is_not_attributed_by_last_pid() {
        let p = pair("127.0.0.1");
        let client_copy = p._client.try_clone().unwrap();
        assert_eq!(p.state.peer_owner(p.key, deadline()), Outcome::Unknown);
        assert!(p.state.ambiguous_owner());
        drop(client_copy);
        assert_eq!(p.state.peer_owner(p.key, deadline()), Outcome::Unknown);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn real_mac_tcp_peer_is_verified_without_a_snapshot() {
        for ip in ["127.0.0.1", "::1"] {
            let p = pair(ip);
            assert_eq!(
                p.state.peer_owner(p.key, deadline()),
                Outcome::Verified(std::process::id())
            );
        }
    }
}
