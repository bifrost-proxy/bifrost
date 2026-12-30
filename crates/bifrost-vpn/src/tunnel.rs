pub(crate) mod batch_udp;
mod opens;
mod peers;
mod pipeline;
pub(crate) mod pool;
pub(crate) mod tun_io;
use super::*;
use crate::{
    directory::{Directory, Service},
    profile::Profile,
};
use boringtun::noise::Tunn;
pub(crate) use peers::pin_members;
use std::{
    collections::{BTreeSet, HashMap},
    net::IpAddr,
};
use tokio::{
    net::{lookup_host, UdpSocket},
    time::{sleep, timeout},
};

/// OS boundary for provisioning and verifying a TUN. The packet path only
/// needs Link. Route ownership stays with the caller until all stacks stop.
pub(crate) trait Device: Link + Sized {
    const CHANGE_ROUTE: fn(&str, &str, bool) -> io::Result<()> = routes::change;
    const SOURCE: fn(Ipv4Addr) -> Option<Ipv4Addr> = source_for;
    fn check_private(ip: Ipv4Addr) -> io::Result<()> {
        ensure_free(
            ip,
            getifaddrs::getifaddrs()?
                .filter_map(|i| Some((i.address.ip_addr()?, i.address.netmask()))),
        )
    }
    fn create(builder: tun_rs::DeviceBuilder) -> io::Result<Self>;
    fn create_with_offload(
        mut make: impl FnMut(bool) -> tun_rs::DeviceBuilder,
    ) -> io::Result<Self> {
        Self::create(make(false))
    }
    fn add_private(&self, ip: Ipv4Addr) -> io::Result<()>;
    fn inspect(&self) -> io::Result<(String, u16, Vec<IpAddr>)>;
}
impl Device for tun_rs::AsyncDevice {
    fn create(builder: tun_rs::DeviceBuilder) -> io::Result<Self> {
        open(builder)
    }
    fn create_with_offload(
        mut make: impl FnMut(bool) -> tun_rs::DeviceBuilder,
    ) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            tun_io::build_linux_device(|| make(false))
        }
        #[cfg(not(target_os = "linux"))]
        {
            open(make(false))
        }
    }
    fn add_private(&self, ip: Ipv4Addr) -> io::Result<()> {
        self.add_address_v4(ip, 24)
    }
    fn inspect(&self) -> io::Result<(String, u16, Vec<IpAddr>)> {
        Ok((self.name()?, self.mtu()?, self.addresses()?))
    }
}

/// Own the optional on-link route until the session ends. No resolver writes.
pub async fn adapter(
    ip: Ipv4Addr,
    mtu: u16,
) -> io::Result<(tun_rs::AsyncDevice, String, Option<routes::Routes>)> {
    adapter_for(ip, false, None, mtu, true).await
}
// Darwin requires an address of the same family for -interface routes.
// Keep this address out of the packet policy so missing-family traffic still drops.
fn interface_v6(a: &policy::adapters::Adapter, darwin: bool) -> Option<ipnet::Ipv6Net> {
    a.v6.or_else(|| {
        (darwin && a.strict).then(|| std::net::Ipv6Addr::new(0xfd77, 0xbf, 0, 0, 0, 0, 0, 2).into())
    })
}

pub async fn adapter_for<D: Device>(
    ip: Ipv4Addr,
    public: bool,
    plan: Option<&policy::adapters::Adapter>,
    default_mtu: u16,
    private: bool,
) -> io::Result<(D, String, Option<routes::Routes>)> {
    let separate = private && !in_net(ip);
    if private {
        D::check_private(ip)?;
    }
    let mtu = plan.map_or(default_mtu, |a| a.mtu);
    let v6 = plan.and_then(|a| interface_v6(a, cfg!(target_os = "macos")));
    if let Some(name) = plan.and_then(|a| a.name.as_ref()) {
        if getifaddrs::getifaddrs()?.any(|i| i.name == *name) {
            return Err(invalid("TUN interface already exists"));
        }
    }
    let dev = D::create_with_offload(|_| {
        let mut builder = tun_rs::DeviceBuilder::new().mtu(mtu);
        if let Some(a) = plan {
            if let Some(name) = &a.name {
                builder = builder.name(name);
            }
            builder = builder.ipv4(a.v4.addr(), a.v4.prefix_len(), None);
            if let Some(ip6) = v6 {
                builder = builder.ipv6(ip6.addr(), ip6.prefix_len());
            }
        } else {
            builder = builder.ipv4(
                ip,
                if separate {
                    32
                } else if private {
                    24
                } else {
                    30
                },
                None,
            );
            if public {
                builder = builder.ipv6("fd77:bf::2", 128);
            }
        }
        builder
    })?;
    if plan.is_some() && private {
        dev.add_private(ip)?;
    }
    let mut route = None;
    for _ in 0..30 {
        let (name, actual_mtu, actual) = dev.inspect()?;
        if plan
            .and_then(|p| p.name.as_ref())
            .is_some_and(|n| *n != name)
        {
            return Err(invalid("System did not honor requested TUN interface name"));
        }
        if actual_mtu == mtu
            && actual.contains(&ip.into())
            && plan.is_none_or(|a| {
                actual.contains(&a.v4.addr().into())
                    && v6.is_none_or(|v| actual.contains(&v.addr().into()))
            })
        {
            if separate && route.is_none() {
                route = Some(routes::Routes::with(
                    name.clone(),
                    vec!["10.77.0.0/24".into()],
                    D::CHANGE_ROUTE,
                )?);
            }
            if !private || route_ready(ip, D::SOURCE) {
                return Ok((dev, name, route));
            }
        }
        sleep(Duration::from_millis(200)).await;
    }
    Err(invalid(
        "Cannot verify TUN addresses, private routes and MTU",
    ))
}

fn ensure_free(
    ip: Ipv4Addr,
    addresses: impl Iterator<Item = (IpAddr, Option<IpAddr>)>,
) -> io::Result<()> {
    for (addr, mask) in addresses {
        let IpAddr::V4(addr) = addr else { continue };
        if in_net(addr) {
            return Err(invalid(
                "Another interface already owns an address in 10.77.0.0/24",
            ));
        }
        if !in_net(ip)
            && (ip == addr
                || matches!(mask,Some(IpAddr::V4(mask)) if !mask.is_unspecified() && (ip & mask) == (addr & mask)))
        {
            return Err(invalid("WireGuard source overlaps an existing interface"));
        }
    }
    Ok(())
}
fn open(builder: tun_rs::DeviceBuilder) -> io::Result<tun_rs::AsyncDevice> {
    #[cfg(embedded_wintun)]
    let driver = tempfile::Builder::new()
        .prefix("bifrost-driver-")
        .tempdir()?;
    #[cfg(target_os = "windows")]
    let builder = {
        #[cfg(embedded_wintun)]
        let dll = {
            let dll = driver.path().join("wintun.dll");
            std::fs::write(
                &dll,
                include_bytes!(concat!(env!("OUT_DIR"), "/wintun.dll")),
            )?;
            dll
        };
        #[cfg(not(embedded_wintun))]
        let dll = std::env::current_exe()?.with_file_name("wintun.dll");
        if !dll.is_file() {
            return Err(invalid("Install the signed Wintun DLL beside bifrost.exe"));
        }
        builder.wintun_file(
            dll.to_str()
                .ok_or_else(|| invalid("Invalid Wintun path"))?
                .to_owned(),
        )
    };
    builder.build_async()
}
fn route_ready(ip: Ipv4Addr, source: impl Fn(Ipv4Addr) -> Option<Ipv4Addr>) -> bool {
    let sample = if ip.octets()[3] == 254 { 253 } else { 254 };
    source(DNS) == Some(ip) && source(Ipv4Addr::new(10, 77, 0, sample)) == Some(ip)
}

pub(super) fn source_for(ip: Ipv4Addr) -> Option<Ipv4Addr> {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect((ip, 53)).ok()?;
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(a) => Some(a),
        _ => None,
    }
}

pub(crate) trait Link {
    const PROBE: bool = false;
    async fn read(&self, buf: &mut [u8]) -> io::Result<usize>;
    async fn write(&self, buf: &[u8]) -> io::Result<()>;

    async fn read_batch(
        &self,
        scratch: &mut tun_io::TunReadScratch,
        out: &mut Vec<Vec<u8>>,
        pool: &pool::BufPool,
    ) -> io::Result<usize> {
        let n = self.read(&mut scratch.single).await?;
        if n == 0 {
            return Ok(0);
        }
        let mut pkt = pool.take();
        pkt.extend_from_slice(&scratch.single[..n]);
        out.push(pkt);
        Ok(1)
    }

    async fn write_batch(
        &self,
        _scratch: &mut tun_io::TunWriteScratch,
        batch: &mut [Vec<u8>],
    ) -> io::Result<usize> {
        for pkt in batch.iter() {
            if !pkt.is_empty() {
                self.write(pkt).await?;
            }
        }
        Ok(batch.len())
    }

    async fn read_slab(
        &self,
        bufs: &mut [[u8; tun_io::SLOT_CAP]],
        lens: &mut [usize],
    ) -> io::Result<usize> {
        let n = self.read(&mut bufs[0]).await?;
        if n == 0 {
            return Ok(0);
        }
        lens[0] = n;
        Ok(1)
    }

    async fn write_slab(
        &self,
        bufs: &[[u8; tun_io::SLOT_CAP]],
        lens: &[usize],
        order: &[usize],
    ) -> io::Result<usize> {
        let mut written = 0usize;
        for &idx in order {
            let len = lens[idx];
            if len != 0 {
                self.write(&bufs[idx][..len]).await?;
                written += 1;
            }
        }
        Ok(written)
    }
}
impl Link for tun_rs::AsyncDevice {
    async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
        self.recv(buf).await
    }
    async fn write(&self, buf: &[u8]) -> io::Result<()> {
        if self.send(buf).await? != buf.len() {
            return Err(io::ErrorKind::WriteZero.into());
        }
        Ok(())
    }
    async fn read_batch(
        &self,
        scratch: &mut tun_io::TunReadScratch,
        out: &mut Vec<Vec<u8>>,
        pool: &pool::BufPool,
    ) -> io::Result<usize> {
        tun_io::read_batch_device(self, scratch, out, pool).await
    }
    async fn write_batch(
        &self,
        scratch: &mut tun_io::TunWriteScratch,
        batch: &mut [Vec<u8>],
    ) -> io::Result<usize> {
        tun_io::write_batch_device(self, scratch, batch).await
    }
    async fn read_slab(
        &self,
        bufs: &mut [[u8; tun_io::SLOT_CAP]],
        lens: &mut [usize],
    ) -> io::Result<usize> {
        tun_io::read_slab_device(self, bufs, lens).await
    }
    async fn write_slab(
        &self,
        bufs: &[[u8; tun_io::SLOT_CAP]],
        lens: &[usize],
        order: &[usize],
    ) -> io::Result<usize> {
        tun_io::write_slab_device(self, bufs, lens, order).await
    }
}
pub struct Probe;
impl Link for Probe {
    const PROBE: bool = true;
    async fn read(&self, _: &mut [u8]) -> io::Result<usize> {
        std::future::pending().await
    }
    async fn write(&self, _: &[u8]) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Serialize, Clone)]
pub struct Status {
    #[serde(serialize_with = "flows::Plane::serialize")]
    data_plane: std::sync::Arc<flows::Plane>,
    profile_sync: crate::internet::sync::Status,
    pub state: &'static str,
    ip: Ipv4Addr,
    interface: String,
    pub reconnects: u64,
    handshake_age_seconds: Option<u64>,
    tx_bytes: usize,
    rx_bytes: usize,
    private_dns: bool,
    pub(super) services: BTreeSet<Service>,
    peers: BTreeSet<Ipv4Addr>,
    pub(super) full_access: BTreeSet<Ipv4Addr>,
    resolved: BTreeSet<Ipv4Addr>,
}
impl Status {
    pub(crate) fn plane(&self) -> &std::sync::Arc<flows::Plane> {
        &self.data_plane
    }
    pub fn new(p: &Profile, interface: &str) -> Self {
        Self {
            data_plane: p.plane.clone(),
            profile_sync: p.sync_status.clone(),
            state: "connecting",
            ip: p.ip,
            interface: interface.into(),
            reconnects: 0,
            handshake_age_seconds: None,
            tx_bytes: 0,
            rx_bytes: 0,
            private_dns: false,
            services: BTreeSet::new(),
            peers: BTreeSet::new(),
            full_access: BTreeSet::new(),
            resolved: BTreeSet::new(),
        }
    }
    pub(super) fn update(&mut self, t: &Tunn, dir: &Directory, seen: &HashMap<Ipv4Addr, Instant>) {
        let (age, tx, rx, _, _) = t.stats();
        self.handshake_age_seconds = age.map(|a| a.as_secs());
        self.state = if age.is_some() {
            "connected"
        } else {
            "connecting"
        };
        self.tx_bytes = tx;
        self.rx_bytes = rx;
        self.private_dns = dir.responded;
        self.services = dir.services.clone();
        self.resolved = dir.resolved.clone();
        self.peers = seen
            .keys()
            .copied()
            .chain(self.services.iter().map(|s| s.ip))
            .chain(self.resolved.iter().copied())
            .filter(|ip| *ip != self.ip)
            .collect();
        self.full_access.clear();
        if dir.peers.current(Instant::now()) {
            self.full_access.clone_from(&dir.peers.full);
            self.peers
                .extend(dir.peers.full.iter().chain(&dir.peers.scoped));
        }
    }
}

// Leave room for one gateway burst while the TUN writer is descheduled.
// The OS may clamp or reject SO_RCVBUF/SO_SNDBUF. Keep the existing socket usable.
const WIREGUARD_RECV_BYTES: usize = 4 * 1024 * 1024;

fn buffer_wireguard_bursts(socket: &UdpSocket) {
    let sock = socket2::SockRef::from(socket);
    if sock
        .recv_buffer_size()
        .is_ok_and(|size| size < WIREGUARD_RECV_BYTES)
    {
        let _ = sock.set_recv_buffer_size(WIREGUARD_RECV_BYTES);
        #[cfg(target_os = "linux")]
        bifrost_proxy::vpn_egress::receive_headroom(socket, WIREGUARD_RECV_BYTES);
    }
    if sock
        .send_buffer_size()
        .is_ok_and(|size| size < WIREGUARD_RECV_BYTES)
    {
        let _ = sock.set_send_buffer_size(WIREGUARD_RECV_BYTES);
    }
}

async fn udp(p: &Profile, retry: u64, index: usize) -> io::Result<UdpSocket> {
    let (host, port, uplink) = match index {
        0 => (&p.host, p.port, p.uplink),
        i => {
            let m = &p.peers.members[i - 1];
            (&m.host, m.port, m.uplink)
        }
    };
    let addrs: Vec<_> = timeout(Duration::from_secs(8), lookup_host((host.as_str(), port)))
        .await??
        .filter(|s| profile::valid_gateway(s.ip()) && s.ip().to_canonical() != p.ip)
        .collect();
    let target = addrs
        .get(retry as usize % addrs.len().max(1))
        .ok_or_else(|| invalid("No valid direct gateway address"))?;
    let bind = if target.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(bind).await?;
    buffer_wireguard_bursts(&socket);
    if let Some(index) = uplink {
        crate::routes::bind(&socket2::SockRef::from(&socket), index, target.is_ipv6())?;
    }
    socket.connect(target).await?;
    Ok(socket)
}
pub(super) fn inactive() -> io::Error {
    io::Error::new(
        io::ErrorKind::TimedOut,
        "No recent authenticated WireGuard response",
    )
}

pub async fn session<L: Link>(
    p: &Profile,
    options: &Options,
    dev: &L,
    tx: &watch::Sender<Status>,
    retry: u64,
) -> io::Result<()> {
    p.private_ready
        .store(false, std::sync::atomic::Ordering::Release);
    if p.keys.is_none() {
        if L::PROBE {
            return Err(invalid("Probe requires a WireGuard endpoint"));
        }
        tx.send_modify(|s| s.state = "connected");
        return std::future::pending().await;
    }
    if p.detour {
        let client = UdpSocket::bind("127.0.0.1:0").await?;
        let bridge = UdpSocket::bind("127.0.0.1:0").await?;
        client.connect(bridge.local_addr()?).await?;
        bridge.connect(client.local_addr()?).await?;
        return tokio::select! {
            r=exchange(p,options,dev,tx,client,0)=>r,
            r=Box::pin(crate::internet::detour(p,bridge))=>r
        };
    }
    if !p.peers.members.is_empty() && !L::PROBE {
        return peers::run(p, options, dev, tx, retry).await;
    }
    exchange(p, options, dev, tx, udp(p, retry, 0).await?, 0).await
}
async fn exchange<L: Link>(
    p: &Profile,
    options: &Options,
    dev: &L,
    tx: &watch::Sender<Status>,
    socket: UdpSocket,
    index: usize,
) -> io::Result<()> {
    pipeline::exchange(p, options, dev, tx, socket, index).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn wireguard_burst_buffer_respects_socket_limits() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let sock = socket2::SockRef::from(&socket);
        sock.set_recv_buffer_size(8192).unwrap();
        let before = sock.recv_buffer_size().unwrap();
        buffer_wireguard_bursts(&socket);
        let after = sock.recv_buffer_size().unwrap();
        assert!(after >= before);
        // Compare against the same kernel's effective cap, including Linux doubling.
        let reference = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let size = socket2::SockRef::from(&reference);
        if size.set_recv_buffer_size(WIREGUARD_RECV_BYTES).is_ok() {
            #[cfg(target_os = "linux")]
            bifrost_proxy::vpn_egress::receive_headroom(&reference, WIREGUARD_RECV_BYTES);
            assert_eq!(after, size.recv_buffer_size().unwrap());
        }
        buffer_wireguard_bursts(&socket);
        assert_eq!(sock.recv_buffer_size().unwrap(), after);
    }

    #[tokio::test]
    async fn preflight_and_route_validation() {
        let ip = Ipv4Addr::new(10, 77, 0, 254);
        let other = Ipv4Addr::new(10, 88, 0, 3);
        let nic = Ipv4Addr::new(10, 88, 0, 200);
        let mask = Ipv4Addr::new(255, 255, 255, 0);
        ensure_free(
            other,
            [
                (Ipv4Addr::LOCALHOST.into(), None),
                (std::net::Ipv6Addr::LOCALHOST.into(), None),
            ]
            .into_iter(),
        )
        .unwrap();
        assert!(ensure_free(ip, [(ip.into(), None)].into_iter()).is_err());
        assert!(ensure_free(other, [(other.into(), None)].into_iter()).is_err());
        assert!(ensure_free(other, [(nic.into(), Some(mask.into()))].into_iter()).is_err());
        ensure_free(ip, [(nic.into(), Some(mask.into()))].into_iter()).unwrap();
        assert_eq!(source_for(Ipv4Addr::LOCALHOST), Some(Ipv4Addr::LOCALHOST));
        assert!(route_ready(ip, |a| {
            assert_ne!(a, ip);
            Some(ip)
        }));
        assert!(!route_ready(DNS, |_| None));
        assert!(!route_ready(ip, |a| (a == DNS).then_some(ip)));
        assert_eq!(inactive().kind(), io::ErrorKind::TimedOut);
        Probe.write(&[]).await.unwrap();
        let mut scratch = tun_io::TunWriteScratch;
        assert_eq!(Probe.write_batch(&mut scratch, &mut []).await.unwrap(), 0);
    }
}

#[cfg(test)]
mod adapter_tests;
