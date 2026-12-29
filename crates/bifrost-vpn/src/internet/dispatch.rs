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
            let ticket = self.plan.updates.next().await;
            let result = self.plan.load(&self.gateway).await;
            self.plan.updates.finish(ticket, result, |next| {
                *self.snapshot.write().unwrap() = next
            });
        }
    }
    #[cfg(test)]
    fn decision(&self, dst: SocketAddr, network: &str, name: &str) -> io::Result<bool> {
        Ok(self.destination(dst, network, name)?.is_none())
    }
    fn destination(&self, dst: SocketAddr, network: &str, name: &str) -> io::Result<Option<usize>> {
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
            if !matches!(result, Some(Decision::Via(_))) {
                return Ok(Some(self.plan.default_index()));
            }
        }
        if self.mode == "global" {
            return Ok(Some(self.plan.default_index()));
        }
        if self.mode == "smart" && result.is_none() && self.policy.direct(dst.ip()) {
            return Ok(None);
        }
        Ok(match result {
            Some(Decision::Direct) => None,
            Some(Decision::Via(i)) => Some(i),
            _ => Some(self.plan.default_index()),
        })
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
            Resolver::Https {
                addr,
                name,
                proxy,
                detour,
            } => {
                let choice = if proxy || self.mode == "global" {
                    Some(
                        detour
                            .as_deref()
                            .map(|tag| self.plan.paths.index(tag))
                            .transpose()?
                            .unwrap_or_else(|| self.plan.default_index()),
                    )
                } else {
                    None
                };
                let path = self.path(choice)?;
                let stream = self.open_tcp(&path, addr, &addr.ip().to_string()).await?;
                policy::dns::doh(stream, &name, data).await?
            }
        };
        self.names.observe(&q, &name, &response)?;
        Ok(response)
    }
    pub(super) async fn tcp(
        &self,
        mut stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        dst: SocketAddr,
    ) -> io::Result<()> {
        if dst.port() == 53 && self.plan.dns.enabled {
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
        let mut path = self.path(self.destination(dst, "tcp", &name)?)?;
        let host = if synthetic(dst.ip()) {
            name
        } else {
            dst.ip().to_string()
        };
        let mut up = timeout(Duration::from_secs(30), self.open_tcp(&path, dst, &host)).await??;
        tokio::select! {
            result=async{
                up.write_all(&prefix).await?;
                tokio::io::copy_bidirectional(&mut stream,&mut up).await?;
                Ok(())
            }=>result,
            _=path.interrupted()=>Err(io::ErrorKind::ConnectionAborted.into())
        }
    }
    fn path(&self, index: Option<usize>) -> io::Result<paths::Route> {
        index
            .map(|i| self.plan.paths.route(i))
            .transpose()
            .map(Option::unwrap_or_default)
    }
    async fn open_tcp(
        &self,
        path: &paths::Route,
        dst: SocketAddr,
        host: &str,
    ) -> io::Result<bifrost_proxy::vpn_egress::Connection> {
        if path.path.is_empty() {
            if synthetic(dst.ip()) {
                return Err(invalid("Direct path cannot dial a synthetic address"));
            }
            Ok(Box::new(self.direct_tcp(dst).await?))
        } else {
            self.plan
                .paths
                .client(path)
                .await?
                .tcp(host, dst.port())
                .await
        }
    }
    pub(super) async fn udp(
        &self,
        dst: SocketAddr,
        mut rx: mpsc::Receiver<Vec<u8>>,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> io::Result<()> {
        if dst.port() == 53 && self.plan.dns.enabled {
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
        let mut path = self.path(self.destination(dst, "udp", &name)?)?;
        if !path.path.is_empty() {
            let gateway = self.plan.paths.client(&path).await?;
            return tokio::select! {
                r=gateway.udp_target(dst,synthetic(dst.ip()).then_some(name.as_str()),rx,tx)=>r,
                _=path.interrupted()=>Err(io::ErrorKind::ConnectionAborted.into())
            };
        }
        if synthetic(dst.ip()) {
            return Err(invalid("Direct path cannot dial a synthetic address"));
        }
        let sock = UdpSocket::bind(if dst.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" }).await?;
        routes::bind(&socket2::SockRef::from(&sock), self.index, dst.is_ipv6())?;
        sock.connect(dst).await?;
        let mut buf = vec![0; 65536];
        loop {
            tokio::select! {
                _=path.interrupted()=>return Err(io::ErrorKind::ConnectionAborted.into()),
                data=rx.recv()=>if let Some(data)=data{sock.send(&data).await?;}else{return Ok(())},
                n=sock.recv(&mut buf)=>if tx.send(buf[..n?].to_vec()).await.is_err(){return Ok(())}
            }
        }
    }
}

#[cfg(test)]
mod tests;
