use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::read::GzDecoder;
use serde::Deserialize;
use std::{
    fs,
    io::{Read, Write},
    net::IpAddr,
};

const LIMIT: usize = 1024 * 1024;

#[derive(Deserialize)]
struct Envelope {
    #[serde(default)]
    endpoints: Vec<Endpoint>,
    #[serde(default)]
    outbounds: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Endpoint {
    // Both managed exports use our native TUN. This sing-box backend
    // selector never grants inbound access or changes private ACLs.
    #[serde(default, rename = "system")]
    _system: bool,
    mtu: Option<u16>,
    #[serde(rename = "type")]
    kind: String,
    tag: String,
    address: Vec<String>,
    private_key: String,
    peers: Vec<Peer>,
    detour: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Peer {
    persistent_keepalive_interval: Option<u16>,
    address: String,
    port: u16,
    public_key: String,
    allowed_ips: Vec<String>,
    pre_shared_key: Option<String>,
}

#[derive(Clone)]
pub(crate) struct Member {
    pub host: String,
    pub port: u16,
    pub public: boringtun::x25519::PublicKey,
    pub psk: Option<[u8; 32]>,
    pub keepalive: Option<u16>,
    pub uplink: Option<u32>,
}
#[derive(Default, Clone)]
pub(crate) struct Peers {
    pub wide: bool,
    pub members: Vec<Member>,
    pub prefixes: Vec<(ipnet::Ipv4Net, usize)>,
}
impl Peers {
    fn parse(peers: Vec<Peer>, ip: Ipv4Addr, detour: bool) -> io::Result<(Self, Peer)> {
        let mut it = peers.into_iter();
        let peer = it.next().ok_or_else(bad)?;
        let wide = peer.allowed_ips == ["0.0.0.0/0"];
        if (!wide && peer.allowed_ips != ["10.77.0.0/24"])
            || (detour && (wide || it.len() > 0))
            || it.len() > 15
        {
            return Err(bad());
        }
        let mut result = Self {
            wide,
            ..Default::default()
        };
        let mut keys = std::collections::HashSet::from([key(&peer.public_key)?]);
        for p in it {
            let public = key(&p.public_key)?;
            if !keys.insert(public)
                || p.port == 0
                || !valid_host(&p.address)
                || p.allowed_ips.is_empty()
            {
                return Err(bad());
            }
            for cidr in p.allowed_ips {
                let net = cidr.parse::<ipnet::Ipv4Net>().map_err(|_| bad())?;
                if net != net.trunc()
                    || !net.network().is_private()
                    || !net.broadcast().is_private()
                    || net.contains(&ip)
                    || net.contains(&DNS)
                    || in_net(net.network())
                    || result.prefixes.len() >= 128
                    || result.prefixes.iter().any(|(n, _)| *n == net)
                {
                    return Err(bad());
                }
                result.prefixes.push((net, result.members.len() + 1));
            }
            result.members.push(Member {
                host: p.address,
                port: p.port,
                public: public.into(),
                psk: p.pre_shared_key.as_deref().map(key).transpose()?,
                keepalive: p
                    .persistent_keepalive_interval
                    .or(Some(25))
                    .filter(|v| *v != 0),
                uplink: None,
            });
        }
        result
            .prefixes
            .sort_by_key(|(n, _)| std::cmp::Reverse(n.prefix_len()));
        Ok((result, peer))
    }
    pub fn validate_mode(&self, mode: &str) -> io::Result<()> {
        if self.wide && mode != "global" {
            return Err(invalid("WireGuard 0.0.0.0/0 requires explicit global mode"));
        }
        if !self.wide && !self.members.is_empty() && mode != "private" {
            return Err(invalid("Additional WireGuard subnets require private mode"));
        }
        Ok(())
    }
    pub fn owner(&self, addr: Ipv4Addr) -> Option<usize> {
        if in_net(addr) {
            return (device(addr) || addr == DNS).then_some(0);
        }
        if let Some((_, index)) = self.prefixes.iter().find(|(n, _)| n.contains(&addr)) {
            return Some(*index);
        }
        (self.wide
            && !addr.is_loopback()
            && !addr.is_multicast()
            && !addr.is_broadcast()
            && !addr.is_unspecified())
        .then_some(0)
    }
    pub fn routes(&self) -> Vec<String> {
        let mut nets: Vec<_> = self.prefixes.iter().map(|(n, _)| n.to_string()).collect();
        if self.wide {
            nets.extend(["0.0.0.0/1".into(), "128.0.0.0/1".into()]);
        }
        nets
    }
}
pub(crate) struct Profile {
    pub peers: Peers,
    pub plane: std::sync::Arc<crate::flows::Plane>,
    pub private_ready: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub channel: Option<crate::internet::sync::Pipe>,
    pub sync_status: crate::internet::sync::Status,
    pub keepalive: Option<u16>,
    pub mtu: u16,
    pub preshared: Option<[u8; 32]>,
    pub plan: std::sync::Arc<policy::Plan>,
    pub ip: Ipv4Addr,
    pub host: String,
    pub uplink: Option<u32>,
    pub gateway: Option<crate::gateway::Gateway>,
    pub port: u16,
    pub keys: Option<(
        boringtun::x25519::StaticSecret,
        boringtun::x25519::PublicKey,
    )>,
    pub detour: bool,
    pub detour_index: Option<usize>,
}

fn key(s: &str) -> io::Result<[u8; 32]> {
    STANDARD
        .decode(s)
        .ok()
        .and_then(|v| v.try_into().ok())
        .filter(|k| *k != [0; 32])
        .ok_or_else(|| invalid("Invalid WireGuard key"))
}
fn field<'a>(bytes: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let mut length = 0;
    for shift in [0, 7, 14] {
        let (&byte, tail) = bytes.split_first().ok_or_else(bad)?;
        *bytes = tail;
        length |= usize::from(byte & 127) << shift;
        if byte < 128 {
            let (s, tail) = bytes.split_at_checked(length).ok_or_else(bad)?;
            *bytes = tail;
            return Ok(s);
        }
    }
    Err(bad())
}
fn bad() -> io::Error {
    invalid("Expected sing-box JSON or BPF with a managed WireGuard endpoint or verified encrypted outbounds")
}

pub fn decode(bytes: &[u8]) -> io::Result<serde_json::Value> {
    if bytes.len() > LIMIT {
        return Err(bad());
    }
    let value: serde_json::Value = if let Some(compressed) = bytes.strip_prefix(&[3, 1]) {
        let raw = bounded(GzDecoder::new(compressed)).map_err(|_| bad())?;
        let mut body = raw.as_slice();
        field(&mut body)?;
        body = body.strip_prefix(&[0; 4]).ok_or_else(bad)?;
        let config = serde_json::from_slice(field(&mut body)?).map_err(|_| bad())?;
        if !body.is_empty() {
            return Err(bad());
        }
        config
    } else {
        serde_json::from_slice(bytes).map_err(|_| bad())?
    };
    Ok(value)
}
pub fn parse(bytes: &[u8]) -> io::Result<Profile> {
    let value = decode(bytes)?;
    let mut plan = policy::Plan::parse(&value)?;
    let explicit = value["outbounds"].is_array();
    let config: Envelope = serde_json::from_value(value).map_err(|_| bad())?;
    plan.paths = paths::Graph::parse(&config.outbounds)?;
    let proxy = plan.paths.primary(plan.default_index());
    let plan = std::sync::Arc::new(plan);
    if config.endpoints.is_empty() {
        if proxy.is_none()
            && (!explicit
                || !config.outbounds.iter().all(|o| o["type"] == "direct")
                || !plan.local_only())
        {
            return Err(bad());
        }
        return Ok(Profile {
            peers: Default::default(),
            private_ready: Default::default(),
            channel: None,
            plane: Default::default(),
            sync_status: Default::default(),
            keepalive: None,
            mtu: MTU,
            preshared: None,
            ip: plan
                .adapters
                .first()
                .map_or(Ipv4Addr::new(198, 18, 0, 1), |a| a.v4.addr()),
            plan,
            host: proxy.as_ref().map(|g| g.host.clone()).unwrap_or_default(),
            port: 0,
            gateway: proxy,
            uplink: None,
            keys: None,
            detour: false,
            detour_index: None,
        });
    }
    let [ep]: [Endpoint; 1] = config.endpoints.try_into().map_err(|_| bad())?;
    if ep.kind != "wireguard" || ep.tag.is_empty() {
        return Err(bad());
    }
    let detour = ep.detour.is_some();
    let detour_index = ep
        .detour
        .as_deref()
        .map(|tag| plan.paths.index(tag))
        .transpose()?;
    if let Some(i) = detour_index {
        if plan.paths.route(i)?.path.is_empty() {
            return Err(invalid("WireGuard requires an encrypted detour"));
        }
    }
    let [address]: [String; 1] = ep.address.try_into().map_err(|_| bad())?;
    let ip = address
        .strip_suffix("/32")
        .and_then(|ip| ip.parse().ok())
        .filter(|ip: &Ipv4Addr| ip.is_private() && (2..=254).contains(&ip.octets()[3]))
        .ok_or_else(bad)?;
    // The managed peer prefix and DNS are independent of our /32.
    // An explicit TUN would supply a second IPv4 source on the same interface.
    if !in_net(ip) && !plan.adapters.is_empty() {
        return Err(invalid(
            "An off-subnet WireGuard address requires a dedicated adapter",
        ));
    }
    let mtu = ep.mtu.unwrap_or(MTU);
    if !(MTU..=1420).contains(&mtu) {
        return Err(invalid("WireGuard MTU must be between 1280 and 1420"));
    }
    let (peers, peer) = Peers::parse(ep.peers, ip, detour)?;
    if peer.port == 0
        || !valid_host(&peer.address)
        || peer
            .address
            .parse::<IpAddr>()
            .is_ok_and(|addr| addr.to_canonical() == ip)
        || (detour && peer.address != "127.0.0.1")
    {
        return Err(bad());
    }
    Ok(Profile {
        peers,
        private_ready: Default::default(),
        channel: None,
        plane: Default::default(),
        sync_status: Default::default(),
        mtu,
        preshared: peer.pre_shared_key.as_deref().map(key).transpose()?,
        keepalive: peer
            .persistent_keepalive_interval
            .or(Some(25))
            .filter(|v| *v != 0),
        plan,
        ip,
        gateway: proxy,
        detour,
        detour_index,
        uplink: None,
        host: peer.address,
        port: peer.port,
        keys: Some((key(&ep.private_key)?.into(), key(&peer.public_key)?.into())),
    })
}
pub fn valid_gateway(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    !ip.is_unspecified()
        && !ip.is_multicast()
        && !matches!(ip,IpAddr::V4(addr) if addr.is_broadcast() || in_net(addr))
}
pub(super) fn valid_host(host: &str) -> bool {
    if let Ok(addr) = host.parse::<IpAddr>() {
        return valid_gateway(addr);
    }
    host.len() <= 253
        && host.split('.').all(|s| {
            !s.is_empty()
                && s.len() <= 63
                && !s.starts_with('-')
                && !s.ends_with('-')
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

fn bounded(r: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    r.take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        return Err(invalid("Profile exceeds 1 MiB"));
    }
    Ok(bytes)
}
pub(super) fn path(dir: &Path, name: &str) -> io::Result<PathBuf> {
    if !(1..=64).contains(&name.len())
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
    {
        return Err(invalid(
            "Use a profile name of 1-64 letters, numbers, hyphens or underscores",
        ));
    }
    Ok(dir.join(format!("profile-{name}.bpf")))
}
pub fn bytes(file: &Path) -> io::Result<Vec<u8>> {
    bounded(fs::File::open(file)?)
}
pub fn load(dir: &Path, name: &str) -> io::Result<Profile> {
    parse(&bytes(&path(dir, name)?)?)
}

pub fn store(dir: &Path, file: &Path, name: &str) -> io::Result<Profile> {
    let dest = path(dir, name)?;
    let input = bytes(file)?;
    let cfg = parse(&input)?;
    persist(dir, &dest, &input)?;
    Ok(cfg)
}

pub fn persist(dir: &Path, dest: &Path, input: &[u8]) -> io::Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    tmp.write_all(input)?;
    tmp.as_file().sync_all()?;
    tmp.persist_noclobber(dest).map_err(|e| e.error)?;
    Ok(())
}
pub fn prepare(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    let info = fs::symlink_metadata(dir)?;
    if !info.is_dir() {
        return Err(invalid("Invalid VPN storage"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o077 != 0 {
            return Err(invalid("VPN directory must be private (0700)"));
        }
    }
    Ok(())
}
