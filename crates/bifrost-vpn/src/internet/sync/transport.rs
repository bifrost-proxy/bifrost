use super::*;
use bifrost_proxy::vpn_egress::sync_packet;
use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;

#[derive(Clone)]
pub(crate) struct Pipe {
    outgoing: std::sync::Arc<Mutex<mpsc::Receiver<Vec<u8>>>>,
    incoming: mpsc::Sender<Vec<u8>>,
}
impl Pipe {
    pub async fn next(&self) -> Option<Vec<u8>> {
        self.outgoing.lock().await.recv().await
    }
    pub fn accept(&self, bytes: &[u8]) {
        if bytes.len() <= 1280 {
            let _ = self.incoming.try_send(bytes.to_vec());
        }
    }
}
pub(super) struct PrivateTransport {
    ip: Ipv4Addr,
    tx: mpsc::Sender<Vec<u8>>,
    rx: mpsc::Receiver<Vec<u8>>,
}
impl PrivateTransport {
    pub fn attach(p: &mut profile::Profile) -> Self {
        let (tx, outgoing) = mpsc::channel(4);
        let (incoming, rx) = mpsc::channel(4);
        p.channel = Some(Pipe {
            outgoing: std::sync::Arc::new(Mutex::new(outgoing)),
            incoming,
        });
        Self { ip: p.ip, tx, rx }
    }
    async fn request(&mut self, q: &Request) -> io::Result<Vec<u8>> {
        let nonce = rand::random();
        let mut bytes = vec![];
        let mut size = None;
        loop {
            let offset = bytes.len();
            let packet = sync_packet::request(self.ip, nonce, offset, q).ok_or_else(bad)?;
            let mut received = false;
            for _ in 0..3 {
                self.tx.send(packet.clone()).await.map_err(|_| bad())?;
                let answer = timeout(Duration::from_millis(850), async {
                    while let Some(p) = self.rx.recv().await {
                        if let Some((total, block)) = sync_packet::chunk(&p, self.ip, nonce, offset)
                        {
                            if size.is_some_and(|n| n != total) {
                                return Err(bad());
                            }
                            size = Some(total);
                            bytes.extend_from_slice(block);
                            return Ok(());
                        }
                    }
                    Err(bad())
                })
                .await;
                if let Ok(r) = answer {
                    r?;
                    received = true;
                    break;
                }
            }
            if !received {
                return Err(bad());
            }
            if Some(bytes.len()) == size {
                return Ok(bytes);
            }
        }
    }
}

pub(super) enum Transport<'a> {
    Proxy(&'a Client),
    Private(PrivateTransport),
}
impl Transport<'_> {
    pub async fn request(&mut self, q: Request) -> io::Result<Vec<u8>> {
        timeout(Duration::from_secs(15), async {
            match self {
                Self::Proxy(c) => http(c.tcp(wire::HOST, 80).await?, &q).await,
                Self::Private(p) => p.request(&q).await,
            }
        })
        .await?
    }
    pub async fn manifest(&mut self) -> io::Result<Manifest> {
        let m: Manifest =
            serde_json::from_slice(&self.request(Request::Manifest).await?).map_err(|_| bad())?;
        if m.instance.len() > 100
            || m.instance.is_empty()
            || m.generation == 0
            || !(60..=86400).contains(&m.interval_seconds)
            || m.digest.len() != 64
        {
            return Err(bad());
        }
        Ok(m)
    }
}

async fn http(stream: bifrost_proxy::vpn_egress::Connection, q: &Request) -> io::Result<Vec<u8>> {
    let (mut tx, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(io::Error::other)?;
    let request = async {
        let mut req = hyper::Request::builder()
            .uri(q.path())
            .header("Host", wire::HOST)
            .header("Connection", "close");
        req = match q {
            Request::Manifest => req,
            Request::Snapshot(g) => req.header("Bifrost-Generation", *g),
            Request::Receipt(r) => req
                .method("POST")
                .header("Bifrost-Receipt", serde_json::to_string(r)?),
        };
        let res = tx
            .send_request(req.body(Empty::<Bytes>::new()).map_err(|_| bad())?)
            .await
            .map_err(io::Error::other)?;
        if res.status() != 200 {
            return Err(bad());
        }
        Ok(Limited::new(res.into_body(), wire::LIMIT)
            .collect()
            .await
            .map_err(|_| bad())?
            .to_bytes()
            .to_vec())
    };
    tokio::pin!(request);
    tokio::select! {v=&mut request=>v,r=conn=>{r.map_err(io::Error::other)?;request.await}}
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    #[tokio::test]
    async fn profile_sync_http_frames() {
        for q in [
            Request::Manifest,
            Request::Snapshot(12),
            Request::Receipt(Receipt {
                target: 12,
                active: 12,
                sequence: 1,
                client: 2,
                outcome: Outcome::Applied,
            }),
        ] {
            for status in [200, 404] {
                let (client, mut server) = tokio::io::duplex(4096);
                let handler = async {
                    let mut data = [0; 2048];
                    let n = server.read(&mut data).await.unwrap();
                    let req = std::str::from_utf8(&data[..n]).unwrap();
                    assert!(req.contains(q.path()) && req.contains(wire::HOST));
                    match q {
                        Request::Manifest => assert!(req.starts_with("GET ")),
                        Request::Snapshot(_) => assert!(req.contains("bifrost-generation: 12")),
                        Request::Receipt(_) => {
                            assert!(req.starts_with("POST ") && req.contains("bifrost-receipt: "))
                        }
                    }
                    server
                        .write_all(
                            format!("HTTP/1.1 {status} result\r\nContent-Length: 2\r\n\r\nOK")
                                .as_bytes(),
                        )
                        .await
                        .unwrap();
                };
                let (r, _) = tokio::join!(http(Box::new(client), &q), handler);
                assert_eq!(r.ok(), (status == 200).then(|| b"OK".to_vec()));
            }
        }
    }
}
