use super::*;
use crate::tunnel::Link;
use base64::{engine::general_purpose::STANDARD, Engine};
use boringtun::{
    noise::{Tunn, TunnResult},
    x25519::{PublicKey, StaticSecret},
};
use clap::Parser;
use etherparse::PacketBuilder;
use hickory_proto::{
    op::{Message, OpCode, ResponseCode},
    rr::{
        rdata::{A, SRV},
        Name, RData, Record, RecordType,
    },
};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    net::SocketAddr,
    sync::atomic::{AtomicBool, Ordering},
};
use tokio::{
    net::UdpSocket,
    time::{sleep, timeout},
};

const LOCAL: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 211);
const OTHER: Ipv4Addr = Ipv4Addr::new(10, 77, 0, 212);
const SERVER: [u8; 32] = [91; 32];
const CLIENT: [u8; 32] = [19; 32];
const TARGET: &str = "device-00000000-0000-0000-0000-000000000110.bifrost.internal.";
const WAIT: Duration = Duration::from_secs(10);

#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    cmd: Command,
}
fn cmd(s: &str) -> Command {
    Cli::try_parse_from(std::iter::once("vpn").chain(s.split_whitespace()))
        .unwrap()
        .cmd
}
pub(crate) fn conf(port: u16) -> Value {
    json!({"endpoints":[{"type":"wireguard","tag":"private-network","address":["10.77.0.211/32"],
        "private_key":STANDARD.encode(CLIENT),"peers":[{"address":"127.0.0.1","port":port,
        "public_key":STANDARD.encode(PublicKey::from(&StaticSecret::from(SERVER)).as_bytes()),"allowed_ips":["10.77.0.0/24"]}]}]})
}
pub(crate) fn bpf(raw: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(raw).unwrap();
    let mut gzip = flate2::write::GzEncoder::new(vec![3, 1], flate2::Compression::fast());
    let n = bytes.len();
    assert!((128..16384).contains(&n));
    gzip.write_all(&[1, b'X', 0, 0, 0, 0, n as u8 | 128, (n >> 7) as u8])
        .unwrap();
    gzip.write_all(&bytes).unwrap();
    gzip.finish().unwrap()
}
pub(crate) fn options() -> Options {
    let Command::Probe { options, .. } = cmd("probe test --resolve studio") else {
        unreachable!()
    };
    options
}
fn udp(src: Ipv4Addr, dst: Ipv4Addr, from: u16, to: u16, body: &[u8]) -> Vec<u8> {
    let mut data = vec![];
    PacketBuilder::ipv4(src.octets(), dst.octets(), 64)
        .udp(from, to)
        .write(&mut data, body)
        .unwrap();
    data
}
fn tcp(src: Ipv4Addr, dst: Ipv4Addr, from: u16, to: u16, syn: bool) -> Vec<u8> {
    let mut data = vec![];
    let b = PacketBuilder::ipv4(src.octets(), dst.octets(), 64).tcp(from, to, 11, 3000);
    (if syn { b.syn() } else { b.ack(12) })
        .write(&mut data, b"")
        .unwrap();
    data
}

#[test]
fn managed_exports_accept_both_system_interface_modes() {
    for system in [true, false] {
        let mut cfg = conf(1024);
        cfg["endpoints"][0]["system"] = json!(system);
        cfg["endpoints"][0]["mtu"] = json!(1280);
        let p = profile::parse(&bpf(&cfg)).unwrap();
        assert_eq!((p.ip, p.port), (LOCAL, 1024));
        assert!(p.keys.is_some());
        cfg["endpoints"][0]["peers"][0]["allowed_ips"] = json!(["0.0.0.0/0"]);
        assert!(profile::parse(&bpf(&cfg)).unwrap().peers.wide);
    }
}

#[test]
fn strict_profiles_and_nonsecret_errors() {
    for (path, key, val) in [
        ("/endpoints/0", "script", json!("ignored")),
        ("/endpoints/0", "system", json!("true")),
        ("/endpoints/0", "mtu", json!(9000)),
        ("/endpoints/0/peers/0", "extension", json!({})),
        (
            "/endpoints/0/peers/0",
            "persistent_keepalive_interval",
            json!(65536),
        ),
    ] {
        let mut cfg = conf(1024);
        cfg.pointer_mut(path).unwrap()[key] = val;
        assert!(profile::parse(&bpf(&cfg)).is_err(), "{key}");
    }
    for (seconds, expected) in [(0, None), (20, Some(20)), (50, Some(50))] {
        let mut cfg = conf(1024);
        cfg["endpoints"][0]["peers"][0]["persistent_keepalive_interval"] = json!(seconds);
        assert_eq!(profile::parse(&bpf(&cfg)).unwrap().keepalive, expected);
    }
    let mut direct_cfg = conf(1024);
    direct_cfg["route"] = json!({"default_domain_resolver":"default"});
    direct_cfg["dns"] = json!({"servers":[{"type":"local","tag":"local"},{"type":"local","tag":"default"}],"final":"default"});
    direct_cfg["outbounds"] = json!([{"type":"direct","tag":"direct","domain_resolver":"local"}]);
    profile::parse(&bpf(&direct_cfg)).unwrap();
    direct_cfg["outbounds"][0]["domain_resolver"] = json!("other");
    assert!(profile::parse(&bpf(&direct_cfg)).is_err());
    let cfg = conf(1024);
    let p = profile::parse(&bpf(&cfg)).unwrap();
    assert_eq!((p.ip, p.port), (LOCAL, 1024));
    for bytes in [vec![], vec![3, 1, 0], bpf(&json!("x".repeat(500)))] {
        assert!(profile::parse(&bytes).is_err())
    }
    for (pointer, invalids) in [
        ("/endpoints/0/type", vec![json!("other")]),
        (
            "/endpoints/0/address",
            vec![
                json!(["10.77.0.1/32"]),
                json!(["10.77.0.255/32"]),
                json!(["10.77.0.2/24"]),
                json!(["192.168.0.1/32"]),
                json!([]),
            ],
        ),
        (
            "/endpoints/0/private_key",
            vec![json!("secret"), json!(STANDARD.encode([0; 32]))],
        ),
        ("/endpoints/0/peers/0/port", vec![json!(0), json!(65536)]),
        (
            "/endpoints/0/peers/0/address",
            vec![
                json!("10.77.0.211"),
                json!("::ffff:10.77.0.3"),
                json!("::"),
                json!("bad/name"),
                json!("a..b"),
            ],
        ),
        (
            "/endpoints/0/peers/0/allowed_ips",
            vec![json!(["0.0.0.0/1"]), json!([])],
        ),
    ] {
        for wrong in invalids {
            let mut c = cfg.clone();
            *c.pointer_mut(pointer).unwrap() = wrong;
            let err = profile::parse(&bpf(&c)).err().unwrap();
            assert!(!err.to_string().contains("secret"));
        }
    }
    let mut direct = cfg.clone();
    direct["endpoints"][0]["peers"][0]["address"] = json!("vpn.example.com");
    assert!(profile::parse(&bpf(&direct)).is_ok());
    direct["endpoints"][0]["detour"] = json!("gateway");
    assert!(profile::parse(&bpf(&direct)).is_err());
    for line in [
        "connect n --listen-tcp 0",
        "connect n --mode invalid",
        "probe n --service bad",
        "probe n --service a:ftp",
        "probe n --service a.b:udp",
    ] {
        assert!(Cli::try_parse_from(std::iter::once("vpn").chain(line.split_whitespace())).is_err())
    }
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("sg.bpf");
    fs::write(&f, bpf(&cfg)).unwrap();
    run(Command::Check { file: f.clone() }, dir.path().into()).unwrap();
    run(
        Command::Import {
            file: f.clone(),
            name: None,
            connect: false,
        },
        dir.path().into(),
    )
    .unwrap();
    let vpn = dir.path().join("vpn");
    assert!(profile::store(&vpn, &f, "sg").is_err());
    assert!(profile::store(&vpn, &f, "../sg").is_err());
    fs::write(&f, vec![0; 1024 * 1024 + 1]).unwrap();
    assert!(profile::bytes(&f).is_err());
    assert!(run(cmd("status"), dir.path().into()).is_err());
    assert!(run(cmd("connect sg --resolve .."), dir.path().into()).is_err());
    let _lock = control::lock(&vpn).unwrap();
    assert!(control::lock(&vpn).is_err());
    assert!(run(
        cmd("connect sg --listen-udp 123 --listen-tcp 123"),
        dir.path().into()
    )
    .is_err());
}

#[test]
fn packet_boundaries_and_reverse_flow_lifetime() {
    use packets::{Filter, Packet};
    let parse = |b: &[u8]| Packet::parse(b, LOCAL, true);
    for data in [
        udp(LOCAL, LOCAL, 123, 444, b""),
        udp(OTHER, DNS, 123, 444, b""),
        udp(DNS, LOCAL, 123, 444, b""),
        udp(OTHER, LOCAL, 0, 444, b""),
        udp(Ipv4Addr::LOCALHOST, LOCAL, 123, 444, b""),
        udp(OTHER, LOCAL, 123, 444, &[0; 1280]),
        vec![1, 2, 3],
    ] {
        assert!(parse(&data).is_none())
    }
    for (offset, val) in [(0, 0x46), (6, 32), (9, 1), (25, 1), (3, 0)] {
        let mut data = udp(OTHER, LOCAL, 80, 444, b"");
        data[offset] = val;
        assert!(parse(&data).is_none());
    }
    let mut filter = Filter::default();
    let o = options();
    let now = Instant::now();
    let resp = parse(&udp(OTHER, LOCAL, 80, 444, b"")).unwrap();
    let ack = parse(&tcp(OTHER, LOCAL, 80, 444, false)).unwrap();
    let syn = parse(&tcp(OTHER, LOCAL, 80, 444, true)).unwrap();
    assert!(!filter.permit(&resp, &o, now, false));
    assert!(!filter.permit(&ack, &o, now, false));
    for bytes in [
        udp(LOCAL, OTHER, 444, 80, b""),
        tcp(LOCAL, OTHER, 444, 80, true),
    ] {
        filter.outbound(&Packet::parse(&bytes, LOCAL, false).unwrap(), now);
    }
    assert!(filter.permit(&resp, &o, now, false));
    assert!(filter.permit(&ack, &o, now, false));
    assert!(!filter.permit(&syn, &o, now, false));
    filter.prune(now + Duration::from_secs(91));
    assert!(!filter.permit(&resp, &o, now, false));
    assert!(filter.permit(&ack, &o, now, false));
    filter.prune(now + Duration::from_secs(7201));
    assert!(!filter.permit(&ack, &o, now, false));
    let ports = Options {
        listen_tcp: vec![444],
        listen_udp: vec![444],
        ..o
    };
    assert!(filter.permit(&syn, &ports, now, false));
    assert!(filter.permit(&resp, &ports, now, false));
}

fn answer(bytes: &[u8], visible: bool) -> Vec<u8> {
    let q = Message::from_vec(&bytes[28..]).unwrap();
    let query = q.queries[0].clone();
    let mut msg = Message::response(q.metadata.id, OpCode::Query);
    msg.metadata.authoritative = true;
    msg.add_query(query.clone());
    let name = query.name().to_ascii();
    if name == "_peers.bifrost.internal." && visible {
        msg.add_answer(Record::from_rdata(
            query.name().clone(),
            8,
            RData::TXT(
                hickory_proto::rr::rdata::TXT::try_new(
                    [b"BF1".to_vec(), vec![OTHER.octets()[3]], vec![213]].into_iter(),
                )
                .unwrap(),
            ),
        ));
    } else if visible && name == "_sill._tcp.services.bifrost.internal." {
        msg.add_answer(Record::from_rdata(
            query.name().clone(),
            5,
            RData::SRV(SRV::new(0, 0, 7455, Name::from_ascii(TARGET).unwrap())),
        ));
    } else if visible
        && query.query_type() == RecordType::A
        && (name == TARGET || name == "studio.bifrost.internal.")
    {
        msg.add_answer(Record::from_rdata(
            query.name().clone(),
            15,
            RData::A(A(OTHER)),
        ));
    } else {
        msg.metadata.response_code = ResponseCode::NXDomain
    }
    udp(
        DNS,
        Ipv4Addr::new(bytes[12], bytes[13], bytes[14], bytes[15]),
        53,
        u16::from_be_bytes([bytes[20], bytes[21]]),
        &msg.to_vec().unwrap(),
    )
}

#[test]
fn retry_budget_prioritizes_peer_refresh_and_bounds_the_round() {
    let mut d = directory::Directory::new(LOCAL);
    let mut opts = options();
    opts.service = (0..8).map(|i| format!("app{i}:tcp")).collect();
    let requests = d.start(&opts).unwrap();
    let now = Instant::now();
    let mut count = 0;
    for ms in [500, 1500, 3000] {
        let retry = d.retry(now + Duration::from_millis(ms));
        assert!(retry.contains(requests.last().unwrap()));
        count += retry.len();
    }
    assert!(count <= 20);
}

#[test]
fn late_peer_response_does_not_extend_the_grant() {
    let mut d = directory::Directory::new(LOCAL);
    let query = d.start(&options()).unwrap().pop().unwrap();
    let after_start = Instant::now();
    std::thread::sleep(Duration::from_millis(2));
    d.answer(&answer(&query, true)[28..]).unwrap();
    assert!(d.peers.current(Instant::now()));
    assert!(!d.peers.current(after_start + Duration::from_secs(8)));
    let mut next = directory::Directory::new(LOCAL);
    next.peers = d.peers.clone();
    let current = next.start(&options()).unwrap().pop().unwrap();
    next.answer(&answer(&current, false)[28..]).unwrap();
    next.answer(&answer(&query, true)[28..]).unwrap();
    assert!(!next.peers.current(Instant::now()));
}

#[test]
fn retries_are_bounded_and_stop_on_negative_answers() {
    let mut d = directory::Directory::new(LOCAL);
    let queries = d.start(&options()).unwrap();
    let now = Instant::now();
    assert!(d.retry(now).is_empty());
    for offset in [500, 1500, 3000] {
        assert_eq!(
            d.retry(now + Duration::from_millis(offset)).len(),
            queries.len()
        );
    }
    assert!(d.retry(now + Duration::from_secs(6)).is_empty());
    let mut d = directory::Directory::new(LOCAL);
    for q in d.start(&options()).unwrap() {
        assert!(d.answer(&answer(&q, false)[28..]).unwrap().is_empty());
        assert!(d.answer(&answer(&q, true)[28..]).unwrap().is_empty());
    }
    assert!(d.done());
    assert!(d.retry(Instant::now() + Duration::from_secs(1)).is_empty());
    assert!(d.services.is_empty());
}

#[test]
fn private_dns_requires_an_exact_response() {
    let mut d = directory::Directory::new(LOCAL);
    let mut requests = d.start(&options()).unwrap();
    let first = &requests[0][28..];
    assert!(d.answer(first).unwrap().is_empty());
    assert!(d.answer(&[0, 1]).unwrap().is_empty());
    let mut changed = answer(&requests[0], true);
    changed[28] ^= 1;
    assert!(d.answer(&changed[28..]).unwrap().is_empty());
    assert!(!d.responded);
    while let Some(q) = requests.pop() {
        requests.extend(d.answer(&answer(&q, true)[28..]).unwrap());
    }
    assert!(d.done());
    assert!(d.peers.current(Instant::now()));
    assert!(!d.peers.current(Instant::now() + Duration::from_secs(9)));
    assert!(d.peers.full.contains(&OTHER));
    assert!(d.peers.scoped.contains(&Ipv4Addr::new(10, 77, 0, 213)));
    assert_eq!(d.services.len(), 1);
    assert_eq!(d.resolved.first(), Some(&OTHER));
}

async fn gateway(sock: UdpSocket, visible: &AtomicBool) {
    gateway_with_loss(sock, visible, false).await
}

async fn gateway_with_loss(sock: UdpSocket, visible: &AtomicBool, lose_first: bool) {
    gateway_with_sync(sock, visible, lose_first, |_| None).await
}
pub(crate) async fn gateway_with_sync(
    sock: UdpSocket,
    visible: &AtomicBool,
    lose_first: bool,
    lookup: impl Fn(&bifrost_proxy::vpn_egress::profile_sync::Request) -> Option<Vec<u8>>,
) {
    gateway_with_key(sock, visible, lose_first, None, LOCAL, lookup).await
}
async fn gateway_with_key(
    sock: UdpSocket,
    visible: &AtomicBool,
    lose_first: bool,
    psk: Option<[u8; 32]>,
    local: Ipv4Addr,
    lookup: impl Fn(&bifrost_proxy::vpn_egress::profile_sync::Request) -> Option<Vec<u8>>,
) {
    gateway_with_target(sock, visible, lose_first, psk, local, lookup, OTHER).await
}
async fn gateway_with_target(
    sock: UdpSocket,
    visible: &AtomicBool,
    lose_first: bool,
    psk: Option<[u8; 32]>,
    local: Ipv4Addr,
    lookup: impl Fn(&bifrost_proxy::vpn_egress::profile_sync::Request) -> Option<Vec<u8>>,
    target: Ipv4Addr,
) {
    use bifrost_proxy::vpn_egress::sync_packet;
    let mut seen = std::collections::HashSet::new();
    let mut server = Tunn::new(
        StaticSecret::from(SERVER),
        PublicKey::from(&StaticSecret::from(CLIENT)),
        psk,
        None,
        1,
        None,
    );
    let mut incoming = vec![0; 65536];
    let mut output = vec![0; 65536];
    loop {
        let (n, addr) = sock.recv_from(&mut incoming).await.unwrap();
        let packet = match server.decapsulate(Some(addr.ip()), &incoming[..n], &mut output) {
            TunnResult::WriteToNetwork(data) => data.to_vec(),
            TunnResult::WriteToTunnelV4(data, _) => {
                assert_eq!(data[12..16], local.octets());
                let reply = if sync_packet::is_request(data, local) {
                    sync_packet::reply(data, local, &lookup).unwrap()
                } else if data[16..20] == DNS.octets() {
                    // Simulate loss of the first copy of each distinct DNS packet,
                    // including the follow-up address query for a service.
                    if lose_first && seen.insert(data.to_vec()) {
                        continue;
                    }
                    answer(data, visible.load(Ordering::Relaxed))
                } else if data[9] == 1 {
                    assert_eq!(data[20], 8);
                    let mut echo = vec![];
                    PacketBuilder::ipv4(target.octets(), local.octets(), 64)
                        .icmpv4_echo_reply(
                            u16::from_be_bytes([data[24], data[25]]),
                            u16::from_be_bytes([data[26], data[27]]),
                        )
                        .write(&mut echo, &data[28..])
                        .unwrap();
                    echo
                } else {
                    assert_eq!(data[16..20], target.octets());
                    udp(
                        target,
                        local,
                        7455,
                        u16::from_be_bytes([data[20], data[21]]),
                        &data[28..],
                    )
                };
                let TunnResult::WriteToNetwork(buf) = server.encapsulate(&reply, &mut output)
                else {
                    panic!()
                };
                buf.to_vec()
            }
            _ => continue,
        };
        sock.send_to(&packet, addr).await.unwrap();
    }
}
async fn fixture() -> (UdpSocket, profile::Profile, Vec<u8>) {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let bytes = bpf(&conf(sock.local_addr().unwrap().port()));
    let cfg = profile::parse(&bytes).unwrap();
    (sock, cfg, bytes)
}
#[tokio::test]
async fn real_handshake_dns_and_probe_cli() {
    check_probe(false).await;
}

#[tokio::test]
async fn probe_recovers_lost_service_and_address_queries() {
    timeout(Duration::from_secs(3), check_probe(true))
        .await
        .unwrap();
}

async fn check_probe(lose_first: bool) {
    let folder = tempfile::tempdir().unwrap();
    let dir = &folder.path().join("vpn");
    let (sock, _, bytes) = fixture().await;
    profile::prepare(dir).unwrap();
    fs::write(dir.join("profile-demo.bpf"), bytes).unwrap();
    let visible = AtomicBool::new(true);
    tokio::select! {
        _=gateway_with_loss(sock,&visible,lose_first)=>panic!(),
        result=execute(cmd("probe demo --resolve studio"),dir)=>{
            let status:Value=serde_json::from_str(&result.unwrap()).unwrap();
            assert_eq!(status["state"],"connected");
            assert_eq!(status["services"][0]["port"],7455);
            assert_eq!(status["peers"],json!([OTHER,"10.77.0.213"]));
            assert_eq!(status["full_access"],json!([OTHER]));
            assert_eq!(status["resolved"],json!([OTHER]));
        }
    }
}

pub(crate) struct Memory(UdpSocket, SocketAddr);
impl Link for Memory {
    async fn read(&self, bytes: &mut [u8]) -> io::Result<usize> {
        self.0.recv(bytes).await
    }
    async fn write(&self, bytes: &[u8]) -> io::Result<()> {
        self.0.send_to(bytes, self.1).await.map(|_| ())
    }
}
pub(crate) async fn memory() -> (Memory, UdpSocket) {
    let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    b.connect(a.local_addr().unwrap()).await.unwrap();
    (Memory(a, b.local_addr().unwrap()), b)
}
pub(crate) async fn wait_state(dir: &Path, state: &str) -> Value {
    timeout(WAIT, async {
        loop {
            if let Ok(data) = control::request(dir, Command::Status).await {
                let status: Value = serde_json::from_str(&data).unwrap();
                if status["state"] == state {
                    return status;
                }
            }
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .unwrap()
}
#[tokio::test]
async fn live_control_and_data_path() {
    let root = tempfile::tempdir().unwrap();
    let dir = &root.path().join("vpn");
    let (sock, p, _) = fixture().await;
    let visible = AtomicBool::new(true);
    let opts = options();
    profile::prepare(dir).unwrap();
    let (mem, app) = memory().await;
    let scenario = async {
        // The handshake can finish before the directory response arrives.
        let status = timeout(WAIT, async {
            loop {
                let status = wait_state(dir, "connected").await;
                if status["full_access"] == json!([OTHER])
                    && status["services"].as_array().is_some_and(|s| !s.is_empty())
                {
                    break status;
                }
                sleep(Duration::from_millis(40)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(status["interface"], "fixture");
        assert_eq!(status["full_access"], json!([OTHER]));
        assert!(execute(Command::Peers, dir)
            .await
            .unwrap()
            .contains("10.77.0.212"));
        assert!(execute(Command::Services, dir)
            .await
            .unwrap()
            .contains("sill:tcp"));
        let url = execute(Command::Dashboard, dir).await.unwrap();
        assert!(url.starts_with("http://127.0.0.1:"));
        app.send(&udp(LOCAL, OTHER, 8421, 7455, b"hello"))
            .await
            .unwrap();
        let mut out = [0; 200];
        let n = timeout(WAIT, app.recv(&mut out)).await.unwrap().unwrap();
        assert_eq!(&out[..n], &udp(OTHER, LOCAL, 7455, 8421, b"hello"));
        visible.store(false, Ordering::Relaxed);
        execute(Command::Reconnect, dir).await.unwrap();
        let s = wait_state(dir, "connected").await;
        assert!(s["reconnects"].as_u64().unwrap() >= 1);
        assert_eq!(s["services"], json!([]));
        assert_eq!(s["full_access"], json!([]));
        execute(Command::Disconnect, dir).await.unwrap();
    };
    tokio::select! {
        _=gateway(sock,&visible)=>panic!(),
        result=timeout(WAIT,async{tokio::join!(control::serve(dir,&p,&opts,&mem,"fixture"),scenario).0})=>result.unwrap().unwrap(),
    }
    assert!(!dir.join("session.json").exists());
}

#[tokio::test]
#[ignore = "ephemeral hosted runners only, needs a privileged adapter"]
async fn platform_adapter_round_trip() {
    adapter_exchange(MTU, None, LOCAL).await;
    adapter_exchange(1400, Some([38; 32]), LOCAL).await;
    adapter_exchange(MTU, None, SEPARATE).await;
}

async fn adapter_exchange(mtu: u16, psk: Option<[u8; 32]>, local: Ipv4Addr) {
    let before = tunnel::source_for(DNS);
    let (sock, _, _) = fixture().await;
    let mut cfg = conf(sock.local_addr().unwrap().port());
    cfg["endpoints"][0]["address"] = json!([format!("{local}/32")]);
    if let Some(key) = psk {
        cfg["endpoints"][0]["mtu"] = json!(mtu);
        cfg["endpoints"][0]["peers"][0]["pre_shared_key"] = json!(STANDARD.encode(key));
    }
    let p = profile::parse(&bpf(&cfg)).unwrap();
    let visible = AtomicBool::new(true);
    let (dev, name, route) = tunnel::adapter(local, p.mtu)
        .await
        .expect("create a private TUN and verify its route");
    assert_eq!(dev.mtu().unwrap(), mtu);
    println!(
        "Private adapter {name} {local} mtu={mtu} PSK={}",
        psk.is_some()
    );
    assert!(tunnel::adapter(local, p.mtu).await.is_err());
    let (tx, mut rx) = watch::channel(tunnel::Status::new(&p, &name));
    let opts = options();
    let exchange = async {
        rx.wait_for(|s| s.state == "connected" && s.full_access.contains(&OTHER))
            .await
            .unwrap();
        let app = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await.unwrap();
        app.connect((OTHER, 7455)).await.unwrap();
        assert_eq!(app.local_addr().unwrap().ip(), local);
        app.send(b"platform echo").await.unwrap();
        let mut data = [0; 256];
        let n = app.recv(&mut data).await.unwrap();
        assert_eq!(&data[..n], b"platform echo");
        let payload = vec![42; usize::from(mtu) - 28];
        app.send(&payload).await.unwrap();
        let mut full = vec![0; usize::from(mtu)];
        let n = app.recv(&mut full).await.unwrap();
        assert_eq!(&full[..n], payload.as_slice());
        let flag = if cfg!(windows) { "-n" } else { "-c" };
        let result = tokio::process::Command::new("ping")
            .args([flag, "1", &OTHER.to_string()])
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        println!("System ping passed on {name}");
    };
    tokio::select! {
        _=gateway_with_key(sock,&visible,false,psk,local,|_|None)=>panic!(),
        result=tunnel::session(&p,&opts,&dev,&tx,0)=>panic!("{result:?}"),
        result=timeout(WAIT,exchange)=>result.unwrap()
    }
    drop(route);
    drop(dev);
    timeout(WAIT, async {
        while getifaddrs::getifaddrs()
            .unwrap()
            .any(|i| i.address.ip_addr() == Some(local.into()))
        {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("release private adapter");
    assert_eq!(tunnel::source_for(DNS), before);
}

#[tokio::test]
#[ignore = "used by the desktop browser acceptance test"]
async fn browser_fixture() {
    let root = PathBuf::from(std::env::var_os("BIFROST_VPN_UI_FIXTURE").unwrap());
    let dir = root.join("vpn");
    let _lock = control::lock(&dir).unwrap();
    let (sock, p, _) = fixture().await;
    let visible = AtomicBool::new(true);
    let (mem, _app) = memory().await;
    let opts = options();
    tokio::select! {
        _=gateway(sock,&visible)=>panic!(),
        result=timeout(Duration::from_secs(90),control::serve(&dir,&p,&opts,&mem,"private-test"))=>result.unwrap().unwrap(),
    }
}

pub fn test_profile() -> profile::Profile {
    profile::parse(&bpf(&conf(23001))).unwrap()
}

#[tokio::test]
async fn reconnects_after_link_failure_and_removes_stale_session() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("vpn");
    let _lock = control::lock(&dir).unwrap();
    fs::write(dir.join("session.json"), b"stale").unwrap();
    let mut p = test_profile();
    p.host = "10.77.0.1".into();
    let (mem, _) = memory().await;
    let opts = options();
    let verify = async {
        let first = wait_state(&dir, "reconnecting").await;
        assert_eq!(first["reconnects"], 0);
        sleep(Duration::from_millis(1150)).await;
        let second = wait_state(&dir, "reconnecting").await;
        assert_eq!(second["reconnects"], 1);
        assert!(second["services"].as_array().unwrap().is_empty());
        let state = toolbox(root.path().to_owned(), json!({"action":"state"}))
            .await
            .unwrap();
        assert_eq!(state["foreground"], true);
        assert_eq!(state["running"], true);
        assert_eq!(state["manager_online"], false);
        assert!(state["selection"].is_null());
        assert_eq!(state["status"]["reconnects"], 1);
        assert!(!state.to_string().contains("token"));
        assert!(execute(
            Command::Remove {
                profile: "sg".into()
            },
            &dir
        )
        .await
        .is_err());
        assert!(!dir.join("manager.json").exists());
        let path = dir.join("session.json");
        let old = fs::read(&path).unwrap();
        let mut local: Value = serde_json::from_slice(&old).unwrap();
        local["token"] = json!("stale");
        fs::write(&path, local.to_string()).unwrap();
        assert!(execute(Command::Status, &dir).await.is_err());
        assert!(execute(Command::State, &dir).await.is_err());
        fs::write(path, &old).unwrap();
        execute(Command::Disconnect, &dir).await.unwrap();
    };
    timeout(WAIT, async {
        tokio::join!(control::serve(&dir, &p, &opts, &mem, "test"), verify).0
    })
    .await
    .unwrap()
    .unwrap();
    assert!(!dir.join("session.json").exists());
}

#[tokio::test]
async fn foreground_controls_use_the_session_and_ignore_stale_descriptors() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("vpn");
    let (sock, p, _) = fixture().await;
    let visible = AtomicBool::new(true);
    let (mem, _app) = memory().await;
    let opts = options();
    let lock = control::lock(&dir).unwrap();
    let verify = async {
        wait_state(&dir, "connected").await;
        toolbox(root.path().to_owned(), json!({"action":"reconnect"}))
            .await
            .unwrap();
        for _ in 0..100 {
            let state: Value =
                serde_json::from_str(&execute(Command::State, &dir).await.unwrap()).unwrap();
            if state["status"]["reconnects"] == 1 {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        let state: Value =
            serde_json::from_str(&execute(Command::State, &dir).await.unwrap()).unwrap();
        assert_eq!(state["status"]["reconnects"], 1);
        // An idle personal manager can coexist with a foreground client.
        let idle_manager = async {
            while !dir.join("manager.json").exists() {
                tokio::task::yield_now().await;
            }
            let state = toolbox(root.path().to_owned(), json!({"action":"state"}))
                .await
                .unwrap();
            assert_eq!(state["manager_online"], true);
            assert_eq!(state["foreground"], true);
            assert_eq!(state["status"]["reconnects"], 1);
            assert!(state["selection"].is_null());
            assert!(execute(Command::Start { profile: None }, &dir)
                .await
                .is_err());
        };
        tokio::select! {
            _ = control::manager::run(&dir, false) => panic!("manager stopped"),
            _ = idle_manager => {}
        }
        toolbox(root.path().to_owned(), json!({"action":"disconnect"}))
            .await
            .unwrap();
    };
    timeout(WAIT, async {
        tokio::select! {
            _=gateway(sock,&visible)=>panic!(),
            r=async{tokio::join!(control::serve(&dir,&p,&opts,&mem,"test"),verify).0}=>r.unwrap()
        }
    })
    .await
    .unwrap();
    drop(lock);
    fs::write(dir.join("session.json"), b"stale").unwrap();
    let idle = toolbox(root.path().to_owned(), json!({"action":"state"}))
        .await
        .unwrap();
    assert_eq!(idle["running"], false);
    assert!(idle["foreground"].is_null());
}

#[cfg(unix)]
#[test]
fn reject_shared_or_redirected_storage() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = tempfile::tempdir().unwrap();
    let shared = root.path().join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(profile::prepare(&shared).is_err());
    let redirect = root.path().join("redirect");
    symlink(&shared, &redirect).unwrap();
    assert!(profile::prepare(&redirect).is_err());
}

#[test]
fn return_flows_have_a_hard_cap() {
    let mut filter = packets::Filter::default();
    let now = Instant::now();
    for port in 1..=4097 {
        let b = udp(LOCAL, OTHER, port, 80, b"");
        let packet = packets::Packet::parse(&b, LOCAL, false).unwrap();
        filter.outbound(&packet, now);
    }
    let response = packets::Packet::parse(&udp(OTHER, LOCAL, 80, 4097, b""), LOCAL, true).unwrap();
    assert!(!filter.permit(&response, &Options::default(), now, false));
}

#[test]
fn authenticated_directory_and_local_limits() {
    use hickory_proto::rr::rdata::TXT;
    for data in [
        vec![&b"wrong"[..], &[212], &[]],
        vec![b"BF1", &[212]],
        vec![b"BF1", &[1], &[]],
        vec![b"BF1", &[211], &[]],
        vec![b"BF1", &[212], &[212]],
        vec![b"BF1", &[212, 212], &[]],
    ] {
        assert!(directory::Peers::decode(
            &TXT::try_new(data.into_iter()).unwrap(),
            LOCAL,
            8,
            Instant::now()
        )
        .is_none());
    }
    assert!(directory::Peers::decode(
        &TXT::try_new([&b"BF1"[..], &[], &[]].into_iter()).unwrap(),
        LOCAL,
        9,
        Instant::now()
    )
    .is_none());
    let now = Instant::now();
    let mut filter = packets::Filter::default();
    let mut opts = options();
    assert!(Cli::try_parse_from([
        "vpn",
        "connect",
        "home",
        "--outbound-only",
        "--listen-tcp",
        "80"
    ])
    .is_err());
    for bytes in [
        udp(OTHER, LOCAL, 7777, 61111, b"new"),
        tcp(OTHER, LOCAL, 3100, 61111, true),
    ] {
        let packet = packets::Packet::parse(&bytes, LOCAL, true).unwrap();
        assert!(!filter.permit(&packet, &opts, now, false));
        assert!(filter.permit(&packet, &opts, now, true));
        opts.outbound_only = true;
        assert!(!filter.permit(&packet, &opts, now, true));
        opts.outbound_only = false;
        opts.listen_tcp.push(80);
        assert!(!filter.permit(&packet, &opts, now, true));
        opts.listen_tcp.clear();
    }
}

#[test]
fn echo_only_full_or_matched_reply() {
    let mut f = packets::Filter::default();
    let now = Instant::now();
    let mut request = vec![];
    PacketBuilder::ipv4(OTHER.octets(), LOCAL.octets(), 64)
        .icmpv4_echo_request(0, 9)
        .write(&mut request, b"123")
        .unwrap();
    let p = packets::Packet::parse(&request, LOCAL, true).unwrap();
    assert!(!f.permit(&p, &options(), now, false));
    assert!(f.permit(&p, &options(), now, true));
    request[30] ^= 1;
    assert!(packets::Packet::parse(&request, LOCAL, true).is_none());
    let mut bytes = vec![];
    PacketBuilder::ipv4(LOCAL.octets(), OTHER.octets(), 64)
        .icmpv4_echo_request(1, 0)
        .write(&mut bytes, b"x")
        .unwrap();
    let q = packets::Packet::parse(&bytes, LOCAL, false).unwrap();
    let mut reply = vec![];
    PacketBuilder::ipv4(OTHER.octets(), LOCAL.octets(), 64)
        .icmpv4_echo_reply(1, 0)
        .write(&mut reply, b"x")
        .unwrap();
    let a = packets::Packet::parse(&reply, LOCAL, true).unwrap();
    assert!(!f.permit(&a, &options(), now, true));
    f.outbound(&q, now);
    assert!(f.permit(&a, &options(), now, false));
    assert!(!f.permit(&a, &options(), now, true));
    f.outbound(&q, now);
    f.prune(now + Duration::from_secs(11));
    assert!(!f.permit(&a, &options(), now, true));
}

// Invoked by test_native_vpn.py with two ephemeral gateway-issued profiles.
// Only the OS adapter is replaced, both control and data use the real gateway.
#[tokio::test]
#[ignore = "requires an isolated Bifrost test gateway"]
async fn two_native_clients() {
    let load = |name| profile::parse(&profile::bytes(Path::new(name)).unwrap()).unwrap();
    let restricted = load("laptop.bpf");
    let (a, b) = (load("laptop-system.bpf"), load("studio.bpf"));
    assert_eq!(restricted.ip, a.ip);
    let incoming = packets::Flow {
        peer: b.ip,
        local: 54782,
        remote: 9347,
        protocol: 17,
    };
    assert!(!restricted.plan.allows(&incoming));
    assert!(a.plan.allows(&incoming));
    let (ta, mut ra) = watch::channel(tunnel::Status::new(&a, "a"));
    let (tb, mut rb) = watch::channel(tunnel::Status::new(&b, "b"));
    let (left, app_a) = memory().await;
    let (right, app_b) = memory().await;
    let opts = Options {
        service: vec!["sill:tcp".into()],
        ..Options::default()
    };
    let update = |verb: &str| {
        let result = std::process::Command::new(std::env::var_os("BIFROST_BIN").unwrap())
            .args([
                "--port",
                &std::env::var("TEST_ADMIN_PORT").unwrap(),
                "device",
                verb,
                "laptop",
                "studio",
                "--full",
            ])
            .output()
            .unwrap();
        assert!(result.status.success());
    };
    let journal = flows::Journal::default();
    let scenario = async {
        ra.wait_for(|s| s.state == "connected").await.unwrap();
        rb.wait_for(|s| s.state == "connected").await.unwrap();
        let mut buf = [0; 1500];
        let datagram = udp(b.ip, a.ip, 9347, 54782, b"new-port");
        app_b.send(&datagram).await.unwrap();
        assert!(timeout(Duration::from_millis(350), app_a.recv(&mut buf))
            .await
            .is_err());
        update("allow");
        ra.wait_for(|s| s.full_access.contains(&b.ip) && s.services.iter().any(|x| x.port == 7455))
            .await
            .unwrap();
        rb.wait_for(|s| s.full_access.contains(&a.ip))
            .await
            .unwrap();
        app_b.send(&datagram).await.unwrap();
        let n = app_a.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[20..n], &datagram[20..]);
        let syn = tcp(a.ip, b.ip, 45277, 31234, true);
        app_a.send(&syn).await.unwrap();
        let n = app_b.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[20..n], &syn[20..]);
        let mut echo = vec![];
        PacketBuilder::ipv4(a.ip.octets(), b.ip.octets(), 64)
            .icmpv4_echo_request(9, 0)
            .write(&mut echo, b"ping!")
            .unwrap();
        app_a.send(&echo).await.unwrap();
        let n = app_b.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[20..n], &echo[20..]);
        let mut reply = vec![];
        PacketBuilder::ipv4(b.ip.octets(), a.ip.octets(), 64)
            .icmpv4_echo_reply(9, 0)
            .write(&mut reply, b"ping!")
            .unwrap();
        app_b.send(&reply).await.unwrap();
        let n = app_a.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[20..n], &reply[20..]);
        // Only accepted inner packets count, including their IP headers.
        let totals = |kind: &str| {
            journal
                .snapshot()
                .iter()
                .filter(|f| f.route == "WireGuard" && f.network == kind && f.target.ip() == b.ip)
                .fold((0u64, 0u64), |(up, down), f| (up + f.up, down + f.down))
        };
        assert_eq!(totals("UDP"), (0, datagram.len() as u64));
        assert_eq!(totals("TCP"), (syn.len() as u64, 0));
        assert_eq!(totals("ICMP"), (echo.len() as u64, reply.len() as u64));
        update("revoke");
        app_b.send(&datagram).await.unwrap();
        assert!(timeout(Duration::from_millis(350), app_a.recv(&mut buf))
            .await
            .is_err());
        ra.wait_for(|s| s.full_access.is_empty() && s.services.is_empty())
            .await
            .unwrap();
        rb.wait_for(|s| s.full_access.is_empty()).await.unwrap();
        assert_eq!(totals("UDP"), (0, datagram.len() as u64));
        println!(
            "PASS hot allow, service discovery, arbitrary UDP, TCP SYN, ping, immediate revoke"
        );
    };
    tokio::select! {
        result=flows::CURRENT.scope(journal.clone(),tunnel::session(&a,&opts,&left,&ta,0))=>panic!("{result:?}"),
        result=tunnel::session(&b,&opts,&right,&tb,0)=>panic!("{result:?}"),
        result=timeout(Duration::from_secs(30),scenario)=>result.unwrap(),
    }
}

#[test]
fn policy_inbound_scope_and_bad_references() {
    let rule = json!({"inbound":["private-network"],"source_ip_cidr":["10.77.0.0/24"],"ip_cidr":["127.0.0.1/32"],"network":"tcp","port":[7455],"action":"route","outbound":"local"});
    let mut cfg = conf(1224);
    cfg["outbounds"] = json!([{"type":"direct","tag":"local"}]);
    cfg["route"] = json!({"rules":[rule,{"inbound":["private-network"],"action":"reject"}],"final":"private-network"});
    let p = profile::parse(&bpf(&cfg)).unwrap();
    let flow = packets::Flow {
        peer: OTHER,
        local: 7455,
        remote: 57321,
        protocol: 6,
    };
    assert!(p.plan.allows(&flow));
    assert!(!p.plan.allows(&packets::Flow {
        protocol: 17,
        ..flow
    }));
    assert!(!p.plan.allows(&packets::Flow { local: 22, ..flow }));
    assert!(!p.plan.allows(&packets::Flow {
        peer: Ipv4Addr::LOCALHOST,
        ..flow
    }));
    for (key, v) in [
        ("inbound", json!("missing")),
        ("outbound", json!("missing")),
        ("ip_cidr", json!("0.0.0.0/0")),
        ("port", json!(-1)),
    ] {
        let mut bad = cfg.clone();
        bad["route"]["rules"][0][key] = v;
        assert!(profile::parse(&bpf(&bad)).is_err(), "{key}");
    }
    let set = json!({"type":"inline","tag":"x","rules":[]});
    for invalid in [
        json!({"inbounds":[{"type":"http"}]}),
        json!({"route":{"rule_set":[set,set]}}),
        json!({"route":{"rule_set":[{"tag":"x","type":"unknown"}]}}),
        json!({"route":{"rule_set":[{"tag":"x","type":"remote","url":"https://example.org/custom"}]}}),
        json!({"route":{"rules":[{"action":"reject","type":"logical","rules":[]}]}}),
        json!({"route":{"rules":[{"action":"script"}]}}),
        json!({"dns":{"servers":[{"type":"local","tag":"x"},{"type":"local","tag":"x"}]}}),
        json!({"dns":{"rules":[{"action":"reject","method":"unsupported"}]}}),
        json!({"dns":{"servers":[{"type":"https","tag":"x","server":"127.0.0.1","tls":{}}]}}),
        json!({"dns":{"servers":[{"type":"https","tag":"x","path":"/custom","tls":{}}]}}),
    ] {
        assert!(policy::Plan::parse(&invalid).is_err(), "{invalid}");
    }
}

#[tokio::test]
async fn proxy_only_preflight_and_invalid_transports() {
    let outbound = json!({"type":"trojan","tag":"gateway","server":"127.0.0.1","server_port":12345,"tls":{"enabled":true,"server_name":"localhost","certificate":["a","b"]},"password":"test"});
    let config = json!({"outbounds":[outbound]});
    let p = profile::parse(&bpf(&config)).unwrap();
    assert_eq!(p.gateway.as_ref().unwrap().ca.as_deref(), Some("a\nb"));
    assert!(p.keys.is_none());
    let (tx, mut rx) = watch::channel(tunnel::Status::new(&p, "test"));
    let opt = options();
    assert!(tunnel::session(&p, &opt, &tunnel::Probe, &tx, 0)
        .await
        .is_err());
    let (mem, _) = memory().await;
    tokio::select! {
        _=tunnel::session(&p,&opt,&mem,&tx,0)=>panic!("session closed"),
        s=timeout(WAIT,rx.wait_for(|s|s.state=="connected"))=>{s.unwrap().unwrap();}
    }
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("vpn");
    profile::prepare(&dir).unwrap();
    assert!(execute(
        Command::Service {
            action: "invalid".into()
        },
        &dir
    )
    .await
    .is_err());
    let src = root.path().join("proxy.bpf");
    fs::write(&src, bpf(&config)).unwrap();
    profile::store(&dir, &src, "proxy").unwrap();
    for command in [
        "connect proxy",
        "connect proxy --direct 192.0.2.0/24",
        "connect proxy --mode global --direct 192.0.2.0/24",
    ] {
        assert!(execute(cmd(command), &dir).await.is_err());
    }
    for (key, val) in [
        ("server_port", json!(0)),
        ("plugin", json!("x")),
        ("tls", json!({"enabled":true,"insecure":true})),
        ("tls", json!({"enabled":true,"extension":{}})),
        ("tls", json!({"enabled":true,"certificate":false})),
        ("type", json!("vmess")),
    ] {
        let mut g = outbound.clone();
        g[key] = val;
        assert!(gateway::Gateway::extract(&[g]).is_none(), "{key}");
    }
    let mut g = outbound;
    g["type"] = json!("tuic");
    g["uuid"] = json!("317a839d-1026-4824-85e3-44489b571c79");
    g["udp_relay_mode"] = json!("other");
    assert!(gateway::Gateway::extract(&[g.clone()]).is_none());
    g["udp_relay_mode"] = json!("quic");
    assert_eq!(
        gateway::Gateway::extract(&[g]).unwrap().protocol.name(),
        "tuic"
    );
}

#[test]
fn tcp_return_paths_reclaim_both_fins_but_preserve_half_close_and_reuse() {
    use packets::{Filter, Packet};
    let mut f = Filter::default();
    let o = Options::default();
    let now = Instant::now();
    let packet = |port, inbound, flags| {
        let mut data = if inbound {
            tcp(OTHER, LOCAL, 80, port, false)
        } else {
            tcp(LOCAL, OTHER, port, 80, false)
        };
        data[33] = flags;
        Packet::parse(&data, LOCAL, inbound).unwrap()
    };
    let ack = |p| packet(p, true, 0x10);
    let open = |f: &mut Filter, p| f.outbound(&packet(p, false, 2), now);
    let close = |f: &mut Filter, p| {
        f.outbound(&packet(p, false, 0x11), now);
        assert!(f.permit(&packet(p, true, 0x11), &o, now, false));
        assert!(f.permit(&ack(p), &o, now, false));
    };
    for port in 1..=4096 {
        open(&mut f, port);
    }
    f.outbound(&packet(1, false, 0x11), now);
    close(&mut f, 2);
    open(&mut f, 2);
    close(&mut f, 3);
    open(&mut f, 4097);
    for port in [1, 2, 4097] {
        assert!(f.permit(&ack(port), &o, now, false));
    }
    assert!(!f.permit(&ack(3), &o, now, false));
    assert!(f.permit(&packet(1, true, 0x14), &o, now, false));
    assert!(!f.permit(&ack(1), &o, now, false));
    close(&mut f, 4);
    f.outbound(&packet(4, false, 0x14), now);
    assert!(!f.permit(&ack(4), &o, now, false));
    close(&mut f, 5);
    f.prune(now + Duration::from_secs(31));
    for port in [5, 6] {
        assert!(!f.permit(&ack(port), &o, now, false));
    }
    assert!(f.permit(&ack(2), &o, now, false));
}

#[tokio::test]
async fn live_rule_controls_and_reconnect_refresh() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = &tmp.path().join("vpn");
    profile::prepare(dir).unwrap();
    let (sock, _, _) = fixture().await;
    let mut cfg = conf(sock.local_addr().unwrap().port());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let node = |tag: &str| json!({"type":"shadowsocks","tag":tag,"server":"127.0.0.1","server_port":listener.local_addr().unwrap().port(),"method":"aes-256-gcm","password":"private-test-value"});
    cfg["outbounds"] =
        json!([node("a"),node("b"),{"type":"selector","tag":"group","outbounds":["a","b"]}]);
    cfg["route"] = json!({"final":"group","rules":[{"domain":"foo.test","outbound":"a"},{"domain":"blocked.test","action":"reject"}]});
    let mut p = profile::parse(&serde_json::to_vec(&cfg).unwrap()).unwrap();
    let worker = internet::live_policy(&mut p).await;
    let opts = options();
    let visible = AtomicBool::new(true);
    let (mem, _app) = memory().await;
    let scenario = async {
        let initial = wait_state(dir, "connected").await;
        assert_eq!(initial["policy"]["refresh"]["applied"], 1);
        let mut applied = 1;
        let call = |request| toolbox(tmp.path().to_owned(), request);
        for (args, reason, action) in [
            ("rules refresh", "manual", Value::Null),
            ("rules rule 0 false", "rule", Value::Null),
            (
                "",
                "rule",
                json!({"action":"set_rule","index":0,"enabled":true}),
            ),
            ("rules select 2 1", "selection", Value::Null),
            (
                "",
                "selection",
                json!({"action":"select_member","group":2,"member":0}),
            ),
            ("rules node 1 false", "protocol", Value::Null),
            (
                "",
                "protocol",
                json!({"action":"set_node","index":1,"enabled":true}),
            ),
            ("", "manual", json!({"action":"refresh_rules"})),
            ("reconnect", "reconnect", Value::Null),
        ] {
            if action.is_null() {
                execute(cmd(args), dir).await.unwrap();
            } else {
                call(action).await.unwrap();
            }
            applied += 1;
            loop {
                let raw = execute(cmd("rules status"), dir).await.unwrap();
                let status: Value = serde_json::from_str(&raw).unwrap();
                assert!(!raw.contains("private-test-value"));
                if status["refresh"]["applied"] == applied {
                    assert_eq!(status["refresh"]["reason"], reason);
                    break;
                }
                sleep(Duration::from_millis(10)).await;
            }
        }
        execute(cmd("rules test"), dir).await.unwrap();
        call(json!({"action":"test_groups"})).await.unwrap();
        assert!(execute(cmd("rules rule 1 false"), dir).await.is_err());
        execute(Command::Disconnect, dir).await.unwrap();
    };
    tokio::select! {
        _=gateway(sock,&visible)=>panic!(),
        _=worker=>panic!(),
        result=timeout(WAIT,async{tokio::join!(control::serve(dir,&p,&opts,&mem,"fixture"),scenario).0})=>result.unwrap().unwrap(),
    }
}

#[tokio::test]
#[ignore = "requires two ephemeral authenticated gateways from test_vpn_chains.py"]
async fn chain_refresh_fixture() {
    let dir = PathBuf::from(std::env::var_os("BIFROST_DATA_DIR").unwrap()).join("vpn");
    let _lock = control::lock(&dir).unwrap();
    let mut p = profile::load(&dir, "ss-ss").unwrap();
    let worker = internet::live_policy(&mut p).await;
    let (mem, _app) = memory().await;
    let opts = options();
    tokio::select! {
        _=worker=>panic!(),
        result=timeout(Duration::from_secs(2100),control::serve(&dir,&p,&opts,&mem,"loopback-test"))=>result.unwrap().unwrap(),
    }
}

#[test]
fn private_link_mtu_boundaries_and_invalid_key_rejection() {
    let mut cfg = conf(51820);
    assert_eq!(profile::parse(&bpf(&cfg)).unwrap().mtu, 1280);
    for mtu in [1279u16, 1280, 1400, 1420, 1421] {
        cfg["endpoints"][0]["mtu"] = json!(mtu);
        let parsed = profile::parse(&bpf(&cfg));
        if !(1280..=1420).contains(&mtu) {
            assert!(parsed.is_err());
            continue;
        }
        let p = parsed.unwrap();
        assert_eq!(p.mtu, mtu);
        for inbound in [false, true] {
            let (from, to) = if inbound {
                (OTHER, LOCAL)
            } else {
                (LOCAL, OTHER)
            };
            for excess in [0, 1] {
                let bytes = udp(
                    from,
                    to,
                    123,
                    7455,
                    &vec![0; usize::from(mtu) - 28 + excess],
                );
                assert_eq!(
                    packets::Packet::parse_for(&bytes, p.ip, inbound, p.mtu).is_some(),
                    excess == 0
                );
            }
        }
    }
    cfg["endpoints"][0]["mtu"] = json!(1400);
    for secret in [
        STANDARD.encode([0u8; 32]),
        STANDARD.encode([9u8; 31]),
        "invalid-key".into(),
    ] {
        cfg["endpoints"][0]["peers"][0]["pre_shared_key"] = json!(secret);
        let err = profile::parse(&bpf(&cfg)).err().unwrap();
        assert!(!err.to_string().contains(&secret));
    }
}

#[tokio::test]
async fn preshared_key_controls_authenticated_dns() {
    for matching in [true, false] {
        let folder = tempfile::tempdir().unwrap();
        let dir = &folder.path().join("vpn");
        let (sock, _, _) = fixture().await;
        let mut cfg = conf(sock.local_addr().unwrap().port());
        let secret = STANDARD.encode([38u8; 32]);
        cfg["endpoints"][0]["peers"][0]["pre_shared_key"] = json!(secret);
        profile::prepare(dir).unwrap();
        fs::write(dir.join("profile-demo.bpf"), bpf(&cfg)).unwrap();
        let visible = AtomicBool::new(true);
        let psk = if matching { [38; 32] } else { [39; 32] };
        tokio::select! {
            _=gateway_with_key(sock,&visible,false,Some(psk),LOCAL,|_|None)=>panic!(),
            result=timeout(Duration::from_millis(if matching{4000}else{600}),execute(cmd("probe demo --resolve studio"),dir))=>{
                if matching{
                    let text=result.unwrap().unwrap();
                    assert!(!text.contains(&secret));
                    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["resolved"],json!([OTHER]));
                }else{assert!(!matches!(result,Ok(Ok(_))));}
            }
        }
    }
}

const SEPARATE: Ipv4Addr = Ipv4Addr::new(10, 88, 0, 3);
#[tokio::test]
async fn separate_wireguard_address_keeps_peer_and_dns_scope() {
    let (sock, _, _) = fixture().await;
    let mut cfg = conf(sock.local_addr().unwrap().port());
    cfg["endpoints"][0]["address"] = json!(["10.88.0.3/32"]);
    let p = profile::parse(&bpf(&cfg)).unwrap();
    assert_eq!(p.ip, SEPARATE);
    let visible = AtomicBool::new(true);
    let (mem, app) = memory().await;
    let (tx, mut rx) = watch::channel(tunnel::Status::new(&p, "private"));
    let opts = options();
    let scenario = async {
        rx.wait_for(|s| s.full_access.contains(&OTHER))
            .await
            .unwrap();
        for (from, to) in [(LOCAL, OTHER), (SEPARATE, Ipv4Addr::new(10, 88, 0, 4))] {
            let spoof = udp(from, to, 8421, 7455, b"reject");
            assert!(packets::Packet::parse(&spoof, p.ip, false).is_none());
            app.send(&spoof).await.unwrap();
        }
        app.send(&udp(SEPARATE, OTHER, 8421, 7455, b"accepted"))
            .await
            .unwrap();
        let mut buf = [0; 2048];
        let n = app.recv(&mut buf).await.unwrap();
        assert_eq!(buf[..n], udp(OTHER, SEPARATE, 7455, 8421, b"accepted"));
    };
    tokio::select! {
        _=gateway_with_key(sock,&visible,false,None,SEPARATE,|_|None)=>panic!(),
        result=tunnel::session(&p,&opts,&mem,&tx,0)=>panic!("{result:?}"),
        result=timeout(WAIT,scenario)=>result.unwrap(),
    }
    for address in [
        "10.88.0.1/32",
        "10.88.0.3/24",
        "203.0.113.3/32",
        "127.0.0.3/32",
    ] {
        cfg["endpoints"][0]["address"] = json!([address]);
        assert!(profile::parse(&bpf(&cfg)).is_err());
    }
    cfg["endpoints"][0]["address"] = json!(["10.88.0.3/32"]);
    cfg["endpoints"][0]["peers"][0]["address"] = json!("10.88.0.3");
    assert!(profile::parse(&bpf(&cfg)).is_err());
    cfg["endpoints"][0]["peers"][0]["address"] = json!("127.0.0.1");
    cfg["inbounds"] = json!([{"type":"tun","address":["172.19.1.1/30"],"auto_route":true}]);
    let err = profile::parse(&bpf(&cfg)).err().unwrap();
    assert!(err.to_string().contains("dedicated adapter"), "{err}");
}

#[tokio::test]
async fn wireguard_peer_selection_is_symmetric_and_bounded() {
    let (socket, _, _) = fixture().await;
    let mut cfg = conf(socket.local_addr().unwrap().port());
    let public = |v| STANDARD.encode(PublicKey::from(&StaticSecret::from([v; 32])).as_bytes());
    let peers = &mut cfg["endpoints"][0]["peers"];
    let mut extra = peers[0].clone();
    extra["allowed_ips"] = json!(["10.78.0.0/24"]);
    extra["public_key"] = json!(public(52));
    let mut narrow = extra.clone();
    narrow["public_key"] = json!(public(53));
    narrow["allowed_ips"] = json!(["10.78.0.128/25"]);
    *peers = json!([peers[0], extra, narrow]);
    let mut p = profile::parse(&bpf(&cfg)).unwrap();
    assert!(tunnel::pin_members(&mut p, "global").await.is_err());
    tunnel::pin_members(&mut p, "private").await.unwrap();
    assert_eq!(p.peers.owner(DNS), Some(0));
    assert_eq!(p.peers.owner(Ipv4Addr::new(10, 78, 0, 2)), Some(1));
    assert_eq!(p.peers.owner(Ipv4Addr::new(10, 78, 0, 212)), Some(2));
    assert_eq!(p.peers.owner(Ipv4Addr::new(10, 79, 0, 2)), None);
    assert_eq!(p.peers.routes(), ["10.78.0.128/25", "10.78.0.0/24"]);
    for bad in [
        "10.78.0.128/25",
        "10.78.0.1/24",
        "10.77.0.0/16",
        "10.77.0.6/32",
        "0.0.0.0/0",
        "invalid",
        "127.0.0.0/8",
    ] {
        let mut v = cfg.clone();
        v["endpoints"][0]["peers"][1]["allowed_ips"] = json!([bad]);
        assert!(profile::parse(&bpf(&v)).is_err());
    }
    let mut zero = cfg.clone();
    zero["endpoints"][0]["peers"][1]["port"] = json!(0);
    assert!(profile::parse(&bpf(&zero)).is_err());
    let mut dup = cfg.clone();
    dup["endpoints"][0]["peers"][2]["public_key"] = json!(public(52));
    assert!(profile::parse(&bpf(&dup)).is_err());
    cfg["endpoints"][0]["peers"][0]["allowed_ips"] = json!(["0.0.0.0/0"]);
    let mut wide = profile::parse(&bpf(&cfg)).unwrap();
    assert!(tunnel::pin_members(&mut wide, "private").await.is_err());
    tunnel::pin_members(&mut wide, "global").await.unwrap();
    assert_eq!(wide.peers.routes().len(), 4);
    assert_eq!(wide.peers.owner(Ipv4Addr::new(192, 0, 2, 3)), Some(0));
    assert_eq!(wide.peers.owner(Ipv4Addr::LOCALHOST), None);
    assert_eq!(wide.peers.owner(Ipv4Addr::new(10, 78, 0, 212)), Some(2));
}

#[tokio::test]
async fn wireguard_peer_independent_authenticated_return() {
    for secondary in [false, true] {
        let (server, _, _) = fixture().await;
        let mut cfg = conf(server.local_addr().unwrap().port());
        let peers = &mut cfg["endpoints"][0]["peers"];
        let mut extra = peers[0].clone();
        extra["allowed_ips"] = json!(["10.78.0.0/24"]);
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        *peers = json!([peers[0], extra]);
        let offline = usize::from(!secondary);
        peers[offline]["public_key"] =
            json!(STANDARD.encode(PublicKey::from(&StaticSecret::from([52; 32])).as_bytes()));
        peers[offline]["port"] = json!(silent.local_addr().unwrap().port());
        let mut p = profile::parse(&bpf(&cfg)).unwrap();
        tunnel::pin_members(&mut p, "private").await.unwrap();
        let (dev, app) = memory().await;
        let opts = options();
        let (tx, _rx) = watch::channel(tunnel::Status::new(&p, "fixture"));
        let visible = AtomicBool::new(true);
        let target = if secondary {
            Ipv4Addr::new(10, 78, 0, 212)
        } else {
            OTHER
        };
        let request = udp(LOCAL, target, 5432, 7455, b"peer");
        let response = udp(target, LOCAL, 7455, 5432, b"peer");
        let scenario = async {
            let mut data = [0; 256];
            for _ in 0..25 {
                app.send(&request).await.unwrap();
                if let Ok(Ok(n)) = timeout(Duration::from_millis(100), app.recv(&mut data)).await {
                    assert_eq!(&data[..n], &response);
                    return;
                }
            }
            panic!("no authenticated reply");
        };
        tokio::select! {
            r=tunnel::session(&p,&opts,&dev,&tx,0)=>panic!("{r:?}"),
            _=gateway_with_target(server,&visible,false,None,LOCAL,|_|None,target)=>panic!(),
            _=scenario=>{}
        }
    }
}

#[test]
fn explicit_tls_errors_and_managed_sync_boundaries() {
    for (field, value) in [
        ("utls", json!({"enabled":true,"fingerprint":"chrome"})),
        ("insecure", json!(true)),
    ] {
        let mut cfg = json!({"outbounds":[{"type":"hysteria2","server":"localhost","server_port":443,"password":"fixture","tls":{"enabled":true}}]});
        cfg["outbounds"][0]["tls"][field] = value;
        assert!(profile::parse(&bpf(&cfg))
            .err()
            .unwrap()
            .to_string()
            .contains(field));
    }
    let mut cfg = conf(1234);
    cfg["endpoints"][0]["peers"][0]["allowed_ips"] = json!(["0.0.0.0/0"]);
    let p = profile::parse(&bpf(&cfg)).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("vpn");
    profile::prepare(&dir).unwrap();
    cfg["dns"] = json!({"final":"private-dns"});
    fs::write(profile::path(&dir, "sync").unwrap(), bpf(&cfg)).unwrap();
    assert!(internet::sync::State::open(&dir, "sync", &p).is_err());
}

#[tokio::test]
async fn wireguard_peer_retry_resets_primary_status() {
    let mut cfg = conf(1234);
    let mut extra = cfg["endpoints"][0]["peers"][0].clone();
    extra["public_key"] =
        json!(STANDARD.encode(PublicKey::from(&StaticSecret::from([56; 32])).as_bytes()));
    extra["allowed_ips"] = json!(["10.78.0.0/24"]);
    cfg["endpoints"][0]["peers"]
        .as_array_mut()
        .unwrap()
        .push(extra);
    let mut p = profile::parse(&bpf(&cfg)).unwrap();
    p.host = "0.0.0.0".into();
    let options = options();
    let (dev, app) = memory().await;
    let (tx, mut rx) = watch::channel(tunnel::Status::new(&p, "test"));
    let scenario = async {
        rx.changed().await.unwrap();
        assert_eq!(rx.borrow().state, "reconnecting");
        assert_eq!(rx.borrow().reconnects, 1);
        app.send(&[]).await.unwrap();
    };
    let (r, ()) = timeout(WAIT, async {
        tokio::join!(tunnel::session(&p, &options, &dev, &tx, 0), scenario)
    })
    .await
    .unwrap();
    assert_eq!(r.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
}
