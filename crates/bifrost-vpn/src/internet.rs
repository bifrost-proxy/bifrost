//! One adapter, two independent data paths. WireGuard retries must not stall HY2.
mod dispatch;
mod local_tcp;
pub(crate) mod sync;
use super::*;
use bifrost_proxy::vpn_egress::{Client, Uplink};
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
    let g = p
        .gateway
        .clone()
        .ok_or_else(|| invalid("Missing gateway detour"))?;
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
    let hy = Client::new(
        server,
        g.name,
        g.password,
        g.ca,
        g.protocol,
        Uplink {
            index,
            bind: routes::pin_udp,
            tcp: |s, i, v| routes::bind(&socket2::SockRef::from(s), i, v),
        },
    );
    let (tx, rx) = mpsc::channel(64);
    let (back, mut replies) = mpsc::channel(64);
    let worker = hy.udp(SocketAddr::from((Ipv4Addr::LOCALHOST, p.port)), rx, back);
    tokio::pin!(worker);
    let mut data = vec![0; 65536];
    loop {
        tokio::select! {
            r=&mut worker=>return r,
            n=bridge.recv(&mut data)=>{let _=tx.try_send(data[..n?].to_vec());},
            reply=replies.recv()=>if let Some(b)=reply{bridge.send(&b).await?;}else{return Err(io::ErrorKind::BrokenPipe.into())}
        }
    }
}
struct Exit {
    plane: Arc<flows::Plane>,
    protocol: &'static str,
    gateway: Client,
    plan: Arc<policy::Plan>,
    snapshot: std::sync::RwLock<policy::Snapshot>,
    mode: String,
    has_private: bool,
    names: policy::dns::Cache,
    index: u32,
    policy: routes::Split,
}
impl Exit {
    async fn open(p: &mut profile::Profile, policy: routes::Split, mode: &str) -> io::Result<Self> {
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
        let hy = Client::new(
            server,
            g.name,
            g.password,
            g.ca,
            g.protocol,
            Uplink {
                index,
                bind: routes::pin_udp,
                tcp: |s, i, v| routes::bind(&socket2::SockRef::from(s), i, v),
            },
        );
        hy.ready()
            .await
            .map_err(|_| invalid("Gateway preflight failed before route installation"))?;
        Ok(Self {
            snapshot: std::sync::RwLock::new(p.plan.load(&hy).await?),
            plan: p.plan.clone(),
            has_private: p.keys.is_some(),
            names: Default::default(),
            mode: mode.into(),
            protocol,
            gateway: hy,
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
    let worker = exit.udp(dst, rx, back, &meter);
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
) -> io::Result<()> {
    use std::sync::atomic::Ordering::Relaxed;
    let plane = &*exit.plane;
    let (stack, runner, udp, tcp) = netstack_smoltcp::StackBuilder::default()
        .enable_tcp(true)
        .enable_udp(true)
        // The stack terminates TCP on the local adapter. Its send and receive
        // windows are each allocated twice (socket and application ring).
        // Keep the local leg bounded independently of the remote transport.
        .tcp_recv_buffer_size(64 * 1024)
        .tcp_send_buffer_size(64 * 1024)
        .mtu(MTU as usize)
        .build()?;
    let (mut feed, frames) = stack.split();
    // Keep the TCP engine independently runnable when the adapter or
    // protocol dispatch is busy. Dropping the set aborts it on reconnect.
    let mut engine = JoinSet::new();
    engine.spawn(runner.unwrap());
    let mut tcp = tcp.unwrap();
    let (mut udp_rx, udp_tx) = udp.unwrap().split();
    let (out, mut incoming) = mpsc::channel(256);
    let mut streams = JoinSet::new();
    let mut datagrams = JoinSet::new();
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
                if let Ok(slot) = private.try_reserve() {
                    slot.send(packet.to_vec());
                } else {
                    plane.private_full.fetch_add(1, Relaxed);
                }
            } else if matches!(packet[0] >> 4, 4 | 6) {
                feed.send(packet.to_vec()).await?;
            }
            tokio::task::consume_budget().await;
        }
    };
    let egress = frames.try_for_each(|packet| async move {
        let start = Instant::now();
        dev.write(&packet).await?;
        plane.written(start.elapsed());
        Ok(())
    });
    let replies = stream::poll_fn(|cx| incoming.poll_recv(cx))
        .map(Ok)
        .forward(udp_tx);
    tokio::pin!(ingress, egress, replies);
    let mut clean = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            Some(r)=engine.join_next()=>return r?,
            r=&mut ingress=>return r,
            r=&mut egress=>return r,
            r=&mut replies=>return r,
            Some((io,src,dst))=tcp.next()=>{
                if !public(dst.ip()){continue}
                if streams.len()<1024{
                    plane.tcp_admitted.fetch_add(1,Relaxed);
                    let exit=exit.clone();
                    let meter=flows::Meter::start(src,dst,"TCP",exit.protocol);
                    streams.spawn(async move{exit.tcp(local_tcp::LocalTcp(io),dst,&meter).await});
                }else{plane.flow_limit.fetch_add(1,Relaxed);}
            }
            Some((data,src,dst))=udp_rx.next()=>{
                if !public(dst.ip()){continue}
                let key=(src,dst);
                if flows.get(&key).is_none_or(|tx|tx.is_closed()) {
                    if datagrams.len()>=1024||flows.len()>=2048{plane.flow_limit.fetch_add(1,Relaxed);continue}
                    let (tx,rx)=mpsc::channel(32);
                    let meter=flows::Meter::start(src,dst,"UDP",exit.protocol);
                    datagrams.spawn(relay(exit.clone(),src,dst,rx,out.clone(),meter));
                    flows.insert(key,tx);
                }
                if flows[&key].try_send(data).is_err(){plane.udp_full.fetch_add(1,Relaxed);}
            }
            _=clean.tick()=>flows.retain(|_,tx| !tx.is_closed()),
            Some(result)=streams.join_next()=>if !matches!(result,Ok(Ok(()))){plane.relay_errors.fetch_add(1,Relaxed);},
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
    let s = exit.snapshot.read().unwrap();
    let decision = exit
        .plan
        .decide(
            &s,
            &policy::Target {
                name: domain,
                addr: dst,
                network,
                query: "",
            },
        )
        .unwrap_or(policy::Decision::Gateway);
    Ok(serde_json::json!({"rule_sets":s.len(),"route":format!("{decision:?}"),"dns":format!("{:?}",exit.plan.dns.select(&s,domain,"A"))}).to_string())
}
pub async fn connect(
    dir: &Path,
    mut p: profile::Profile,
    opts: &Options,
    mode: &str,
    direct: Vec<ipnet::IpNet>,
) -> io::Result<String> {
    let mut networks = direct;
    if mode == "smart" {
        networks.extend(&p.plan.exclude)
    }
    let exit =
        Arc::new(Exit::open(&mut p, routes::Split::new(mode == "smart", networks)?, mode).await?);
    let dev = tunnel::adapter_for(p.ip, true).await?;
    let name = dev.name()?;
    let _guard = routes::Routes::install(name.clone())?;
    let (tx, rx) = mpsc::channel(256);
    let link = Private {
        dev: &dev,
        rx: Mutex::new(rx),
    };
    tokio::select! {
        r=control::serve(dir,&p,opts,&link,&name)=>r?,
        r=forward(&dev,exit.clone(),tx)=>r?,
        _=exit.refresh()=>unreachable!(),
    }
    Ok(String::new())
}
