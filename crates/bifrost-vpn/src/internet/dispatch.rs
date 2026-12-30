use super::*;
use hickory_proto::op::{Message, MessageType, OpCode};
use policy::{
    dns::{synthetic, Resolver},
    Decision, Target,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
impl Exit {
    pub(super) async fn refresh(&self) {
        loop {
            tokio::time::sleep(Duration::from_secs(900)).await;
            match self.plan.load(&self.gateway).await {
                Ok(next) => *self.snapshot.write().unwrap() = next,
                Err(_) => {
                    eprintln!("VPN policy update failed. Retaining the last complete snapshot.")
                }
            }
        }
    }
    fn decision(&self, dst: SocketAddr, network: &str, name: &str) -> io::Result<bool> {
        let t = Target {
            name,
            addr: dst,
            network,
            query: "",
        };
        let snapshot = self.snapshot.read().unwrap();
        let result = if self.mode == "smart" {
            self.plan.matched(&snapshot, &t)
        } else {
            self.plan.decide(&snapshot, &t)
        };
        if result == Some(Decision::Reject) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        if synthetic(dst.ip()) {
            if name.is_empty() {
                return Err(invalid("Unknown synthetic address"));
            }
            return Ok(false);
        }
        if self.mode == "global" {
            return Ok(false);
        }
        if self.mode == "smart" && result.is_none() && self.policy.direct(dst.ip()) {
            return Ok(true);
        }
        Ok(result == Some(Decision::Direct))
    }
    async fn resolve(&self, dst: SocketAddr, data: Vec<u8>) -> io::Result<Vec<u8>> {
        let q = Message::from_vec(&data).map_err(|_| invalid("Invalid DNS packet"))?;
        if q.queries.len() != 1
            || q.metadata.message_type != MessageType::Query
            || q.metadata.op_code != OpCode::Query
        {
            return Err(invalid("Invalid DNS question"));
        }
        let name = q.queries[0]
            .name()
            .to_ascii()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let kind = q.queries[0].query_type().to_string();
        let resolver = self
            .plan
            .dns
            .select(&self.snapshot.read().unwrap(), &name, &kind);
        let response = match resolver {
            Resolver::Fake | Resolver::Empty => {
                return self.names.answer(&q, &name, resolver == Resolver::Fake)
            }
            Resolver::Private | Resolver::System => {
                let private = resolver == Resolver::Private;
                if private && !self.has_private {
                    return Err(invalid("No private DNS"));
                }
                let dest = if private {
                    SocketAddr::from((DNS, 53))
                } else {
                    dst
                };
                let socket = UdpSocket::bind(if dest.is_ipv4() {
                    "0.0.0.0:0"
                } else {
                    "[::]:0"
                })
                .await?;
                if !private {
                    routes::bind(&socket2::SockRef::from(&socket), self.index, dest.is_ipv6())?
                }
                socket.connect(dest).await?;
                socket.send(&data).await?;
                let mut buf = vec![0; 65536];
                let n = socket.recv(&mut buf).await?;
                buf.truncate(n);
                buf
            }
            Resolver::Https { addr, name, proxy } => {
                let stream: bifrost_proxy::vpn_egress::Connection =
                    if proxy || self.mode == "global" {
                        self.gateway
                            .tcp(&addr.ip().to_string(), addr.port())
                            .await?
                    } else {
                        Box::new(self.direct_tcp(addr).await?)
                    };
                policy::dns::doh(stream, &name, data).await?
            }
        };
        self.names.observe(&q, &name, &response)?;
        Ok(response)
    }
    fn observe_route(
        &self,
        dst: SocketAddr,
        network: &str,
        name: &str,
        meter: &flows::Meter,
    ) -> io::Result<bool> {
        let decision = self.decision(dst, network, name);
        meter.label(
            name,
            match &decision {
                Ok(true) => Some("Direct"),
                Ok(false) => None,
                Err(_) => Some("Rejected"),
            },
        );
        decision
    }
    pub(super) async fn tcp(
        &self,
        mut stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        dst: SocketAddr,
        meter: &flows::Meter,
    ) -> io::Result<()> {
        if dst.port() == 53 && self.plan.dns.enabled {
            meter.label("", Some("DNS"));
            loop {
                let n = stream.read_u16().await?;
                let mut data = vec![0; n.into()];
                stream.read_exact(&mut data).await?;
                let r = timeout(Duration::from_secs(10), self.resolve(dst, data)).await??;
                stream
                    .write_u16(
                        r.len()
                            .try_into()
                            .map_err(|_| invalid("Large DNS answer"))?,
                    )
                    .await?;
                stream.write_all(&r).await?;
                meter.count(usize::from(n) + 2, r.len() + 2);
            }
        }
        let mut prefix = vec![];
        let mut name = self.names.lookup(dst.ip()).unwrap_or_default();
        if !synthetic(dst.ip()) && matches!(dst.port(), 80 | 443) {
            if let Some((host, _)) =
                bifrost_proxy::vpn_egress::tcp_hint(&mut stream, &mut prefix, true).await?
            {
                name = host.to_ascii_lowercase()
            }
        }
        let up: bifrost_proxy::vpn_egress::Connection =
            if self.observe_route(dst, "tcp", &name, meter)? {
                Box::new(timeout(Duration::from_secs(12), self.direct_tcp(dst)).await??)
            } else {
                let host = if synthetic(dst.ip()) {
                    name
                } else {
                    dst.ip().to_string()
                };
                self.gateway.tcp(&host, dst.port()).await?
            };
        // Meter successful upstream writes and reads, including any replayed prefix.
        let mut up = meter.stream(up);
        up.write_all(&prefix).await?;
        tokio::io::copy_bidirectional_with_sizes(&mut stream, &mut up, 32768, 32768).await?;
        Ok(())
    }
    pub(super) async fn udp(
        &self,
        dst: SocketAddr,
        mut rx: mpsc::Receiver<Vec<u8>>,
        tx: mpsc::Sender<Vec<u8>>,
        meter: &flows::Meter,
    ) -> io::Result<()> {
        if dst.port() == 53 && self.plan.dns.enabled {
            meter.label("", Some("DNS"));
            while let Some(data) = rx.recv().await {
                if let Ok(Ok(reply)) =
                    timeout(Duration::from_secs(10), self.resolve(dst, data)).await
                {
                    if tx.send(reply).await.is_err() {
                        break;
                    }
                }
            }
            return Ok(());
        }
        let name = self.names.lookup(dst.ip()).unwrap_or_default();
        if !self.observe_route(dst, "udp", &name, meter)? {
            return self
                .gateway
                .udp_target(dst, synthetic(dst.ip()).then_some(name.as_str()), rx, tx)
                .await;
        }
        let sock = UdpSocket::bind(if dst.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" }).await?;
        routes::bind(&socket2::SockRef::from(&sock), self.index, dst.is_ipv6())?;
        sock.connect(dst).await?;
        let mut buf = vec![0; 65536];
        loop {
            tokio::select! {
                data=rx.recv()=>if let Some(data)=data{sock.send(&data).await?;}else{return Ok(())},
                n=sock.recv(&mut buf)=>if tx.send(buf[..n?].to_vec()).await.is_err(){return Ok(())}
            }
        }
    }
}

#[cfg(test)]
mod tests;
