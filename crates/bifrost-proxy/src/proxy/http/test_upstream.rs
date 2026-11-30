use std::{convert::Infallible, net::SocketAddr, sync::Arc, time::Duration};

use bytes::Bytes;
use http_body_util::Full;
use hyper::{server::conn, service::service_fn, Method, Request, Response};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};
use tokio_rustls::TlsAcceptor;

pub(super) const FALLBACK_BODY: &[u8] = b"binary response recovered over HTTP/1.1";

pub(super) struct H2FallbackUpstream {
    address: SocketAddr,
    fallback: oneshot::Receiver<()>,
    task: JoinHandle<()>,
}

impl H2FallbackUpstream {
    pub(super) async fn start(fail_fallback: bool) -> Self {
        crate::ensure_crypto_provider();
        let ca = Arc::new(bifrost_tls::generate_root_ca().unwrap());
        let tls = bifrost_tls::SniResolver::new(ca)
            .resolve_server_config_with_alpn("localhost", &[b"h2".to_vec(), b"http/1.1".to_vec()])
            .unwrap();
        let acceptor = TlsAcceptor::from(tls);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (on_fallback, fallback) = oneshot::channel();

        let task = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let tls = acceptor.accept(socket).await.unwrap();
            assert_eq!(tls.get_ref().1.alpn_protocol(), Some(b"h2".as_slice()));
            let h2_connection = tokio::spawn(async move {
                let _ = conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(|req: Request<_>| async move {
                            assert_eq!(req.method(), Method::GET);
                            assert_eq!(req.uri().path(), "/binary");
                            Ok::<_, Infallible>(
                                Response::builder()
                                    .header("content-type", "application/octet-stream")
                                    .header("content-length", "128")
                                    .body(Full::new(Bytes::from_static(&[0; 128])))
                                    .unwrap(),
                            )
                        }),
                    )
                    .await;
            });
            // The first H2 response exceeds the proxy's buffer budget. The proxy
            // must open an HTTP/1.1 connection and retry this idempotent request.
            let (socket, _) = listener.accept().await.unwrap();
            let tls = acceptor.accept(socket).await.unwrap();
            // An HTTP/1.1-only client does not need to advertise ALPN.
            assert!(matches!(
                tls.get_ref().1.alpn_protocol(),
                None | Some(b"http/1.1")
            ));
            if fail_fallback {
                on_fallback.send(()).unwrap();
                drop(tls);
            } else {
                let callback = std::sync::Mutex::new(Some(on_fallback));
                let _ = conn::http1::Builder::new()
                    .keep_alive(false)
                    .serve_connection(
                        TokioIo::new(tls),
                        service_fn(move |req: Request<_>| {
                            assert_eq!(req.method(), Method::GET);
                            assert_eq!(
                                req.uri().path_and_query().unwrap().as_str(),
                                "/binary?mode=test"
                            );
                            callback.lock().unwrap().take().unwrap().send(()).unwrap();
                            async {
                                Ok::<_, Infallible>(
                                    Response::builder()
                                        .header("content-type", "application/octet-stream")
                                        .header("x-test-protocol", "http1")
                                        .body(Full::new(Bytes::from_static(FALLBACK_BODY)))
                                        .unwrap(),
                                )
                            }
                        }),
                    )
                    .await;
            }
            h2_connection.abort();
            // Avoid having an assertion in the H2 service silently swallowed by a join handle.
            if let Err(error) = h2_connection.await {
                if error.is_panic() {
                    std::panic::resume_unwind(error.into_panic());
                }
            }
        });
        Self {
            address,
            fallback,
            task,
        }
    }

    pub(super) fn address(&self) -> SocketAddr {
        self.address
    }

    pub(super) async fn assert_retried(&mut self) {
        tokio::time::timeout(Duration::from_secs(5), &mut self.fallback)
            .await
            .expect("loopback upstream did not receive the HTTP/1.1 fallback")
            .expect("upstream fixture failed");
        tokio::time::timeout(Duration::from_secs(5), &mut self.task)
            .await
            .expect("loopback upstream did not finish")
            .expect("upstream fixture failed");
    }
}

impl Drop for H2FallbackUpstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}
