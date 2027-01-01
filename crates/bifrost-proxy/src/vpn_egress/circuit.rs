//! A nested datagram transport without a local listener or a second TUN.
//! The parent is scoped to a dial (including pool lookup), not a worker thread.
use super::*;
use std::{
    pin::Pin,
    task::{ready, Context, Poll},
};
use tokio_util::sync::PollSender;
pub(crate) type Parent = (Uuid, Arc<Client>, SocketAddr);
tokio::task_local! { pub(crate) static PARENT: Option<Parent>; }

#[derive(Debug)]
pub(crate) struct Pipe {
    remote: SocketAddr,
    send: mpsc::Sender<Vec<u8>>,
    recv: std::sync::Mutex<mpsc::Receiver<Vec<u8>>>,
    worker: tokio::task::JoinHandle<io::Result<()>>,
}
impl Drop for Pipe {
    fn drop(&mut self) {
        self.worker.abort()
    }
}
fn closed() -> io::Error {
    io::ErrorKind::BrokenPipe.into()
}
impl Pipe {
    pub(crate) fn current() -> Option<Self> {
        let (_, parent, remote) = PARENT.try_with(Clone::clone).ok()??;
        Some(Self::via(parent, remote))
    }
    pub(super) fn via(parent: Arc<Client>, remote: SocketAddr) -> Self {
        let (send, rx) = mpsc::channel(128);
        let (tx, recv) = mpsc::channel(128);
        let worker = tokio::spawn(run(parent, remote, rx, tx));
        Self {
            send,
            remote,
            recv: std::sync::Mutex::new(recv),
            worker,
        }
    }
    pub(crate) async fn send(&self, data: &[u8]) -> io::Result<()> {
        self.send.send(data.to_vec()).await.map_err(|_| closed())
    }
    pub(crate) async fn receive(&self, buffer: &mut [u8]) -> io::Result<usize> {
        std::future::poll_fn(|cx| self.poll(cx, buffer)).await
    }
    fn poll(&self, cx: &mut Context<'_>, buffer: &mut [u8]) -> Poll<io::Result<usize>> {
        let packet = ready!(self.recv.lock().unwrap().poll_recv(cx)).ok_or_else(closed)?;
        let len = packet.len();
        if len > buffer.len() {
            return Poll::Ready(Err(io::ErrorKind::InvalidData.into()));
        }
        buffer[..len].copy_from_slice(&packet);
        Poll::Ready(Ok(len))
    }
}
fn run(
    parent: Arc<Client>,
    remote: SocketAddr,
    rx: mpsc::Receiver<Vec<u8>>,
    tx: mpsc::Sender<Vec<u8>>,
) -> Pin<Box<dyn std::future::Future<Output = io::Result<()>> + Send>> {
    Box::pin(async move { parent.udp(remote, rx, tx).await })
}

impl quinn::AsyncUdpSocket for Pipe {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(if self.remote.is_ipv4() {
            SocketAddr::from(([0; 4], 0))
        } else {
            SocketAddr::from(([0; 16], 0))
        })
    }
    fn try_send(&self, t: &quinn::udp::Transmit) -> io::Result<()> {
        if t.destination != self.remote {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        self.send
            .try_send(t.contents.to_vec())
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => io::ErrorKind::WouldBlock.into(),
                _ => closed(),
            })
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        buffers: &mut [io::IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let len = ready!(self.poll(cx, &mut buffers[0]))?;
        meta[0] = quinn::udp::RecvMeta {
            addr: self.remote,
            len,
            stride: len,
            ecn: None,
            dst_ip: None,
        };
        Poll::Ready(Ok(1))
    }
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn quinn::UdpPoller>> {
        Box::pin(Writable(PollSender::new(self.send.clone())))
    }
}
#[derive(Debug)]
struct Writable(PollSender<Vec<u8>>);
impl quinn::UdpPoller for Writable {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.0.poll_reserve(cx)).map_err(|_| closed())?;
        self.0.abort_send();
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quinn::AsyncUdpSocket;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, UdpSocket},
    };
    const ALG: &str = "aes-256-gcm";
    async fn listener(secret: &str, workers: &mut tokio::task::JoinSet<io::Result<()>>) -> Client {
        let proxy = ss::bind("127.0.0.1:0".parse().unwrap(), ALG, secret, &[])
            .await
            .unwrap();
        let addr = proxy.local_addr().unwrap();
        workers.spawn(proxy.serve());
        Client::new(
            addr,
            "localhost".into(),
            secret.into(),
            None,
            Transport::Shadowsocks { method: ALG.into() },
            Uplink {
                index: 0,
                bind: |_, _| Ok(()),
                tcp: |_, _, _| Ok(()),
            },
        )
    }
    #[tokio::test]
    async fn two_encrypted_hops_serve_stream_and_datagrams() {
        let mut workers = tokio::task::JoinSet::new();
        let first = Arc::new(listener("entry", &mut workers).await);
        let second = listener("exit", &mut workers).await.via(first.clone());
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = udp.local_addr().unwrap();
        let test = async {
            second.ready().await.unwrap();
            let mut stream = second
                .tcp("127.0.0.1", tcp.local_addr().unwrap().port())
                .await
                .unwrap();
            stream.write_all(b"abc").await.unwrap();
            let (mut echo, _) = tcp.accept().await.unwrap();
            let mut data = [0; 3];
            echo.read_exact(&mut data).await.unwrap();
            assert_eq!(&data, b"abc");
            echo.write_all(b"xyz").await.unwrap();
            stream.read_exact(&mut data).await.unwrap();
            assert_eq!(&data, b"xyz");
            let (tx, rx) = mpsc::channel(4);
            let (reply, mut back) = mpsc::channel(4);
            let pump = async {
                for n in 0..40 {
                    tx.send(vec![n; 3]).await.unwrap();
                    let (len, src) = udp.recv_from(&mut data).await.unwrap();
                    assert_eq!((len, data), (3, [n; 3]));
                    udp.send_to(&data, src).await.unwrap();
                    assert_eq!(back.recv().await.unwrap(), data)
                }
            };
            tokio::select! {r=second.udp(addr,rx,reply)=>panic!("{r:?}"),_=pump=>{}}
            // The QUIC socket adapter uses exactly the same authenticated forwarding path.
            let pipe = Arc::new(
                PARENT
                    .scope(Some((Uuid::new_v4(), first, addr)), async {
                        let endpoint =
                            crate::proxy::encrypted::tunnels::quic::socket::bind_client_endpoint(
                                addr,
                                &Default::default(),
                            )
                            .unwrap();
                        assert!(endpoint.local_addr().unwrap().is_ipv4());
                        Pipe::current().unwrap()
                    })
                    .await,
            );
            assert!(pipe.local_addr().unwrap().is_ipv4());
            let mut poller = pipe.clone().create_io_poller();
            std::future::poll_fn(|cx| poller.as_mut().poll_writable(cx))
                .await
                .unwrap();
            let mut frame = quinn::udp::Transmit {
                destination: addr,
                ecn: None,
                contents: b"raw",
                segment_size: None,
                src_ip: None,
            };
            pipe.try_send(&frame).unwrap();
            let (_, src) = udp.recv_from(&mut data).await.unwrap();
            udp.send_to(&data, src).await.unwrap();
            let mut meta = [quinn::udp::RecvMeta::default()];
            std::future::poll_fn(|cx| {
                pipe.poll_recv(cx, &mut [io::IoSliceMut::new(&mut data)], &mut meta)
            })
            .await
            .unwrap();
            assert_eq!((meta[0].addr, data), (addr, *b"raw"));
            frame.destination.set_port(1);
            assert!(pipe.try_send(&frame).is_err());
        };
        timeout(Duration::from_secs(12), Box::pin(test))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn datagram_pipe_enforces_backpressure_and_reports_disconnects() {
        let (send, mut outbound) = mpsc::channel(1);
        let (inbound, recv) = mpsc::channel(1);
        let pipe = Arc::new(Pipe {
            remote: "[::1]:443".parse().unwrap(),
            send,
            recv: std::sync::Mutex::new(recv),
            worker: tokio::spawn(std::future::pending()),
        });
        assert!(pipe.local_addr().unwrap().is_ipv6());
        let frame = quinn::udp::Transmit {
            destination: pipe.remote,
            ecn: None,
            contents: b"first",
            segment_size: None,
            src_ip: None,
        };
        pipe.try_send(&frame).unwrap();
        assert_eq!(
            pipe.try_send(&frame).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let mut poller = pipe.clone().create_io_poller();
        let mut cx = Context::from_waker(std::task::Waker::noop());
        assert!(poller.as_mut().poll_writable(&mut cx).is_pending());
        assert_eq!(outbound.try_recv().unwrap(), b"first");
        assert!(matches!(
            poller.as_mut().poll_writable(&mut cx),
            Poll::Ready(Ok(()))
        ));
        drop(outbound);
        assert_eq!(
            pipe.try_send(&frame).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
        assert!(
            matches!(poller.as_mut().poll_writable(&mut cx), Poll::Ready(Err(e)) if e.kind() == io::ErrorKind::BrokenPipe)
        );

        inbound.try_send(vec![1, 2]).unwrap();
        drop(inbound);
        let mut small = [0];
        assert_eq!(
            pipe.receive(&mut small).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(small, [0]);
        assert_eq!(
            pipe.receive(&mut small).await.unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }
}
