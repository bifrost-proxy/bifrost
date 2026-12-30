use super::*;
use std::net::Ipv6Addr;
async fn destination(r: &mut (impl tokio::io::AsyncRead + Unpin)) -> io::Result<Destination> {
    let host = match r.read_u8().await? {
        1 => Ipv4Addr::from(r.read_u32().await?).to_string(),
        4 => Ipv6Addr::from(r.read_u128().await?).to_string(),
        3 => {
            let mut buf = vec![0; r.read_u8().await?.into()];
            r.read_exact(&mut buf).await?;
            String::from_utf8(buf)
                .map_err(|_| invalid("Invalid SOCKS host"))?
                .to_ascii_lowercase()
        }
        _ => return Err(invalid("Invalid SOCKS address type")),
    };
    Ok(Destination {
        host,
        port: r.read_u16().await?,
    })
}
pub(super) async fn reply(s: &mut TcpStream, code: u8, bound: SocketAddr) -> io::Result<()> {
    let mut b = vec![5, code, 0];
    match bound.ip() {
        IpAddr::V4(a) => {
            b.push(1);
            b.extend(a.octets())
        }
        IpAddr::V6(a) => {
            b.push(4);
            b.extend(a.octets())
        }
    };
    b.extend(bound.port().to_be_bytes());
    s.write_all(&b).await
}
async fn greet(s: &mut TcpStream, listener: &Listener) -> io::Result<(u8, Destination)> {
    if s.read_u8().await? != 5 {
        return Err(invalid("Expected SOCKS5"));
    }
    let mut methods = vec![0; s.read_u8().await?.into()];
    s.read_exact(&mut methods).await?;
    let method = if listener.users.is_empty() { 0 } else { 2 };
    if !methods.contains(&method) {
        s.write_all(&[5, 255]).await?;
        return Err(invalid("SOCKS method unsupported"));
    }
    s.write_all(&[5, method]).await?;
    if method == 2 {
        let version = s.read_u8().await?;
        let mut user = vec![0; s.read_u8().await?.into()];
        s.read_exact(&mut user).await?;
        let mut password = vec![0; s.read_u8().await?.into()];
        s.read_exact(&mut password).await?;
        if version != 1 || !listener.authenticated(&user, &password) {
            s.write_all(&[1, 1]).await?;
            return Err(invalid("Proxy authentication failed"));
        }
        s.write_all(&[1, 0]).await?;
    }
    let mut h = [0; 3];
    s.read_exact(&mut h).await?;
    if h[0] != 5 || h[2] != 0 {
        return Err(invalid("Bad SOCKS request"));
    }
    Ok((h[1], destination(s).await?))
}
pub(super) async fn serve(mut s: TcpStream, src: SocketAddr, ctx: Arc<Inbound>) -> io::Result<()> {
    let (cmd, d) = timeout(Duration::from_secs(10), greet(&mut s, &ctx.listener)).await??;
    let local = s.local_addr()?;
    match cmd {
        1 => {
            let Ok(Ok(up)) = timeout(Duration::from_secs(15), d.connect(&ctx, src, "")).await
            else {
                return reply(&mut s, 4, local).await;
            };
            reply(&mut s, 0, local).await?;
            up.forward(s).await
        }
        3 => {
            let udp = UdpSocket::bind((local.ip(), 0)).await?;
            reply(&mut s, 0, udp.local_addr()?).await?;
            association(s, udp, src, d.port, ctx).await
        }
        _ => reply(&mut s, 7, local).await,
    }
}

async fn association(
    mut s: TcpStream,
    udp: UdpSocket,
    src: SocketAddr,
    port: u16,
    ctx: Arc<Inbound>,
) -> io::Result<()> {
    let mut buf = vec![0u8; 65536];
    let mut ctrl = [0];
    let mut peer = None;
    let mut flows = HashMap::<Vec<u8>, mpsc::Sender<Vec<u8>>>::new();
    let mut jobs = JoinSet::new();
    let (tx, mut replies) = mpsc::channel::<(Vec<u8>, Vec<u8>)>(32);
    loop {
        tokio::select! {
            _=s.read(&mut ctrl)=>return Ok(()),
            Some(_)=jobs.join_next()=>flows.retain(|_,v|!v.is_closed()),
            Some((mut h,b))=replies.recv()=>{
                h.extend(b);if h.len()<=65507{udp.send_to(&h,peer.unwrap()).await?;}
            }
            r=udp.recv_from(&mut buf)=>{
                let (n,source)=r?;
                if source.ip()!=src.ip()||(port!=0&&source.port()!=port)||peer.is_some_and(|a|source!=a)||!buf[..n].starts_with(&[0,0,0]){continue}
                let mut packet=&buf[3..n];
                let Ok(dest)=destination(&mut packet).await else{continue};
                peer=Some(source);
                let head=&buf[..n-packet.len()];
                if !flows.contains_key(head){
                    if flows.len()>=32{continue}
                    let (send,rx)=mpsc::channel(16);
                    flows.insert(head.to_vec(),send);
                    jobs.spawn(relay(ctx.clone(),source,dest,head.to_vec(),rx,tx.clone()));
                }
                let _=flows[head].try_send(packet.to_vec());
            }
        }
    }
}

pub(super) async fn relay(
    ctx: Arc<Inbound>,
    source: SocketAddr,
    dest: Destination,
    head: Vec<u8>,
    mut rx: mpsc::Receiver<Vec<u8>>,
    tx: mpsc::Sender<(Vec<u8>, Vec<u8>)>,
) -> io::Result<()> {
    let (dst, mut route, meter) = dest.route(&ctx, source, "udp", "").await?;
    ctx.exit.plane.udp_admitted.fetch_add(1, Relaxed);
    let _active_udp = ctx.exit.plane.enter_udp();
    let proto = route_protocol(&ctx.exit, &route);
    let _proto_active = crate::metrics::ProtocolMetrics::enter_active(&ctx.exit.plane, proto);
    let (send, mut requests) = mpsc::channel::<Vec<u8>>(16);
    let (back, mut replies) = mpsc::channel(16);
    let gateway = if route.path.is_empty() {
        None
    } else {
        match ctx.exit.plan.paths.client(&route).await {
            Ok(g) => Some(g),
            Err(err) => {
                ctx.exit
                    .plan
                    .paths
                    .record_connect_failure(&route, err.kind() == io::ErrorKind::TimedOut);
                ctx.exit.plane.relay_errors.fetch_add(1, Relaxed);
                ctx.exit.plane.protocols.record_error(proto);
                return Err(err);
            }
        }
    };
    let worker = async {
        if let Some(g) = gateway {
            return g
                .udp_target(
                    dst,
                    dst.ip().is_unspecified().then_some(dest.host.as_str()),
                    requests,
                    back,
                )
                .await;
        }
        let socket = UdpSocket::bind(if dst.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).await?;
        if !dst.ip().is_loopback() {
            routes::bind(
                &socket2::SockRef::from(&socket),
                ctx.exit.index,
                dst.is_ipv6(),
            )?
        }
        socket.connect(dst).await?;
        let mut b = vec![0; 65536];
        loop {
            tokio::select! {
                Some(data)=requests.recv()=>{socket.send(&data).await?;}
                n=socket.recv(&mut b)=>{if back.send(b[..n?].to_vec()).await.is_err(){return Ok(())}}
            }
        }
    };
    tokio::pin!(worker);
    loop {
        tokio::select! {
            r=&mut worker=>{record_local_outcome(&ctx.exit, &route, proto, r.is_ok()); return r;},
            _=route.interrupted()=>return Ok(()),
            _=tokio::time::sleep(Duration::from_secs(60))=>return Ok(()),
            Some(b)=rx.recv()=>{meter.count(b.len(),0);let _=send.try_send(b);}
            Some(b)=replies.recv()=>{meter.count(0,b.len());let _=tx.try_send((head.clone(),b));}
        }
    }
}
