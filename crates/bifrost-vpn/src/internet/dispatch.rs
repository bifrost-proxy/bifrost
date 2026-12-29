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
            let result = self.plan.load_from(self.gateway.as_deref()).await;
            self.plan.updates.finish(ticket, result, |next| {
                *self.snapshot.write().unwrap() = next
            });
        }
    }
    #[cfg(test)]
    fn decision(&self, dst: SocketAddr, network: &str, name: &str) -> io::Result<bool> {
        Ok(self.destination(dst, network, name)?.is_none())
    }
    #[cfg(test)]
    fn destination(
        &self,
        mut dst: SocketAddr,
        network: &str,
        name: &str,
    ) -> io::Result<Option<usize>> {
        self.select(&mut dst, network, name, None, "")
    }
    fn select(
        &self,
        destination: &mut SocketAddr,
        network: &str,
        name: &str,
        source: Option<IpAddr>,
        protocol: &str,
    ) -> io::Result<Option<usize>> {
        let mut t = Target {
            name,
            addr: *destination,
            network,
            query: "",
            source,
            protocol,
        };
        let snapshot = self.snapshot.read().unwrap();
        let result = self.plan.evaluate(&snapshot, &mut t, self.mode != "smart");
        let dst = t.addr;
        *destination = dst;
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
            None if self.gateway.is_none() => None,
            Some(Decision::Direct) => None,
            Some(Decision::Via(i)) => Some(i),
            _ => Some(self.plan.default_index()),
        })
    }
    async fn quic_dns(
        &self,
        path: &paths::Route,
        addr: SocketAddr,
        name: &str,
        ca: Option<&str>,
        uri: Option<&str>,
        data: Vec<u8>,
    ) -> io::Result<Vec<u8>> {
        let endpoint = if path.path.is_empty() {
            if self.mode == "global" {
                return Err(invalid("No proxy for global DNS"));
            }
            policy::quic::direct(addr, self.index)?
        } else {
            let socket = self.plan.paths.client(path).await?.quic_socket(addr);
            quinn::Endpoint::new_with_abstract_socket(
                Default::default(),
                None,
                socket,
                Arc::new(quinn::TokioRuntime),
            )?
        };
        policy::quic::query(endpoint, addr, name, ca, uri, data).await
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
            Resolver::Refused => policy::dns::local(&q, &[], true)?,
            Resolver::Hosts(ref records) => {
                policy::dns::local(&q, records.get(&name).map_or(&[], Vec::as_slice), false)?
            }
            Resolver::Tcp(addr) | Resolver::Tls(addr, _, _) => {
                let path = self.path((self.mode == "global").then(|| self.plan.default_index()))?;
                let mut stream = self.open_tcp(&path, addr, &addr.ip().to_string()).await?;
                if let Resolver::Tls(_, host, ca) = resolver {
                    stream = Box::new(
                        policy::remote::tls_stream(
                            stream,
                            &host,
                            vec![b"dot".to_vec()],
                            ca.as_deref(),
                        )
                        .await?,
                    );
                }
                stream
                    .write_u16(
                        data.len()
                            .try_into()
                            .map_err(|_| invalid("Large DNS query"))?,
                    )
                    .await?;
                stream.write_all(&data).await?;
                stream.flush().await?;
                let mut reply = vec![0; usize::from(stream.read_u16().await?)];
                stream.read_exact(&mut reply).await?;
                reply
            }
            Resolver::Udp(addr) if self.mode == "global" => {
                let path = self.path(Some(self.plan.default_index()))?;
                if path.path.is_empty() {
                    return Err(invalid("No proxy for global DNS"));
                }
                let gateway = self.plan.paths.client(&path).await?;
                let (tx, rx) = mpsc::channel(1);
                let (back, mut replies) = mpsc::channel(1);
                tx.send(data)
                    .await
                    .map_err(|_| invalid("DNS request lost"))?;
                tokio::select! {
                    result=gateway.udp(addr,rx,back)=>{result?;return Err(invalid("No DNS reply"))},
                    response=replies.recv()=>response.ok_or_else(||invalid("No DNS reply"))?
                }
            }
            Resolver::Private | Resolver::System | Resolver::Udp(_) => {
                let private = resolver == Resolver::Private;
                if private && !self.has_private {
                    return Err(invalid("No private DNS"));
                }
                let dest = if private {
                    SocketAddr::from((DNS, 53))
                } else if let Resolver::Udp(addr) = resolver {
                    addr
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
            Resolver::Quic(addr, name, ca) => {
                let path = self.path((self.mode == "global").then(|| self.plan.default_index()))?;
                self.quic_dns(&path, addr, &name, ca.as_deref(), None, data)
                    .await?
            }
            Resolver::Https {
                h3,
                addr,
                path: uri,
                ca,
                name,
                proxy,
                detour,
            } => {
                let addr = addr.resolved()?;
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
                if h3 {
                    self.quic_dns(&path, addr, &name, ca.as_deref(), Some(&uri), data)
                        .await?
                } else {
                    let stream = self.open_tcp(&path, addr, &addr.ip().to_string()).await?;
                    policy::dns::doh(stream, &name, &uri, data, ca.as_deref()).await?
                }
            }
        };
        self.names.observe(&q, &name, &response)?;
        Ok(response)
    }
    #[cfg(test)]
    async fn tcp(
        &self,
        stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        dst: SocketAddr,
    ) -> io::Result<()> {
        self.tcp_from(None, stream, dst).await
    }
    pub(super) async fn tcp_from(
        &self,
        source: Option<IpAddr>,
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
        let mut dst = dst;
        let mut protocol = "";
        let mut prefix = vec![];
        let mut name = self.names.lookup(dst.ip()).unwrap_or_default();
        let standard = matches!(dst.port(), 80 | 443);
        if self.plan.inspect || (!synthetic(dst.ip()) && standard) {
            if let Some((host, _)) =
                bifrost_proxy::vpn_egress::tcp_hint(&mut stream, &mut prefix, standard).await?
            {
                protocol = if prefix.first() == Some(&22) {
                    "tls"
                } else {
                    "http"
                };
                if !synthetic(dst.ip()) {
                    name = host.to_ascii_lowercase()
                }
            }
        }
        let mut path = self.path(self.select(&mut dst, "tcp", &name, source, protocol)?)?;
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
    #[cfg(test)]
    async fn udp(
        &self,
        dst: SocketAddr,
        rx: mpsc::Receiver<Vec<u8>>,
        tx: mpsc::Sender<Vec<u8>>,
    ) -> io::Result<()> {
        self.udp_from(None, dst, rx, tx).await
    }
    pub(super) async fn udp_from(
        &self,
        source: Option<IpAddr>,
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
        let mut dst = dst;
        let mut path = self.path(self.select(&mut dst, "udp", &name, source, "")?)?;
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
