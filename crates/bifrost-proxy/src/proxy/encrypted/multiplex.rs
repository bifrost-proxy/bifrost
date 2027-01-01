//! sing-mux v0, H2Mux carrier. One session per resolved Trojan client.
use super::{target, trojan, UdpFlow};
use crate::vpn_egress::Connection;
use bytes::{Buf, Bytes};
use futures_util::{stream, SinkExt, StreamExt};
use h2::{client::SendRequest, SendStream};
use std::{
    future::Future,
    io,
    pin::Pin,
    task::{ready, Context, Poll},
    time::Duration,
};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::Mutex,
    time::timeout,
};
use tokio_util::{
    codec::{Framed, LengthDelimitedCodec},
    io::StreamReader,
};

#[derive(Default)]
pub(crate) struct Session(Mutex<Option<SendRequest<Bytes>>>);

impl Session {
    async fn sender(
        &self,
        dial: impl Future<Output = io::Result<Connection>>,
        password: &str,
    ) -> io::Result<SendRequest<Bytes>> {
        let mut pool = self.0.lock().await;
        if let Some(active) = pool.as_ref() {
            if let Ok(sender) = active.clone().ready().await {
                return Ok(sender);
            }
        }
        let mut socket = dial.await?;
        trojan::handshake(&mut socket, password, "sp.mux.sing-box.arpa", 444, false).await?;
        socket.write_all(&[0, 2]).await?;
        let (sender, driver) = h2::client::handshake(socket)
            .await
            .map_err(io::Error::other)?;
        tokio::spawn(async move {
            let _ = driver.await;
        });
        *pool = Some(sender.clone());
        sender.ready().await.map_err(io::Error::other)
    }

    pub(crate) async fn open(
        &self,
        dial: impl Future<Output = io::Result<Connection>>,
        password: &str,
        host: &str,
        port: u16,
        udp: bool,
    ) -> io::Result<Connection> {
        let dest = target(host, port)?;
        let mut sender = timeout(Duration::from_secs(12), self.sender(dial, password)).await??;
        let request = hyper::Request::connect("localhost:443")
            .body(())
            .map_err(io::Error::other)?;
        let (response, mut send) = sender
            .send_request(request, false)
            .map_err(io::Error::other)?;
        let mut header = vec![0, u8::from(udp)];
        dest.write_to_buf(&mut header);
        send.send_data(Bytes::from(header), false)
            .map_err(io::Error::other)?;
        // The server can wait for application data before flushing HEADERS.
        let incoming = async move {
            let reply = response.await.map_err(io::Error::other)?;
            if reply.status() != 200 {
                return Err(io::Error::other("H2Mux CONNECT refused"));
            }
            Ok(reply.into_body())
        };
        let frames = stream::try_unfold(
            (Some(incoming), None::<h2::RecvStream>, true),
            |(response, body, mut first)| async move {
                let mut body = match response {
                    Some(fut) => fut.await?,
                    None => body.ok_or(io::ErrorKind::InvalidData)?,
                };
                while let Some(data) = body.data().await {
                    let mut data = data.map_err(io::Error::other)?;
                    body.flow_control()
                        .release_capacity(data.len())
                        .map_err(io::Error::other)?;
                    if first && !data.is_empty() {
                        if data.get_u8() != 0 {
                            return Err(io::Error::other("H2Mux destination rejected"));
                        }
                        first = false;
                    }
                    if !data.is_empty() {
                        return Ok(Some((data, (None, Some(body), first))));
                    }
                }
                if first {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                Ok(None)
            },
        );
        Ok(Box::new(tokio::io::join(
            StreamReader::new(Box::pin(frames)),
            Writer(send),
        )))
    }
}

struct Writer(SendStream<Bytes>);
impl AsyncWrite for Writer {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let desired = buf.len().min(16384);
        self.0.reserve_capacity(desired);
        while self.0.capacity() == 0 {
            ready!(self.0.poll_capacity(cx))
                .ok_or(io::ErrorKind::BrokenPipe)?
                .map_err(io::Error::other)?;
        }
        let n = self.0.capacity().min(desired);
        self.0
            .send_data(Bytes::copy_from_slice(&buf[..n]), false)
            .map_err(io::Error::other)?;
        Poll::Ready(Ok(n))
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(
            self.0
                .send_data(Bytes::new(), true)
                .map_err(io::Error::other),
        )
    }
}

pub(crate) async fn associate(
    socket: Connection,
    host: &str,
    port: u16,
    mut flow: UdpFlow,
) -> io::Result<()> {
    let addr = target(host, port)?;
    let mut framed = Framed::new(
        socket,
        LengthDelimitedCodec::builder()
            .length_field_length(2)
            .max_frame_length(65535)
            .new_codec(),
    );
    loop {
        tokio::select! {
            message=framed.next()=> {
                let data=message.ok_or(io::ErrorKind::UnexpectedEof)??;
                flow.reply(&addr,&addr,&data).await?;
            }
            message=flow.rx.recv()=>{
                let Some(data)=message else{return Ok(())};
                let len=data.len();
                timeout(Duration::from_secs(10),framed.send(bytes::Bytes::from(data))).await??;
                flow.sent(len);
            }
            _=tokio::time::sleep(Duration::from_secs(60))=>return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::encrypted::Downstream;
    use tokio::{io::AsyncReadExt, sync::mpsc};

    #[tokio::test]
    async fn h2mux_concurrent_streams_check_status_and_datagrams() {
        let (socket, mut peer) = tokio::io::duplex(8192);
        let session = Session::default();
        let server = async move {
            // Trojan token, CRLF, CONNECT and a SOCKS domain destination.
            let mut auth = [0u8; 60];
            peer.read_exact(&mut auth).await.unwrap();
            assert_eq!(&auth[56..], b"\r\n\x01\x03");
            let len = peer.read_u8().await.unwrap();
            let mut name = vec![0; len as usize];
            peer.read_exact(&mut name).await.unwrap();
            assert_eq!(name, b"sp.mux.sing-box.arpa");
            assert_eq!(peer.read_u16().await.unwrap(), 444);
            assert_eq!(peer.read_u32().await.unwrap(), 0x0d0a0002);
            let mut h2 = h2::server::handshake(peer).await.unwrap();
            let mut step = 0;
            while let Some(Ok((request, mut response))) = h2.accept().await {
                step += 1;
                assert_eq!(request.method(), "CONNECT");
                let mut body = request.into_body();
                let reply = hyper::Response::builder()
                    .status(if step == 3 { 403 } else { 200 })
                    .body(())
                    .unwrap();
                let mut send = response.send_response(reply, false).unwrap();
                tokio::spawn(async move {
                    let data = body.data().await.unwrap().unwrap();
                    assert_eq!(data[1], u8::from(step == 2));
                    match step {
                        3 => (),
                        4 => send.send_data(Bytes::from_static(b"\x01"), true).unwrap(),
                        5 => send.send_data(Bytes::new(), true).unwrap(),
                        _ => {
                            send.send_data(Bytes::from_static(b"\0"), false).unwrap();
                            let data = body.data().await.unwrap().unwrap();
                            send.send_data(data, false).unwrap();
                            // Keep the response open until this association ends.
                            while let Some(Ok(_)) = body.data().await {}
                            let _ = send.send_data(Bytes::new(), true);
                        }
                    }
                });
            }
        };
        let task = tokio::spawn(server);
        let client = async {
            let mut stream = session
                .open(
                    async { Ok(Box::new(socket) as Connection) },
                    "fixture",
                    "localhost",
                    443,
                    false,
                )
                .await
                .unwrap();
            let more = |udp| {
                session.open(
                    async { panic!("duplicate carrier") },
                    "fixture",
                    "127.0.0.1",
                    443,
                    udp,
                )
            };
            stream.write_all(b"hello").await.unwrap();
            stream.flush().await.unwrap();
            let mut buf = [0; 5];
            stream.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"hello");
            stream.shutdown().await.unwrap();
            let datagrams = more(true).await.unwrap();
            let (send, rx) = mpsc::channel(1);
            let (reply, mut receive) = mpsc::channel(1);
            let flow = UdpFlow {
                rx,
                downstream: Downstream::Encrypted(reply, None),
            };
            let exchange = async {
                send.send(b"hello".to_vec()).await.unwrap();
                assert_eq!(receive.recv().await.unwrap().1, b"hello");
                drop(send)
            };
            let (result, ()) = tokio::join!(associate(datagrams, "127.0.0.1", 443, flow), exchange);
            result.unwrap();
            for _ in 0..3 {
                let mut refused = more(false).await.unwrap();
                assert!(refused.read_u8().await.is_err());
            }
        };
        timeout(Duration::from_secs(5), client).await.unwrap();
        task.abort();
    }
}
