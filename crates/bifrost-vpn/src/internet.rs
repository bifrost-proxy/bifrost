//! One public stack per adapter and one shared private path. WireGuard retries must not stall HY2.
pub(crate) mod clash;
mod dispatch;
mod egress;
pub(crate) mod local;
mod local_tcp;
pub(crate) mod sync;
mod system;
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
    plane: Arc<flows::Plane>,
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
                plane: p.plane.clone(),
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
            plane: p.plane.clone(),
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
// One bounded input per UDP association. The adapter must never await a
// slow gateway, and a full reply queue must not stop the gateway reader.
struct DatagramTx {
    tx: mpsc::Sender<Vec<u8>>,
    meter: Arc<flows::Meter>,
    last: Arc<std::sync::Mutex<tokio::time::Instant>>,
}
impl DatagramTx {
    fn queue(&self, data: Vec<u8>) -> bool {
        let n = data.len();
        if self.tx.try_send(data).is_err() {
            return false;
        }
        self.meter.count(n, 0);
        *self.last.lock().unwrap() = tokio::time::Instant::now();
        true
    }
}

fn relay(
    exit: Arc<Exit>,
    src: SocketAddr,
    dst: SocketAddr,
    out: mpsc::Sender<Datagram>,
    meter: flows::Meter,
) -> (
    DatagramTx,
    impl std::future::Future<Output = io::Result<()>>,
) {
    let (tx, rx) = mpsc::channel(32);
    let meter = Arc::new(meter);
    let last = Arc::new(std::sync::Mutex::new(tokio::time::Instant::now()));
    let sender = DatagramTx {
        tx,
        meter: meter.clone(),
        last: last.clone(),
    };
    (sender, async move {
        let _active_udp = exit.plane.enter_udp();
        meter.attach_plane(exit.plane.clone());
        let (back, mut replies) = mpsc::channel(32);
        let worker = exit.udp_from(Some(src), dst, rx, back, &meter);
        let idle = Duration::from_secs(60);
        let timer = tokio::time::sleep(idle);
        tokio::pin!(worker, timer);
        loop {
            tokio::select! {
                r=&mut worker=>return r,
                data=replies.recv()=>if let Some(b)=data{
                    let n=b.len();
                    if out.try_send((b,dst,src)).is_ok(){
                        meter.count(0,n);
                    }else{
                        exit.plane.udp_full.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                    }
                    *last.lock().unwrap()=tokio::time::Instant::now();
                }else{return Ok(())},
                _=&mut timer=>{
                    let deadline=*last.lock().unwrap()+idle;
                    if deadline<=tokio::time::Instant::now(){return Ok(())}
                    timer.as_mut().reset(deadline);
                }
            }
        }
    })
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
    adapter: Option<&policy::adapters::Adapter>,
) -> io::Result<()> {
    let mut system = system::Stack::open(adapter).await?;
    use std::sync::atomic::Ordering::Relaxed;
    let plane = &*exit.plane;
    let (stack, _, udp, _) = netstack_smoltcp::StackBuilder::default()
        .enable_udp(true)
        .mtu(mtu as usize)
        .build()?;
    let (mut feed, frames) = stack.split();
    // System reflection has a single producer and needs strict ordering.
    let workers = if system.is_some() {
        1
    } else {
        tokio::runtime::Handle::current().metrics().num_workers()
    };
    let (mut output, tcp_frames) = egress::channel(workers);
    let reflected = output.assign();
    let frames = stream::select(frames, tcp_frames.map(Ok));
    let (recycle, mut buffers) = mpsc::channel::<Vec<u8>>(32);
    let native = system.is_some();
    let (mut udp_rx, udp_tx) = udp.unwrap().split();
    let (out, mut incoming) = mpsc::channel(256);

    let mut datagrams = JoinSet::new();
    let mut flows = HashMap::<(SocketAddr, SocketAddr), DatagramTx>::new();
    // Never await a channel write inside the dispatch branches. The same
    // task drives the consumers that free its capacity. Keep each pump pinned
    // so other ready branches cannot cancel an in-flight frame.
    let ingress = async {
        let mut streams = local_tcp::Pool::new(mtu);
        let mut frame = vec![0; 65536];
        loop {
            let n = if let Some(stack) = system.as_mut() {
                tokio::select! {
                    n=dev.read(&mut frame)=>n?,
                    accepted=stack.listener.accept()=>{stack.accept(accepted?,&exit);continue},
                }
            } else {
                dev.read(&mut frame).await?
            };
            let packet = &frame[..n];
            if packet.is_empty() {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            plane.read_tun(n);
            if packet[0] >> 4 == 6 && adapter.is_some_and(|a| a.strict && a.v6.is_none()) {
                continue;
            }
            if packet[0] >> 4 == 4 && packet.get(16..19) == Some(&[10, 77, 0]) {
                if let Ok(slot) = private.try_reserve() {
                    slot.send(packet.to_vec());
                } else {
                    plane.private_full.fetch_add(1, Relaxed);
                }
            } else if let Some((src, dst, syn)) = bifrost_proxy::vpn_egress::client_tuple(packet) {
                if public(dst.ip()) {
                    if let Some(stack) = system.as_mut() {
                        if let Ok(slot) = reflected.try_reserve() {
                            let buf = buffers.try_recv().unwrap_or_default();
                            if let Some(data) = stack.translate((src, dst), syn, packet, buf) {
                                slot.send(data);
                            }
                        } else {
                            plane.tcp_full.fetch_add(1, Relaxed);
                        }
                    } else {
                        streams.forward((src, dst), syn, packet, &exit, &mut output);
                    }
                }
            } else if matches!(packet[0] >> 4, 4 | 6) {
                feed.send(packet.to_vec()).await?;
            }
            tokio::task::consume_budget().await;
        }
    };
    let recycle = &recycle;
    let egress = frames.try_for_each(|packet| async move {
        let start = Instant::now();
        dev.write(&packet).await?;
        plane.written_bytes(packet.len(), start.elapsed());
        if native && packet.capacity() <= 2 * mtu as usize {
            let _ = recycle.try_send(packet);
        }
        Ok(())
    });
    let replies = stream::poll_fn(|cx| incoming.poll_recv(cx))
        .map(Ok)
        .forward(udp_tx);
    tokio::pin!(ingress, egress, replies);
    let mut clean = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            r=&mut ingress=>return r,
            r=&mut egress=>return r,
            r=&mut replies=>return r,
            Some((data,src,dst))=udp_rx.next()=>{
                if !public(dst.ip()){continue}
                let key=(src,dst);
                if flows.get(&key).is_none_or(|tx|tx.tx.is_closed()) {
                    if datagrams.len()>=1024||flows.len()>=2048{plane.flow_limit.fetch_add(1,Relaxed);continue}
                    plane.udp_admitted.fetch_add(1,Relaxed);
                    let meter=flows::Meter::start(src,dst,"UDP",exit.protocol);
                    let (tx,worker)=relay(exit.clone(),src,dst,out.clone(),meter);
                    datagrams.spawn(worker);
                    flows.insert(key,tx);
                }
                if !flows[&key].queue(data){plane.udp_full.fetch_add(1,Relaxed);}
            }
            _=clean.tick()=>flows.retain(|_,tx| !tx.tx.is_closed()),
            Some(result)=datagrams.join_next()=>if !matches!(result,Ok(Ok(()))){plane.relay_errors.fetch_add(1,Relaxed);}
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
        let (dev, name, private) =
            tunnel::adapter_for::<D>(ip, true, a, p.mtu, i == 0 && p.keys.is_some()).await?;
        guards.extend(private);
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
            plans.get(i),
        ));
    }
    tokio::select! {
        r=control::serve(dir,p,opts,&link,name)=>r?,
        Some(r)=stacks.next()=>r?,

    }
    Ok(String::new())
}
