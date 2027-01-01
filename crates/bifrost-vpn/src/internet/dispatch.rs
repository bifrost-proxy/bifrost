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
    fn destination(&self, dst: SocketAddr, network: &str, name: &str) -> io::Result<Option<usize>> {
        let mut target = Target {
            addr: dst,
            network,
            name,
            source: None,
            protocol: "",
            query: "",
            inbound: "",
            process: "",
        };
        let result = self.plan.evaluate(
            &self.snapshot.read().unwrap(),
            &mut target,
            self.mode != "smart",
        );
        self.outbound(target.addr, name, result)
    }
    async fn select(
        &self,
        destination: &mut SocketAddr,
        network: &str,
        name: &str,
        source: Option<SocketAddr>,
        protocol: &str,
    ) -> io::Result<Option<usize>> {
        let process = if self.plan.needs_process {
            let source =
                source.ok_or_else(|| invalid("process_name requires a live source socket"))?;
            bifrost_proxy::utils::process_info::flow_process(source, *destination, network == "udp")
                .await?
        } else {
            String::new()
        };
        let mut t = Target {
            name,
            addr: *destination,
            network,
            query: "",
            inbound: "",
            process: &process,
            source: source.map(|s| s.ip()),
            protocol,
        };
        let result = self.evaluate(&mut t, self.mode != "smart").await?;
        // A sniffed Host or SNI is routing metadata, not permission to
        // redirect an existing IP connection. Only FakeIP needs a real IP.
        destination.set_port(t.addr.port());
        if synthetic(destination.ip()) {
            destination.set_ip(t.addr.ip());
        }
        self.outbound(t.addr, name, result)
    }
    pub(super) fn outbound(
        &self,
        dst: SocketAddr,
        name: &str,
        result: Option<Decision>,
    ) -> io::Result<Option<usize>> {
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
    pub(super) async fn evaluate(
        &self,
        t: &mut Target<'_>,
        use_final: bool,
    ) -> io::Result<Option<Decision>> {
        let mut cursor = 0;
        loop {
            let action = self
                .plan
                .step(&self.snapshot.read().unwrap(), t, use_final, &mut cursor);
            let Some(Decision::Resolve(server)) = action else {
                return Ok(action);
            };
            if !t.name.is_empty() && t.name.parse::<IpAddr>().is_err() {
                let ip = timeout(
                    Duration::from_secs(5),
                    self.route_lookup(t.name, t.addr.is_ipv6(), server),
                )
                .await??;
                t.addr.set_ip(ip);
            }
        }
    }
    pub(super) async fn route_lookup(
        &self,
        name: &str,
        v6: bool,
        server: Option<usize>,
    ) -> io::Result<IpAddr> {
        use hickory_proto::{
            op::Query,
            rr::{Name, RData, RecordType},
        };
        let resolver = match server {
            Some(i) => self.plan.dns.named(i),
            None => self.plan.dns.select(
                &self.snapshot.read().unwrap(),
                name,
                if v6 { "AAAA" } else { "A" },
            ),
        };
        let allowed = |ip: &IpAddr| {
            ip.is_ipv6() == v6
                && !synthetic(*ip)
                && profile::valid_gateway(*ip)
                && !ip.to_canonical().is_loopback()
        };
        let missing = || invalid("Route resolution returned no usable address");
        if resolver == Resolver::System {
            return tokio::net::lookup_host((name, 0))
                .await?
                .map(|a| a.ip())
                .find(allowed)
                .ok_or_else(missing);
        }
        if matches!(resolver, Resolver::Fake | Resolver::Private) {
            return Err(missing());
        }
        let mut query = Message::query();
        query.metadata.id = rand::random();
        query.metadata.recursion_desired = true;
        query.add_query(Query::query(
            Name::from_ascii(name).map_err(|_| missing())?,
            if v6 { RecordType::AAAA } else { RecordType::A },
        ));
        let bytes = query.to_vec().map_err(io::Error::other)?;
        let data = self.exchange_dns(None, bytes, Some(resolver)).await?;
        let answer = Message::from_vec(&data).map_err(|_| missing())?;
        if answer.metadata.response_code != hickory_proto::op::ResponseCode::NoError
            || answer.metadata.truncation
        {
            return Err(missing());
        }
        answer
            .answers
            .into_iter()
            .filter_map(|r| match r.data {
                RData::A(a) => Some(IpAddr::V4(a.0)),
                RData::AAAA(a) => Some(IpAddr::V6(a.0)),
                _ => None,
            })
            .find(allowed)
            .ok_or_else(missing)
    }
    async fn resolve(&self, dst: SocketAddr, data: Vec<u8>) -> io::Result<Vec<u8>> {
        self.exchange_dns(Some(dst), data, None).await
    }
    async fn exchange_dns(
        &self,
        dst: Option<SocketAddr>,
        data: Vec<u8>,
        selected: Option<Resolver>,
    ) -> io::Result<Vec<u8>> {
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
        let resolver = selected.unwrap_or_else(|| {
            self.plan
                .dns
                .select(&self.snapshot.read().unwrap(), &name, &kind)
        });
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
                    dst.ok_or_else(|| invalid("Missing DNS destination"))?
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
    async fn observe_path(
        &self,
        dst: &mut SocketAddr,
        network: &str,
        name: &str,
        source: Option<SocketAddr>,
        protocol: &str,
        meter: &flows::Meter,
    ) -> io::Result<paths::Route> {
        let resolved = self
            .select(dst, network, name, source, protocol)
            .await
            .and_then(|choice| self.path(choice));
        let label = match &resolved {
            Ok(path) if path.path.is_empty() => Some("Direct"),
            Ok(path) => self.plan.paths.protocol(path),
            Err(_) => Some("Rejected"),
        };
        meter.label(name, label);
        if let Some(proto) = label {
            self.plane.protocols.record_connection(proto);
        }
        resolved
    }
    #[cfg(test)]
    async fn tcp(
        &self,
        stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
        dst: SocketAddr,
        meter: &flows::Meter,
    ) -> io::Result<()> {
        self.tcp_from(None, stream, dst, meter).await
    }
    pub(super) async fn tcp_from(
        &self,
        source: Option<SocketAddr>,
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
        let mut path = self
            .observe_path(&mut dst, "tcp", &name, source, protocol, meter)
            .await?;
        let host = if synthetic(dst.ip()) {
            name
        } else {
            dst.ip().to_string()
        };
        let proto = if path.path.is_empty() {
            "direct"
        } else {
            self.plan.paths.protocol(&path).unwrap_or(self.protocol)
        };
        let _proto_active = crate::metrics::ProtocolMetrics::enter_active(&self.plane, proto);
        let mut pending = prefix.as_slice();
        let up = match timeout(
            Duration::from_secs(30),
            self.open_tcp_with_prefix(&path, dst, &host, &mut pending),
        )
        .await
        {
            Ok(res) => res?,
            Err(elapsed) => {
                if !path.path.is_empty() {
                    self.plan.paths.record_connect_failure(&path, true);
                }
                self.plane.protocols.record_error(proto);
                return Err(elapsed.into());
            }
        };
        // The confirmed CONNECT may already have carried the sniffed bytes.
        meter.count(prefix.len() - pending.len(), 0);
        let mut up = meter.stream(up);
        tokio::select! {
            result=async{
                up.write_all(pending).await?;
                tokio::io::copy_bidirectional_with_sizes(&mut stream, &mut up, 32768, 32768).await?;
                Ok(())
            }=>{
                if !path.path.is_empty() {
                    self.plan.paths.record_forward_result(&path, result.is_ok());
                }
                if result.is_err() {
                    self.plane.protocols.record_error(proto);
                }
                result
            },
            _=path.interrupted()=>Err(io::ErrorKind::ConnectionAborted.into())
        }
    }
    pub(super) fn path(&self, index: Option<usize>) -> io::Result<paths::Route> {
        index
            .map(|i| self.plan.paths.route(i))
            .transpose()
            .map(Option::unwrap_or_default)
    }
    pub(super) async fn open_tcp(
        &self,
        path: &paths::Route,
        dst: SocketAddr,
        host: &str,
    ) -> io::Result<bifrost_proxy::vpn_egress::Connection> {
        self.open_tcp_with_prefix(path, dst, host, &mut &[][..])
            .await
    }
    pub(super) async fn open_tcp_with_prefix(
        &self,
        path: &paths::Route,
        dst: SocketAddr,
        host: &str,
        prefix: &mut &[u8],
    ) -> io::Result<bifrost_proxy::vpn_egress::Connection> {
        self.open_tcp_mode(path, dst, host, prefix, false).await
    }
    pub(super) async fn open_tcp_fast_open(
        &self,
        path: &paths::Route,
        dst: SocketAddr,
        host: &str,
        prefix: &mut &[u8],
    ) -> io::Result<bifrost_proxy::vpn_egress::Connection> {
        self.open_tcp_mode(path, dst, host, prefix, true).await
    }
    async fn open_tcp_mode(
        &self,
        path: &paths::Route,
        dst: SocketAddr,
        host: &str,
        prefix: &mut &[u8],
        fast_open: bool,
    ) -> io::Result<bifrost_proxy::vpn_egress::Connection> {
        let start = Instant::now();
        if path.path.is_empty() {
            if synthetic(dst.ip()) {
                return Err(invalid("Direct path cannot dial a synthetic address"));
            }
            let res = self.direct_tcp(dst).await;
            match res {
                Ok(stream) => {
                    self.plane
                        .protocols
                        .record_connect_latency("direct", start.elapsed());
                    Ok(Box::new(stream))
                }
                Err(err) => {
                    self.plane.protocols.record_error("direct");
                    Err(err)
                }
            }
        } else {
            let proto = self.plan.paths.protocol(path).unwrap_or(self.protocol);
            let client = match self.plan.paths.client(path).await {
                Ok(c) => c,
                Err(err) => {
                    self.plan
                        .paths
                        .record_connect_failure(path, err.kind() == io::ErrorKind::TimedOut);
                    self.plane.protocols.record_error(proto);
                    return Err(err);
                }
            };
            let result = if fast_open {
                client.tcp_fast_open(host, dst.port(), prefix).await
            } else {
                client.tcp_with_prefix(host, dst.port(), prefix).await
            };
            match result {
                Ok(conn) => {
                    let elapsed = start.elapsed();
                    self.plan
                        .paths
                        .record_connect_success(path, elapsed.as_millis() as u64);
                    self.plane.protocols.record_connect_latency(proto, elapsed);
                    Ok(conn)
                }
                Err(err) => {
                    self.plan
                        .paths
                        .record_connect_failure(path, err.kind() == io::ErrorKind::TimedOut);
                    self.plane.protocols.record_error(proto);
                    Err(err)
                }
            }
        }
    }
    #[cfg(test)]
    async fn udp(
        &self,
        dst: SocketAddr,
        rx: mpsc::Receiver<Vec<u8>>,
        tx: mpsc::Sender<Vec<u8>>,
        meter: &flows::Meter,
    ) -> io::Result<()> {
        self.udp_from(None, dst, rx, tx, meter).await
    }
    pub(super) async fn udp_from(
        &self,
        source: Option<SocketAddr>,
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
        let mut dst = dst;
        let mut path = self
            .observe_path(&mut dst, "udp", &name, source, "", meter)
            .await?;
        if !path.path.is_empty() {
            let proto = self.plan.paths.protocol(&path).unwrap_or(self.protocol);
            let _proto_active = crate::metrics::ProtocolMetrics::enter_active(&self.plane, proto);
            let gateway = match self.plan.paths.client(&path).await {
                Ok(g) => g,
                Err(err) => {
                    self.plan
                        .paths
                        .record_connect_failure(&path, err.kind() == io::ErrorKind::TimedOut);
                    self.plane.protocols.record_error(proto);
                    return Err(err);
                }
            };
            return tokio::select! {
                r=gateway.udp_target(dst,synthetic(dst.ip()).then_some(name.as_str()),rx,tx)=>{
                    self.plan.paths.record_forward_result(&path, r.is_ok());
                    if r.is_err() {
                        self.plane.protocols.record_error(proto);
                    }
                    r
                },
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
