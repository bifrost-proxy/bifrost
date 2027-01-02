//! Session-scoped explicit proxy listeners. These never listen on a LAN interface.
use super::*;
use bifrost_proxy::vpn_egress::Connection;
use serde::Deserialize;
use serde_json::Value;
use std::sync::atomic::Ordering::Relaxed;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

mod http;
mod socks;

#[derive(Deserialize, Clone, Copy, Debug)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Http,
    Socks,
    Mixed,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct Listener {
    #[serde(rename = "type")]
    kind: Kind,
    listen: IpAddr,
    listen_port: u16,
    pub(crate) tag: Option<String>,
    #[serde(default)]
    users: Vec<User>,
    #[serde(default)]
    bifrost_hysteria2_fast_open: bool,
}
#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
struct User {
    username: String,
    password: String,
}
impl Listener {
    fn authenticated(&self, username: &[u8], password: &[u8]) -> bool {
        self.users
            .iter()
            .any(|u| u.username.as_bytes() == username && u.password.as_bytes() == password)
    }
}
struct Inbound {
    journal: flows::Journal,
    exit: Arc<Exit>,
    listener: Listener,
    process: String,
}
pub(crate) fn parse(v: &Value) -> io::Result<(Vec<Listener>, Value)> {
    let mut tun = vec![];
    let mut local = vec![];
    let mut tags = std::collections::HashSet::new();
    let rows = match v {
        Value::Null => &[][..],
        Value::Array(a) => a,
        _ => std::slice::from_ref(v),
    };
    for row in rows {
        if let Some(t) = row.get("tag") {
            if !tags.insert(t.as_str().ok_or_else(|| invalid("Invalid listener tag"))?) {
                return Err(invalid("Duplicate inbound tag"));
            }
        }
        if row["type"] == "tun" {
            tun.push(row.clone());
            continue;
        }
        let l: Listener = serde_json::from_value(row.clone())
            .map_err(|_| invalid("Unsupported inbound or listener options"))?;
        let mut users = std::collections::HashSet::new();
        if l.users.len() > 64
            || l.users.iter().any(|u| {
                u.username.is_empty()
                    || u.username.contains(':')
                    || u.password.is_empty()
                    || u.username.len() > 255
                    || u.password.len() > 255
                    || !users.insert(&u.username)
            })
            || l.tag.as_deref() == Some("")
        {
            return Err(invalid("Invalid proxy user or tag"));
        }
        if l.bifrost_hysteria2_fast_open && matches!(l.kind, Kind::Http) {
            return Err(invalid(
                "Hysteria2 fast open requires a SOCKS or mixed listener",
            ));
        }
        if local.len() >= 16
            || !l.listen.is_loopback()
            || l.listen_port == 0
            || local
                .iter()
                .any(|a: &Listener| a.listen == l.listen && a.listen_port == l.listen_port)
        {
            return Err(invalid("Use up to 16 distinct loopback proxy ports"));
        }
        local.push(l);
    }
    Ok((local, Value::Array(tun)))
}
pub(super) struct NoAdapter;
impl Link for NoAdapter {
    async fn read(&self, _: &mut [u8]) -> io::Result<usize> {
        std::future::pending().await
    }
    async fn write(&self, _: &[u8]) -> io::Result<()> {
        Err(invalid("No system adapter"))
    }
}
type Bound = Vec<(Listener, TcpListener)>;
pub(super) async fn bind(config: &[Listener]) -> io::Result<Bound> {
    let mut sockets = vec![];
    for c in config {
        sockets.push((
            c.clone(),
            TcpListener::bind((c.listen, c.listen_port)).await?,
        ))
    }
    Ok(sockets)
}
pub(super) async fn run(sockets: Bound, exit: Arc<Exit>) -> io::Result<String> {
    let mut servers = futures_util::stream::FuturesUnordered::new();
    for (listener, sock) in sockets {
        servers.push(accept(
            sock,
            Arc::new(Inbound {
                exit: exit.clone(),
                journal: flows::CURRENT.try_with(Clone::clone).unwrap_or_default(),
                listener,
                process: String::new(),
            }),
        ))
    }
    match servers.next().await {
        Some(r) => r,
        None => std::future::pending().await,
    }
}
async fn accept(sock: TcpListener, exit: Arc<Inbound>) -> io::Result<String> {
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            r=sock.accept(), if tasks.len()<128=>{
                let (stream,source)=r?;
                let _ = stream.set_nodelay(true);
                let state=exit.clone();
                tasks.spawn(async move{session(stream,source,state).await});
            }
            Some(_)=tasks.join_next()=>{}
        }
    }
}
async fn session(stream: TcpStream, src: SocketAddr, exit: Arc<Inbound>) -> io::Result<()> {
    let mut first = [0u8];
    timeout(Duration::from_secs(10), stream.peek(&mut first)).await??;
    let exit = if exit.exit.plan.needs_process {
        let process =
            bifrost_proxy::utils::process_info::flow_process(src, stream.local_addr()?, false)
                .await?;
        Arc::new(Inbound {
            exit: exit.exit.clone(),
            journal: exit.journal.clone(),
            listener: exit.listener.clone(),
            process,
        })
    } else {
        exit
    };
    match (exit.listener.kind, first[0]) {
        (Kind::Socks | Kind::Mixed, 5) => socks::serve(stream, src, exit).await,
        (Kind::Http | Kind::Mixed, b'A'..=b'Z') => http::serve(stream, src, exit).await,
        _ => Err(invalid("Invalid local proxy handshake")),
    }
}

struct Upstream {
    stream: Connection,
    route: paths::Route,
    meter: flows::Meter,
    exit: Arc<Exit>,
    protocol: &'static str,
    _active_tcp: crate::metrics::ActiveFlowGuard,
    _proto_active: crate::metrics::ProtocolActiveGuard,
}
pub(super) fn record_local_outcome(exit: &Exit, route: &paths::Route, protocol: &str, ok: bool) {
    if !route.path.is_empty() {
        exit.plan.paths.record_forward_result(route, ok);
    }
    if !ok {
        exit.plane.relay_errors.fetch_add(1, Relaxed);
        exit.plane.protocols.record_error(protocol);
    }
}

pub(super) fn route_protocol(exit: &Exit, route: &paths::Route) -> &'static str {
    if route.path.is_empty() {
        "direct"
    } else {
        exit.plan.paths.protocol(route).unwrap_or(exit.protocol)
    }
}

fn download_buffer_size(protocol: &str) -> usize {
    match protocol {
        "hysteria2" | "tuic" => 64 * 1024,
        _ => 8 * 1024,
    }
}

impl Upstream {
    async fn forward(
        mut self,
        mut local: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    ) -> io::Result<()> {
        let mut stream = self.meter.stream(&mut self.stream);
        let buf_size = download_buffer_size(self.protocol);
        let result = tokio::select! {
            r = tokio::io::copy_bidirectional_with_sizes(
                &mut local, &mut stream, buf_size, buf_size,
            ) => r.map(drop),
            _=self.route.interrupted()=>Err(io::ErrorKind::ConnectionAborted.into())
        };
        record_local_outcome(&self.exit, &self.route, self.protocol, result.is_ok());
        result
    }
}
struct Destination {
    host: String,
    port: u16,
}
impl Destination {
    async fn route(
        &self,
        ctx: &Inbound,
        src: SocketAddr,
        network: &str,
        protocol: &str,
    ) -> io::Result<(SocketAddr, paths::Route, flows::Meter)> {
        let exit = &ctx.exit;
        let ip = self.host.parse::<IpAddr>().ok();
        if self.port == 0 || !profile::valid_host(&self.host) {
            return Err(invalid("Invalid proxy destination"));
        }
        let domain = if ip.is_some() { "" } else { self.host.as_str() };
        let mut t = policy::Target {
            name: domain,
            source: Some(src.ip()),
            addr: SocketAddr::new(ip.unwrap_or(Ipv4Addr::UNSPECIFIED.into()), self.port),
            network,
            query: "",
            inbound: ctx.listener.tag.as_deref().unwrap_or_default(),
            process: &ctx.process,
            protocol,
        };
        let resolved = exit
            .evaluate(&mut t, exit.mode != "smart")
            .await
            .and_then(|decision| {
                exit.outbound(t.addr, domain, decision)
                    .and_then(|choice| exit.path(choice))
            });
        let route = match resolved {
            Ok(route) => route,
            Err(err) => {
                exit.plane.protocols.record_connection("Rejected");
                return Err(err);
            }
        };
        if route.path.is_empty() && t.addr.ip().is_unspecified() {
            let ip = exit.route_lookup(domain, false, None).await?;
            t.addr.set_ip(ip)
        }
        if network == "tcp"
            && route.path.is_empty()
            && exit
                .plan
                .listeners
                .iter()
                .any(|l| SocketAddr::new(l.listen, l.listen_port) == t.addr)
        {
            return Err(invalid("Local proxy loop"));
        }
        let proto = exit.plan.paths.protocol(&route).unwrap_or("Direct");
        exit.plane.protocols.record_connection(proto);
        let meter = ctx.journal.begin(
            src,
            t.addr,
            if network == "tcp" { "TCP" } else { "UDP" },
            proto,
        );
        meter.attach_plane(exit.plane.clone());
        meter.label(domain, None);
        Ok((t.addr, route, meter))
    }
    async fn connect(
        &self,
        ctx: &Inbound,
        src: SocketAddr,
        socks: Option<&mut socks::Handshake<'_>>,
    ) -> io::Result<Upstream> {
        let protocol = if socks.is_some() { "" } else { "http" };
        let (dst, route, meter) = self.route(ctx, src, "tcp", protocol).await?;
        ctx.exit.plane.tcp_admitted.fetch_add(1, Relaxed);
        let proto = route_protocol(&ctx.exit, &route);
        let _active_tcp = ctx.exit.plane.enter_tcp();
        let _proto_active = crate::metrics::ProtocolMetrics::enter_active(&ctx.exit.plane, proto);
        let stream = if route.path.is_empty() && dst.ip().is_loopback() {
            let start = Instant::now();
            match TcpStream::connect(dst).await {
                Ok(stream) => {
                    ctx.exit
                        .plane
                        .protocols
                        .record_connect_latency("direct", start.elapsed());
                    Box::new(stream) as Connection
                }
                Err(err) => {
                    ctx.exit.plane.relay_errors.fetch_add(1, Relaxed);
                    ctx.exit.plane.protocols.record_error("direct");
                    return Err(err);
                }
            }
        } else {
            let host = if dst.ip().is_unspecified() {
                self.host.clone()
            } else {
                dst.ip().to_string()
            };
            let hy2_fast_open = socks.is_some()
                && route.path.len() == 1
                && ctx.listener.bifrost_hysteria2_fast_open
                && proto == "hysteria2";
            let prefix = match socks {
                Some(handshake) if route.path.len() == 1 && (proto == "tuic" || hy2_fast_open) => {
                    // Route selection and gateway authentication must precede local success.
                    let paths = &ctx.exit.plan.paths;
                    let ready = async { paths.client(&route).await?.ready().await };
                    ready.await.inspect_err(|err| {
                        paths.record_connect_failure(&route, err.kind() == io::ErrorKind::TimedOut);
                        ctx.exit.plane.protocols.record_error(proto);
                        ctx.exit.plane.relay_errors.fetch_add(1, Relaxed);
                    })?;
                    handshake.prefix().await?
                }
                _ => Vec::new(),
            };
            let mut pending = prefix.as_slice();
            let opened = if hy2_fast_open {
                ctx.exit
                    .open_tcp_fast_open(&route, dst, &host, &mut pending)
                    .await
            } else {
                ctx.exit
                    .open_tcp_with_prefix(&route, dst, &host, &mut pending)
                    .await
            };
            match opened {
                Ok(mut stream) => {
                    meter.count(prefix.len() - pending.len(), 0);
                    meter.stream(&mut stream).write_all(pending).await?;
                    stream
                }
                Err(err) => {
                    ctx.exit.plane.relay_errors.fetch_add(1, Relaxed);
                    return Err(err);
                }
            }
        };
        Ok(Upstream {
            stream,
            route,
            meter,
            exit: ctx.exit.clone(),
            protocol: proto,
            _active_tcp,
            _proto_active,
        })
    }
}

#[cfg(test)]
mod tests;
