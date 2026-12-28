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
    endpoints: Vec<Endpoint>,
}

#[derive(Deserialize)]
struct Endpoint {
    #[serde(rename = "type")]
    kind: String,
    tag: String,
    address: Vec<String>,
    private_key: String,
    peers: Vec<Peer>,
    detour: Option<String>,
}
#[derive(Deserialize)]
struct Peer {
    address: String,
    port: u16,
    public_key: String,
    allowed_ips: Vec<String>,
    pre_shared_key: Option<String>,
}

pub(crate) struct Profile {
    pub ip: Ipv4Addr,
    pub host: String,
    pub port: u16,
    pub private: boringtun::x25519::StaticSecret,
    pub public: boringtun::x25519::PublicKey,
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
    invalid("Expected a Bifrost .bpf with one direct private WireGuard endpoint")
}

pub fn parse(bytes: &[u8]) -> io::Result<Profile> {
    let compressed = bytes.strip_prefix(&[3, 1]).ok_or_else(bad)?;
    let raw = bounded(GzDecoder::new(compressed)).map_err(|_| bad())?;
    let mut body = raw.as_slice();
    let _name = field(&mut body)?;
    body = body.strip_prefix(&[0; 4]).ok_or_else(bad)?;
    let config: Envelope = serde_json::from_slice(field(&mut body)?).map_err(|_| bad())?;
    let [ep]: [Endpoint; 1] = config.endpoints.try_into().map_err(|_| bad())?;
    if !body.is_empty() || ep.kind != "wireguard" || ep.tag != "private-network" {
        return Err(bad());
    }
    if ep.detour.is_some() {
        return Err(invalid("Proxy detours require a proxy client. Export a direct private profile without --via-proxy."));
    }
    let [address]: [String; 1] = ep.address.try_into().map_err(|_| bad())?;
    let ip = address
        .strip_suffix("/32")
        .and_then(|ip| ip.parse().ok())
        .filter(|ip| device(*ip))
        .ok_or_else(bad)?;
    let [peer]: [Peer; 1] = ep.peers.try_into().map_err(|_| bad())?;
    if peer.port == 0
        || peer.allowed_ips != ["10.77.0.0/24"]
        || peer.pre_shared_key.is_some()
        || !valid_host(&peer.address)
    {
        return Err(bad());
    }
    Ok(Profile {
        ip,
        host: peer.address,
        port: peer.port,
        private: key(&ep.private_key)?.into(),
        public: key(&peer.public_key)?.into(),
    })
}
pub fn valid_gateway(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    !ip.is_unspecified()
        && !ip.is_multicast()
        && !matches!(ip,IpAddr::V4(addr) if addr.is_broadcast() || in_net(addr))
}
fn valid_host(host: &str) -> bool {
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
fn path(dir: &Path, name: &str) -> io::Result<PathBuf> {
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
