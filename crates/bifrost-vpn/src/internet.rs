//! One public stack per adapter and one shared private path. WireGuard retries must not stall HY2.
pub(crate) mod clash;
mod dispatch;
pub(crate) mod local;
pub(crate) mod sync;
use super::*;
use bifrost_proxy::vpn_egress::Client;
use futures_util::{stream, SinkExt, StreamExt, TryStreamExt};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Arc,
};
use tokio::{
    net::{TcpSocket, TcpStream, UdpSocket},
    sync::{mpsc, Mutex},
    task::JoinSet,
    time::timeout,
};
use tunnel::Link;

pub async fn detour(p: &profile::Profile, bridge: UdpSocket) -> io::Result<()> {
    let index = p
        .detour_index
        .ok_or_else(|| invalid("Missing gateway detour"))?;
    p.plan.paths.prepare().await?;
    let mut path = p.plan.paths.route(index)?;
    let hy = p.plan.paths.client(&path).await?;
    let (tx, rx) = mpsc::channel(64);
    let (back, mut replies) = mpsc::channel(64);
    let worker = Box::pin(hy.udp(SocketAddr::from((Ipv4Addr::LOCALHOST, p.port)), rx, back));
    tokio::pin!(worker);
    let mut data = vec![0; 65536];
    loop {
        tokio::select! {
            r=&mut worker=>return r,
            _=path.interrupted()=>return Err(io::ErrorKind::ConnectionAborted.into()),
            n=bridge.recv(&mut data)=>{let _=tx.try_send(data[..n?].to_vec());},
            reply=replies.recv()=>if let Some(b)=reply{bridge.send(&b).await?;}else{return Err(io::ErrorKind::BrokenPipe.into())}
        }
    }
}
struct Exit {
    protocol: &'static str,
    gateway: Option<Arc<Client>>,
    plan: Arc<policy::Plan>,
    snapshot: std::sync::RwLock<policy::Snapshot>,
    mode: String,
    has_private: bool,
    names: policy::dns::Cache,
    index: u32,
    policy: routes::Split,
}
impl Exit {
    async fn test_groups(&self) {
        self.plan.paths.probes(self.index, &self.plan.updates).await;
    }
    async fn open(p: &mut profile::Profile, policy: routes::Split, mode: &str) -> io::Result<Self> {
        if p.gateway.is_none() && p.keys.is_none() && mode == "profile" {
            // The datagram socket is connected only to select the existing
            // uplink; no traffic is sent during this route lookup.
            let index = routes::uplink(SocketAddr::from(([192, 0, 2, 1], 53)))?;
            p.uplink = Some(index);
            p.plan.dns.prepare().await?;
            let initial = p.plan.load_from(None).await?;
            p.plan.updates.initialized();
            return Ok(Self {
                protocol: "direct",
                gateway: None,
                plan: p.plan.clone(),
                mode: mode.into(),
                index,
                policy,
                has_private: false,
                names: Default::default(),
                snapshot: std::sync::RwLock::new(initial),
            });
        }
        let g = p
            .gateway
            .clone()
            .ok_or_else(|| invalid("A supported gateway is required"))?;
        let server = timeout(
            Duration::from_secs(8),
            tokio::net::lookup_host((&*g.host, g.port)),
        )
        .await??
        .find(|s| profile::valid_gateway(s.ip()))
        .ok_or_else(|| invalid("No gateway address"))?;
        let index = match p.uplink {
            Some(i) => i,
            None => routes::uplink(server)?,
        };
        if !p.detour && p.keys.is_some() {
            if p.host != g.host {
                return Err(invalid("Combined profiles require a shared gateway host"));
            }
            p.host = server.ip().to_string();
        }
        p.gateway.as_mut().unwrap().host = server.ip().to_string();
        p.uplink = Some(index);
        let protocol = g.protocol.name();
        p.plan.paths.prepare().await?;
        p.plan.dns.prepare().await?;
        let primary = p.plan.paths.index(&g.tag)?;
        let hy = p.plan.paths.client(&p.plan.paths.route(primary)?).await?;
        hy.ready()
            .await
            .map_err(|_| invalid("Gateway preflight failed before route installation"))?;
        let initial = p.plan.load(&hy).await?;
        p.plan.updates.initialized();
        Ok(Self {
            snapshot: std::sync::RwLock::new(initial),
            plan: p.plan.clone(),
            has_private: p.keys.is_some(),
            names: Default::default(),
            mode: mode.into(),
            protocol,
            gateway: Some(hy),
            index,
            policy,
        })
    }
    async fn direct_tcp(&self, dst: SocketAddr) -> io::Result<TcpStream> {
        let sock = if dst.is_ipv4() {
            TcpSocket::new_v4()?
        } else {
            TcpSocket::new_v6()?
        };
        routes::bind(&socket2::SockRef::from(&sock), self.index, dst.is_ipv6())?;
        sock.connect(dst).await
    }
}

#[cfg(test)]
pub(crate) async fn live_policy(p: &mut profile::Profile) -> impl std::future::Future<Output = ()> {
    let exit = Exit::open(p, routes::Split::new(false, vec![]).unwrap(), "profile")
        .await
        .unwrap();
    async move { exit.refresh().await }
}

struct Private<'a, L> {
    dev: &'a L,
    rx: Mutex<mpsc::Receiver<Vec<u8>>>,
}
impl<L: Link> Link for Private<'_, L> {
    async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let mut rx = self.rx.lock().await;
        let data = rx.recv().await.ok_or(io::ErrorKind::BrokenPipe)?;
        buf[..data.len()].copy_from_slice(&data);
        Ok(data.len())
    }
    async fn write(&self, buf: &[u8]) -> io::Result<()> {
        self.dev.write(buf).await
    }
}
type Datagram = (Vec<u8>, SocketAddr, SocketAddr);
async fn relay(
    exit: Arc<Exit>,
    src: SocketAddr,
    dst: SocketAddr,
    mut flow: mpsc::Receiver<Vec<u8>>,
    out: mpsc::Sender<Datagram>,
    meter: flows::Meter,
) -> io::Result<()> {
    let (tx, rx) = mpsc::channel(32);
    let (back, mut replies) = mpsc::channel(32);
    let worker = exit.udp_from(Some(src), dst, rx, back, &meter);
    tokio::pin!(worker);
    loop {
        tokio::select! {
            r=&mut worker=>return r,
            data=flow.recv()=>if let Some(b)=data{let n=b.len(); if tx.try_send(b).is_ok(){meter.count(n,0);}}else{return Ok(())},
            data=replies.recv()=>if let Some(b)=data{let n=b.len(); if out.try_send((b,dst,src)).is_ok(){meter.count(0,n);}}else{return Ok(())},
            _=tokio::time::sleep(Duration::from_secs(60))=>return Ok(())
        }
    }
}
fn public(ip: IpAddr) -> bool {
    !ip.is_multicast()
        && !ip.is_unspecified()
        && !ip.is_loopback()
        && !matches!(ip,IpAddr::V4(v) if in_net(v)||v.is_broadcast())
}
async fn forward(
    dev: &impl Link,
    exit: Arc<Exit>,
    private: mpsc::Sender<Vec<u8>>,
    mtu: u16,
) -> io::Result<()> {
    let (stack, runner, udp, tcp) = netstack_smoltcp::StackBuilder::default()
        .enable_tcp(true)
        .enable_udp(true)
        // The stack terminates TCP on the local adapter. Its send and receive
        // windows are each allocated twice (socket and application ring).
        // Keep the local leg bounded independently of the remote transport.
        .tcp_recv_buffer_size(64 * 1024)
        .tcp_send_buffer_size(64 * 1024)
        .mtu(mtu as usize)
        .build()?;
    let (mut feed, frames) = stack.split();
    let mut runner = runner.unwrap();
    let mut tcp = tcp.unwrap();
    let (mut udp_rx, udp_tx) = udp.unwrap().split();
    let (out, mut incoming) = mpsc::channel(256);
    let mut tasks = JoinSet::new();
    let mut flows = HashMap::<(SocketAddr, SocketAddr), mpsc::Sender<Vec<u8>>>::new();
    // Never await a channel write inside the dispatch branches. The same
    // task drives the consumers that free its capacity. Keep each pump pinned
    // so other ready branches cannot cancel an in-flight frame.
    let ingress = async {
        let mut frame = vec![0; 65536];
        loop {
            let n = dev.read(&mut frame).await?;
            let packet = &frame[..n];
            if packet.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            if packet[0] >> 4 == 4 && packet.get(16..19) == Some(&[10, 77, 0]) {
                let _ = private.try_send(packet.to_vec());
            } else if matches!(packet[0] >> 4, 4 | 6) {
                feed.send(packet.to_vec()).await?;
            }
            tokio::task::consume_budget().await;
        }
    };
    let egress = frames.try_for_each(|packet| async move { dev.write(&packet).await });
    let replies = stream::poll_fn(|cx| incoming.poll_recv(cx))
        .map(Ok)
        .forward(udp_tx);
    tokio::pin!(ingress, egress, replies);
    let mut clean = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            r=&mut runner=>return r,
            r=&mut ingress=>return r,
            r=&mut egress=>return r,
            r=&mut replies=>return r,
            Some((io,src,dst))=tcp.next()=>{
                if tasks.len()<1024&&public(dst.ip()){
                    let exit=exit.clone();
                    let meter=flows::Meter::start(src,dst,"TCP",exit.protocol);
                    tasks.spawn(async move{exit.tcp_from(Some(src),io,dst,&meter).await});
                }
            }
            Some((data,src,dst))=udp_rx.next()=>{
                if !public(dst.ip()){continue}
                let key=(src,dst);
                if flows.get(&key).is_none_or(|tx|tx.is_closed()) {
                    if tasks.len()>=1024||flows.len()>=2048{continue}
                    let (tx,rx)=mpsc::channel(32);
                    let meter=flows::Meter::start(src,dst,"UDP",exit.protocol);
                    tasks.spawn(relay(exit.clone(),src,dst,rx,out.clone(),meter));
                    flows.insert(key,tx);
                }
                let _=flows[&key].try_send(data);
            }
            _=clean.tick()=>flows.retain(|_,tx| !tx.is_closed()),
            Some(_)=tasks.join_next()=>{}
        }
    }
}
pub async fn preview(
    p: &mut profile::Profile,
    dst: SocketAddr,
    domain: &str,
    network: &str,
) -> io::Result<String> {
    let exit = Exit::open(p, routes::Split::new(false, vec![])?, "profile").await?;
    if exit.plan.needs_process {
        return Err(invalid(
            "process_name requires a live socket. Use vpn connect to test this profile",
        ));
    }
    let mut target = policy::Target {
        name: domain,
        addr: dst,
        network,
        query: "",
        inbound: "",
        process: "",
        source: None,
        protocol: "",
    };
    let decision = exit
        .evaluate(&mut target, true)
        .await?
        .unwrap_or(if exit.gateway.is_none() {
            policy::Decision::Direct
        } else {
            policy::Decision::Gateway
        });
    let s = exit.snapshot.read().unwrap();
    let route = match decision {
        policy::Decision::Via(i) => exit.plan.paths.route(i)?,
        policy::Decision::Gateway => exit.plan.paths.route(exit.plan.default_index())?,
        _ => paths::Route::default(),
    };
    Ok(serde_json::json!({"destination":target.addr,"path":exit.plan.paths.tags(&route),"rule_sets":s.len(),"route":format!("{decision:?}"),"dns":exit.plan.dns.select(&s,domain,"A").label()}).to_string())
}
pub async fn connect(
    dir: &Path,
    mut p: profile::Profile,
    opts: &Options,
    mode: &str,
    direct: Vec<ipnet::IpNet>,
) -> io::Result<String> {
    let exit =
        Arc::new(Exit::open(&mut p, routes::Split::new(mode == "smart", direct)?, mode).await?);
    run_adapters::<tun_rs::AsyncDevice>(dir, &p, opts, exit, routes::change).await
}

async fn run_adapters<D: tunnel::Device>(
    dir: &Path,
    p: &profile::Profile,
    opts: &Options,
    exit: Arc<Exit>,
    apply: fn(&str, &str, bool) -> io::Result<()>,
) -> io::Result<String> {
    let (devices, _guards, name) = open_adapters::<D>(p, apply).await?;
    tokio::select! {
        r=run_public(dir,p,opts,&exit,&devices,&name)=>r,
        _=exit.refresh()=>unreachable!(),
    }
}

async fn open_adapters<D: tunnel::Device>(
    p: &profile::Profile,
    apply: fn(&str, &str, bool) -> io::Result<()>,
) -> io::Result<(Vec<D>, Vec<routes::Routes>, String)> {
    if p.plan.adapters.is_empty() && !p.plan.listeners.is_empty() {
        return Ok((vec![], vec![], "loopback".into()));
    }
    let mut devices = vec![];
    let mut guards = vec![];
    let mut names = vec![];
    let plans = &p.plan.adapters;
    for i in 0..plans.len().max(1) {
        let a = plans.get(i);
        let ip = if i == 0 { p.ip } else { plans[i].v4.addr() };
        let (dev, name) = tunnel::adapter_for::<D>(ip, true, a, p.mtu).await?;
        guards.push(routes::Routes::install(name.clone(), a, apply)?);
        names.push(name);
        devices.push(dev);
    }
    Ok((devices, guards, names.join(",")))
}

async fn run_public(
    dir: &Path,
    p: &profile::Profile,
    opts: &Options,
    exit: &Arc<Exit>,
    devices: &[impl Link],
    name: &str,
) -> io::Result<String> {
    let listeners = local::bind(&p.plan.listeners).await?;
    let controller = clash::bind(&p.plan).await?;
    let journal = flows::CURRENT.try_with(Clone::clone).unwrap_or_default();
    flows::CURRENT
        .scope(journal.clone(), async {
            tokio::select! {
                r=clash::run(controller,exit.clone(),journal)=>r,
                r=local::run(listeners,exit.clone())=>r,
                r=run_stack(dir,p,opts,exit,devices,name)=>r,
                _=exit.test_groups()=>unreachable!(),
            }
        })
        .await
}

async fn run_stack(
    dir: &Path,
    p: &profile::Profile,
    opts: &Options,
    exit: &Arc<Exit>,
    devices: &[impl Link],
    name: &str,
) -> io::Result<String> {
    if devices.is_empty() {
        control::serve(dir, p, opts, &local::NoAdapter, name).await?;
        return Ok(String::new());
    }
    let plans = &p.plan.adapters;
    let (tx, rx) = mpsc::channel(256);
    let link = Private {
        dev: &devices[0],
        rx: Mutex::new(rx),
    };
    let mut stacks = futures_util::stream::FuturesUnordered::new();
    for (i, dev) in devices.iter().enumerate() {
        stacks.push(forward(
            dev,
            exit.clone(),
            tx.clone(),
            plans.get(i).map_or(p.mtu, |a| a.mtu),
        ));
    }
    tokio::select! {
        r=control::serve(dir,p,opts,&link,name)=>r?,
        Some(r)=stacks.next()=>r?,

    }
    Ok(String::new())
}
