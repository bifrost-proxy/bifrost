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
use futures_util::{stream, SinkExt, StreamExt};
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
    async fn read_batch(
        &self,
        _scratch: &mut crate::tunnel::tun_io::TunReadScratch,
        out: &mut Vec<Vec<u8>>,
        _pool: &crate::tunnel::pool::BufPool,
    ) -> io::Result<usize> {
        let mut rx = self.rx.lock().await;
        let n = rx.recv_many(out, crate::tunnel::tun_io::TUN_BATCH).await;
        if n == 0 {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(n)
    }
    async fn write_batch(
        &self,
        scratch: &mut crate::tunnel::tun_io::TunWriteScratch,
        batch: &mut [Vec<u8>],
    ) -> io::Result<usize> {
        self.dev.write_batch(scratch, batch).await
    }
    async fn read_slab(
        &self,
        bufs: &mut [[u8; crate::tunnel::tun_io::SLOT_CAP]],
        lens: &mut [usize],
    ) -> io::Result<usize> {
        Ok(crate::tunnel::tun_io::drain_channel_slab(&mut *self.rx.lock().await, bufs, lens).await)
    }
    async fn write_slab(
        &self,
        bufs: &[[u8; crate::tunnel::tun_io::SLOT_CAP]],
        lens: &[usize],
        order: &[usize],
    ) -> io::Result<usize> {
        self.dev.write_slab(bufs, lens, order).await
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
const UDP_MAX_TASKS: usize = 1024;
const UDP_MAX_FLOWS: usize = 2048;
const UDP_BULK_TASK_CAP: usize = 896;
const UDP_BULK_FLOW_CAP: usize = 1792;
const UDP_INTERACTIVE_MAX_BYTES: usize = 256;

#[inline]
pub(super) fn is_priority_udp(src: SocketAddr, dst: SocketAddr, len: usize) -> bool {
    matches!(src.port(), 53 | 853)
        || matches!(dst.port(), 53 | 853)
        || len <= UDP_INTERACTIVE_MAX_BYTES
}

#[inline]
pub(super) fn admit_udp(active_tasks: usize, active_flows: usize, priority: bool) -> bool {
    if priority {
        active_tasks < UDP_MAX_TASKS && active_flows < UDP_MAX_FLOWS
    } else {
        active_tasks < UDP_BULK_TASK_CAP && active_flows < UDP_BULK_FLOW_CAP
    }
}

fn merge_udp_replies(
    mut prio: mpsc::Receiver<Datagram>,
    mut bulk: mpsc::Receiver<Datagram>,
) -> impl futures_util::Stream<Item = Datagram> {
    stream::poll_fn(move |cx| {
        if let std::task::Poll::Ready(Some(item)) = prio.poll_recv(cx) {
            return std::task::Poll::Ready(Some(item));
        }
        bulk.poll_recv(cx)
    })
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
    let (prio_out, prio_incoming) = mpsc::channel(256);
    let (bulk_out, bulk_incoming) = mpsc::channel(512);

    let mut datagrams = JoinSet::new();
    let mut flows = HashMap::<(SocketAddr, SocketAddr), DatagramTx>::new();
    let rx_pool = crate::tunnel::pool::BufPool::default();
    let tx_pool = crate::tunnel::pool::BufPool::default();
    // Never await a channel write inside the dispatch branches. The same
    // task drives the consumers that free its capacity. Keep each pump pinned
    // so other ready branches cannot cancel an in-flight frame.
    let ingress = async {
        let mut streams = local_tcp::Pool::new(mtu);
        let mut scratch = crate::tunnel::tun_io::TunReadScratch::default();
        let mut batch = Vec::with_capacity(crate::tunnel::tun_io::TUN_BATCH);
        loop {
            batch.clear();
            let count = if let Some(stack) = system.as_mut() {
                tokio::select! {
                    n = dev.read_batch(&mut scratch, &mut batch, &rx_pool) => n?,
                    accepted = stack.listener.accept() => { stack.accept(accepted?, &exit); continue },
                }
            } else {
                dev.read_batch(&mut scratch, &mut batch, &rx_pool).await?
            };
            if count == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let mut rx_pkts = 0u64;
            let mut rx_bytes = 0u64;
            for pkt in batch.drain(..) {
                let packet = pkt.as_slice();
                if packet.is_empty() {
                    rx_pool.put(pkt);
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                rx_pkts += 1;
                rx_bytes += packet.len() as u64;
                if packet[0] >> 4 == 6 && adapter.is_some_and(|a| a.strict && a.v6.is_none()) {
                    rx_pool.put(pkt);
                    continue;
                }
                if packet[0] >> 4 == 4 && packet.get(16..19) == Some(&[10, 77, 0]) {
                    if let Ok(slot) = private.try_reserve() {
                        slot.send(pkt);
                    } else {
                        rx_pool.put(pkt);
                        plane.private_full.fetch_add(1, Relaxed);
                    }
                } else if let Some((src, dst, syn)) =
                    bifrost_proxy::vpn_egress::client_tuple(packet)
                {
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
                    rx_pool.put(pkt);
                } else if matches!(packet[0] >> 4, 4 | 6) {
                    feed.send(pkt).await?;
                } else {
                    rx_pool.put(pkt);
                }
            }
            plane.read_tun_batch(rx_pkts, rx_bytes);
            tokio::task::consume_budget().await;
        }
    };
    let recycle = &recycle;
    let tx_pool_ref = &tx_pool;
    let egress = async move {
        let mut chunks = frames.ready_chunks(crate::tunnel::tun_io::TUN_BATCH);
        let mut scratch = crate::tunnel::tun_io::TunWriteScratch;
        let mut write_batch = Vec::with_capacity(crate::tunnel::tun_io::TUN_BATCH);
        while let Some(chunk) = chunks.next().await {
            write_batch.clear();
            let mut tx_bytes = 0u64;
            for item in chunk {
                let packet = item?;
                tx_bytes += packet.len() as u64;
                if native && packet.capacity() <= 2 * mtu as usize {
                    let mut buf = tx_pool_ref.take();
                    buf.extend_from_slice(&packet);
                    write_batch.push(buf);
                    let _ = recycle.try_send(packet);
                } else {
                    write_batch.push(packet);
                }
            }
            if !write_batch.is_empty() {
                let start = Instant::now();
                let written = dev.write_batch(&mut scratch, &mut write_batch).await?;
                plane.written_batch(written as u64, tx_bytes, start.elapsed());
                tx_pool_ref.put_batch(&mut write_batch);
            }
        }
        Ok::<(), io::Error>(())
    };
    let replies = merge_udp_replies(prio_incoming, bulk_incoming)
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
                let priority = is_priority_udp(src, dst, data.len());
                if flows.get(&key).is_none_or(|tx|tx.tx.is_closed()) {
                    if !admit_udp(datagrams.len(), flows.len(), priority) {
                        plane.flow_limit.fetch_add(1, Relaxed);
                        continue;
                    }
                    plane.udp_admitted.fetch_add(1, Relaxed);
                    let meter=flows::Meter::start(src,dst,"UDP",exit.protocol);
                    let reply_tx = if priority { prio_out.clone() } else { bulk_out.clone() };
                    let (tx,worker)=relay(exit.clone(),src,dst,reply_tx,meter);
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
    let (tx, rx) = mpsc::channel(1024);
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

#[cfg(test)]
mod udp_priority_tests {
    use super::*;

    #[test]
    fn udp_priority_classifies_dns_and_small_interactive_packets() {
        let client: SocketAddr = "198.18.0.1:45000".parse().unwrap();
        let dns: SocketAddr = "192.0.2.1:53".parse().unwrap();
        let dot: SocketAddr = "192.0.2.1:853".parse().unwrap();
        let game: SocketAddr = "192.0.2.1:47805".parse().unwrap();
        assert!(is_priority_udp(client, dns, 1200));
        assert!(is_priority_udp(dns, client, 1200));
        assert!(is_priority_udp(client, dot, 1200));
        assert!(is_priority_udp(client, game, 64));
        assert!(is_priority_udp(client, game, UDP_INTERACTIVE_MAX_BYTES));
        assert!(!is_priority_udp(
            client,
            game,
            UDP_INTERACTIVE_MAX_BYTES + 1
        ));
    }

    #[test]
    fn udp_admission_reserves_headroom_for_dns_and_interactive_under_overload() {
        assert!(admit_udp(
            UDP_BULK_TASK_CAP - 1,
            UDP_BULK_FLOW_CAP - 1,
            false
        ));
        assert!(!admit_udp(UDP_BULK_TASK_CAP, 100, false));
        assert!(!admit_udp(100, UDP_BULK_FLOW_CAP, false));
        // Priority traffic (DNS / small interactive) is still admitted in the reserved band.
        assert!(admit_udp(UDP_BULK_TASK_CAP, UDP_BULK_FLOW_CAP, true));
        assert!(admit_udp(UDP_MAX_TASKS - 1, UDP_MAX_FLOWS - 1, true));
        assert!(!admit_udp(UDP_MAX_TASKS, 100, true));
        assert!(!admit_udp(100, UDP_MAX_FLOWS, true));
    }

    struct DummyLink {
        writes: std::sync::Mutex<Vec<Vec<u8>>>,
    }
    impl Link for DummyLink {
        async fn read(&self, _: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
        async fn write(&self, buf: &[u8]) -> io::Result<()> {
            self.writes.lock().unwrap().push(buf.to_vec());
            Ok(())
        }
    }

    #[tokio::test]
    async fn private_link_batches_reads_writes_and_reports_broken_pipe() {
        let dev = DummyLink {
            writes: std::sync::Mutex::new(Vec::new()),
        };
        let (tx, rx) = mpsc::channel(8);
        let priv_link = Private {
            dev: &dev,
            rx: Mutex::new(rx),
        };
        tx.send(vec![1, 2, 3]).await.unwrap();
        tx.send(vec![4, 5]).await.unwrap();
        let mut rscratch = crate::tunnel::tun_io::TunReadScratch::default();
        let pool = crate::tunnel::pool::BufPool::default();
        let mut out = Vec::new();
        assert_eq!(
            priv_link
                .read_batch(&mut rscratch, &mut out, &pool)
                .await
                .unwrap(),
            2
        );
        assert_eq!(out, vec![vec![1, 2, 3], vec![4, 5]]);
        tx.send(vec![9, 8]).await.unwrap();
        let mut rslab = [[0u8; crate::tunnel::tun_io::SLOT_CAP]; 2];
        let mut rlens = [0usize; 2];
        assert_eq!(
            priv_link.read_slab(&mut rslab, &mut rlens).await.unwrap(),
            1
        );
        assert_eq!(&rslab[0][..rlens[0]], &[9, 8]);
        assert_eq!(priv_link.write_slab(&rslab, &rlens, &[0]).await.unwrap(), 1);
        drop(tx);
        assert_eq!(
            priv_link
                .read_batch(&mut rscratch, &mut out, &pool)
                .await
                .unwrap_err()
                .kind(),
            io::ErrorKind::BrokenPipe
        );

        let mut wscratch = crate::tunnel::tun_io::TunWriteScratch;
        let mut batch = vec![b"reply".to_vec()];
        assert_eq!(
            priv_link
                .write_batch(&mut wscratch, &mut batch)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            *dev.writes.lock().unwrap(),
            vec![vec![9, 8], b"reply".to_vec()]
        );
    }

    #[tokio::test]
    async fn priority_udp_replies_preempt_bulk_replies() {
        let (prio_tx, prio_rx) = mpsc::channel(4);
        let (bulk_tx, bulk_rx) = mpsc::channel(4);
        let a: SocketAddr = "192.0.2.1:53".parse().unwrap();
        let b: SocketAddr = "198.18.0.1:40000".parse().unwrap();
        bulk_tx.send((b"bulk".to_vec(), a, b)).await.unwrap();
        prio_tx.send((b"dns".to_vec(), a, b)).await.unwrap();
        drop(prio_tx);
        drop(bulk_tx);
        let mut merged = merge_udp_replies(prio_rx, bulk_rx);
        assert_eq!(merged.next().await.unwrap().0, b"dns");
        assert_eq!(merged.next().await.unwrap().0, b"bulk");
        assert!(merged.next().await.is_none());
    }
}
