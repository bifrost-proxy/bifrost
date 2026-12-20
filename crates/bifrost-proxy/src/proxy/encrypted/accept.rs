//! Retry transient TCP accepts without suspending UDP work or session cleanup.
use std::{future::Future, io, time::Duration};
use tokio::time::{sleep_until, Instant};

#[derive(Default)]
pub(super) struct Backoff {
    failures: u32,
    retry_at: Option<Instant>,
}

impl Backoff {
    pub(super) async fn accept<T, F>(&mut self, mut next: impl FnMut() -> F) -> io::Result<T>
    where
        F: Future<Output = io::Result<T>>,
    {
        loop {
            // select! can cancel this future every time another branch wins.
            // Keep the absolute deadline on the listener across those polls.
            if let Some(deadline) = self.retry_at {
                sleep_until(deadline).await;
            }
            let err = match next().await {
                Ok(connection) => {
                    *self = Self::default();
                    return Ok(connection);
                }
                Err(err) => err,
            };
            let fd_limit = crate::server::is_fd_limit_error(&err);
            self.failures = self.failures.saturating_add(1);
            if matches!(
                err.kind(),
                io::ErrorKind::InvalidInput
                    | io::ErrorKind::PermissionDenied
                    | io::ErrorKind::Unsupported
            ) || (!fd_limit && self.failures >= 200)
            {
                return Err(err);
            }
            // Match the main listener's capped delay and descriptor recovery.
            let step_ms = if fd_limit { 2000 } else { 500 };
            let delay_ms = (step_ms * u64::from(self.failures)).min(10_000);
            tracing::warn!(kind = ?err.kind(), delay_ms, "retrying encrypted listener accept");
            self.retry_at = Some(Instant::now() + Duration::from_millis(delay_ms));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{future::ready, io::ErrorKind};

    #[tokio::test(start_paused = true)]
    async fn cleanup_preserves_retry_deadline_then_success_resets_it() {
        let mut state = Backoff::default();
        let start = Instant::now();
        let mut attempts = 0;
        let mut next = || {
            attempts += 1;
            ready(if attempts == 1 {
                Err(ErrorKind::ConnectionAborted.into())
            } else {
                Ok(42)
            })
        };
        // Simulate session cleanup winning the select while accept backs off.
        tokio::select! {
            biased;
            result = state.accept(&mut next) => panic!("premature accept: {result:?}"),
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
        assert_eq!(state.accept(next).await.unwrap(), 42);
        assert_eq!(start.elapsed(), Duration::from_millis(500));
        assert_eq!(state.failures, 0);
        assert!(state.retry_at.is_none());
    }

    #[cfg(any(unix, windows))]
    #[tokio::test(start_paused = true)]
    async fn descriptor_pressure_has_capped_delay_and_recovers() {
        #[cfg(unix)]
        let code = libc::EMFILE;
        #[cfg(windows)]
        let code = 10024;
        let start = Instant::now();
        let mut state = Backoff::default();
        let mut remaining = 6;
        state
            .accept(|| {
                ready(if remaining == 0 {
                    Ok(())
                } else {
                    remaining -= 1;
                    Err(io::Error::from_raw_os_error(code))
                })
            })
            .await
            .unwrap();
        assert_eq!(
            start.elapsed(),
            Duration::from_secs(2 + 4 + 6 + 8 + 10 + 10)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn terminal_errors_are_reported() {
        let mut state = Backoff::default();
        let start = Instant::now();
        for kind in [
            ErrorKind::InvalidInput,
            ErrorKind::PermissionDenied,
            ErrorKind::Unsupported,
        ] {
            let err = state
                .accept(|| ready(Err::<(), _>(kind.into())))
                .await
                .unwrap_err();
            assert_eq!(err.kind(), kind);
        }
        assert_eq!(start.elapsed(), Duration::ZERO);
        let mut state = Backoff {
            failures: 199,
            retry_at: None,
        };
        let err = state
            .accept(|| ready(Err::<(), _>(ErrorKind::Other.into())))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Other);
    }

    #[tokio::test]
    async fn loopback_connection_is_served_after_transient_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let mut state = Backoff::default();
        let mut attempts = 0;
        let accepted = state.accept(|| {
            attempts += 1;
            let attempt = attempts;
            let listener = &listener;
            async move {
                if attempt == 1 {
                    return Err(io::Error::from(ErrorKind::ConnectionAborted));
                }
                listener.accept().await
            }
        });
        let (mut server, peer) = tokio::time::timeout(Duration::from_secs(5), accepted)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(peer, client.local_addr().unwrap());
        assert_eq!(attempts, 2);
        server.write_all(b"ready").await.unwrap();
        server.shutdown().await.unwrap();
        let mut reply = Vec::new();
        client.read_to_end(&mut reply).await.unwrap();
        assert_eq!(reply, b"ready");
    }
}
