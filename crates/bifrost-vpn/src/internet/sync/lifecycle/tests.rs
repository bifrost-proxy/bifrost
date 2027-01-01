use super::*;
use crate::tests::*;
use bifrost_proxy::vpn_egress::sync_packet;
use std::sync::atomic::{AtomicBool, Ordering};

fn state(dir: &Path, cfg: &Value) -> State {
    let bytes = bpf(cfg);
    fs::write(profile::path(dir, "demo").unwrap(), &bytes).unwrap();
    State::open(dir, "demo", &profile::parse(&bytes).unwrap())
        .unwrap()
        .unwrap()
}
fn private(port: u16) -> Value {
    let mut cfg = conf(port);
    cfg["dns"] = json!({"servers":[{"type":"udp","tag":"private-dns","server":"10.77.0.1","server_port":53,"detour":"private-network"}],"final":"private-dns"});
    cfg
}
fn version(p: &profile::Profile) -> Version {
    Version {
        generation: 5,
        snapshot: Snapshot {
            profile: Value::Null,
            peer: p.keys.as_ref().map(|(key, _)| {
                STANDARD.encode(boringtun::x25519::PublicKey::from(key).as_bytes())
            }),
            gateway_port: None,
            wireguard_port: None,
            keepalive: Some(16),
            sources: Value::Null,
        },
    }
}
fn manifest(v: &Version, mode: Mode) -> Manifest {
    Manifest {
        mode,
        instance: "wireguard/demo".into(),
        generation: v.generation,
        interval_seconds: 60,
        digest: wire::digest(&serde_json::to_vec(&v.snapshot).unwrap()),
    }
}
#[tokio::test]
async fn profile_sync_real_wireguard_trial_and_recovery() {
    let root = tempfile::tempdir().unwrap();
    let dir = &root.path().join("vpn");
    profile::prepare(dir).unwrap();
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let cfg = private(sock.local_addr().unwrap().port());
    let st = state(dir, &cfg);
    let p = st.assemble(None, false).unwrap();
    let mut v = version(&p);
    v.snapshot.wireguard_port = Some(p.port);
    let m = manifest(&v, Mode::Full);
    let visible = AtomicBool::new(true);
    let received = AtomicBool::new(false);
    let lookup = |q: &Request| {
        Some(match q {
            Request::Manifest => serde_json::to_vec(&m).unwrap(),
            Request::Snapshot(5) => serde_json::to_vec(&v.snapshot).unwrap(),
            Request::Receipt(r) => {
                assert_eq!(r.active, 5);
                received.store(true, Ordering::Relaxed);
                b"{}".to_vec()
            }
            _ => panic!(),
        })
    };
    let (dev, _) = memory().await;
    let config = ModeConfig {
        mode: "private",
        direct: vec![],
    };
    let rt = config.prepare(p, None).await.unwrap();
    let opts = options();
    // Keep the full gateway and client futures off the same test thread's
    // stack. The fixture drives both peers together, unlike a deployed client.
    let gateway = Box::pin(gateway_with_sync(sock, &visible, false, lookup));
    let client = Box::pin(st.run(
        config,
        rt,
        dir,
        &opts,
        std::slice::from_ref(&dev),
        "fixture",
    ));
    tokio::select! {
        _=gateway=>panic!(),
        r=client=>panic!("{r:?}"),
        _=sleep(Duration::from_secs(15))=>panic!("no receipt"),
        _=async{
            loop{
                let s=wait_state(dir,"connected").await;
                if received.load(Ordering::Relaxed) && s["profile_sync"]["phase"]=="applied" {break}
                sleep(Duration::from_millis(40)).await;
            }
        }=>{}
    }
    let mut st = state(dir, &cfg);
    assert_eq!(st.saved.generation(), 5);
    assert_eq!(
        st.assemble(st.saved.active.as_ref(), false)
            .unwrap()
            .keepalive,
        Some(16)
    );
    for wrong in [
        Manifest {
            generation: 1,
            ..m.clone()
        },
        Manifest {
            mode: Mode::Off,
            ..m.clone()
        },
        Manifest {
            instance: "other".into(),
            ..m.clone()
        },
    ] {
        assert!(st.saved.observe(&wrong).is_err());
    }
    let dest = profile::path(dir, "demo").unwrap();
    fs::write(&dest, bpf(&private(1))).unwrap();
    assert!(State::open(dir, "demo", &st.assemble(None, false).unwrap()).is_err());
    remove(&dest).unwrap();
    assert!(!st.path.exists());
}
async fn answer_pipe(p: &profile::Profile, m: &Manifest, v: &Version) {
    let pipe = p.channel.as_ref().unwrap();
    while let Some(b) = pipe.next().await {
        let packet = sync_packet::reply(&b, p.ip, |q| {
            Some(match q {
                Request::Manifest => serde_json::to_vec(m).unwrap(),
                Request::Snapshot(_) => serde_json::to_vec(&v.snapshot).unwrap(),
                Request::Receipt(_) => b"{}".to_vec(),
            })
        })
        .unwrap();
        pipe.accept(&packet);
    }
}
#[tokio::test]
async fn profile_sync_modes_rejection_and_rollback() {
    let root = tempfile::tempdir().unwrap();
    let mut st = state(root.path(), &private(3101));
    let mut p = st.assemble(None, false).unwrap();
    let mut t = Transport::Private(PrivateTransport::attach(&mut p));
    let mut v = version(&p);
    let config = ModeConfig {
        mode: "private",
        direct: vec![],
    };
    v.snapshot.peer = None;
    for (mode, phase) in [
        (Mode::Off, "off"),
        (Mode::RulesOnly, "rules_only"),
        (Mode::Full, "rejected"),
        (Mode::Full, "rejected"),
    ] {
        if st.saved.isolated.is_none() {
            v.generation += 1
        }
        let m = manifest(&v, mode);
        tokio::select! {
            _=answer_pipe(&p,&m,&v)=>panic!(),
            r=st.check(&config,&p,None,&mut t)=>assert!(r.unwrap().is_none())
        }
        assert_eq!(serde_json::to_value(&st.status).unwrap()["phase"], phase);
    }
    v.generation += 1;
    let mut m = manifest(&v, Mode::Full);
    m.digest = "f".repeat(64);
    tokio::select! {
        _=answer_pipe(&p,&m,&v)=>panic!(),
        r=st.check(&config,&p,None,&mut t)=>assert!(r.is_err())
    }
    st.saved.pending = Some(m.generation);
    m.generation += 1;
    let mut trial = Some(v.clone());
    tokio::select! {
        _=answer_pipe(&p,&m,&v)=>panic!(),
        r=st.watch(&config,&p,None,t,&mut trial)=>assert!(matches!(r,Step::Rollback))
    }
    assert_eq!(st.saved.generation(), 0);
    assert_eq!(st.saved.receipt.unwrap().outcome, Outcome::RolledBack);
}
#[tokio::test]
async fn profile_sync_gateway_pins_identity_and_preflights() {
    let root = tempfile::tempdir().unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let cfg = json!({"inbounds":[{"type":"tun","address":"172.19.23.1/30","mtu":1394}],"outbounds":[{"type":"shadowsocks","tag":"gateway","server":"127.0.0.1","server_port":99,"method":"2022-blake3-aes-128-gcm","password":STANDARD.encode([1;16])}],"route":{"rule_set":[{"tag":"one","type":"remote","format":"source","url":"http://rules.bifrost.invalid/v1/rules?x=1"}]}});
    let mut st = state(root.path(), &cfg);
    let p = st.assemble(None, false).unwrap();
    let mut v = version(&p);
    v.snapshot.gateway_port = Some(port);
    v.snapshot.profile = json!({"outbounds":[],"route":{"final":"gateway","rule_set":[]}});
    v.snapshot.sources = cfg["route"]["rule_set"].clone();
    assert!(st.assemble(Some(&v), true).is_ok());
    let candidate = st.assemble(Some(&v), false).unwrap();
    assert_eq!(candidate.plan.adapters[0].mtu, 1394);
    assert_eq!(candidate.gateway.as_ref().unwrap().port, port);
    let config = ModeConfig {
        mode: "smart",
        direct: vec![],
    };
    let rt = config.prepare(candidate, Some(&p)).await.unwrap();
    refresh(&rt.p, rt.exit.as_ref().unwrap()).await.unwrap();
    let mut pinned = st.assemble(Some(&v), false).unwrap();
    pinned.uplink = rt.p.uplink;
    assert!(config
        .prepare(st.assemble(Some(&v), false).unwrap(), Some(&pinned))
        .await
        .is_ok());
    v.snapshot.sources = json!([]);
    st.commit(v.clone()).unwrap();
    let mut pipe_p = st.assemble(Some(&v), false).unwrap();
    let mut t = Transport::Private(PrivateTransport::attach(&mut pipe_p));
    for mode in [Mode::Full, Mode::RulesOnly, Mode::Off] {
        v.generation += 1;
        let m = manifest(&v, mode);
        tokio::select! {
            _=answer_pipe(&pipe_p,&m,&v)=>panic!(),
            r=st.check(&config,&rt.p,rt.exit.as_ref(),&mut t)=>assert!(r.unwrap().is_none())
        }
    }
    assert_eq!(st.saved.rules, Some(json!([])));
    assert_eq!(st.saved.generation(), 6);
    assert!(st.assemble(st.saved.active.as_ref(), false).is_ok());
    v.generation += 1;
    v.snapshot.gateway_port = Some(port);
    drop(listener);
    let m = manifest(&v, Mode::Full);
    tokio::select! {
        _=answer_pipe(&pipe_p,&m,&v)=>panic!(),
        r=st.check(&config,&rt.p,rt.exit.as_ref(),&mut t)=>assert!(r.unwrap().is_none())
    }
    assert_eq!(st.saved.outcome, Some(Outcome::RolledBack));
    v.snapshot.profile["outbounds"] = json!([{"type":"trojan"}]);
    assert!(st.assemble(Some(&v), false).is_err());
    v.snapshot.profile["outbounds"] = json!([]);
    v.snapshot.profile["route"] = json!(1);
    assert!(st.assemble(Some(&v), true).is_err());
}

#[tokio::test]
async fn profile_sync_recovers_invalid_startup_and_keeps_auth_boundary() {
    let root = tempfile::tempdir().unwrap();
    let mut st = state(root.path(), &private(4321));
    let p = st.assemble(None, false).unwrap();
    let mut v = version(&p);
    let config = ModeConfig {
        mode: "private",
        direct: vec![],
    };
    st.commit(v.clone()).unwrap();
    v.snapshot.wireguard_port = Some(0);
    v.generation += 1;
    st.saved.observe(&manifest(&v, Mode::Full)).unwrap();
    st.saved.previous = st.saved.active.replace(v);
    let rt = st.start(&config).await.unwrap();
    assert_eq!(rt.p.port, 4321);
    assert_eq!(st.saved.generation(), 5);
    assert_eq!(st.saved.isolated, Some(6));
    assert!(st
        .connect(
            root.path(),
            &options(),
            "private",
            vec!["10.0.0.0/8".parse().unwrap()]
        )
        .await
        .is_err());
}

#[tokio::test]
async fn profile_sync_legacy_and_retry_keep_current_state() {
    let root = tempfile::tempdir().unwrap();
    let mut st = state(root.path(), &private(3101));
    let config = ModeConfig {
        mode: "private",
        direct: vec![],
    };
    for phase in ["legacy", "retrying"] {
        let mut p = st.assemble(None, false).unwrap();
        let t = Transport::Private(PrivateTransport::attach(&mut p));
        let v = version(&p);
        let mut m = manifest(&v, Mode::Full);
        m.interval_seconds = 1;
        let mut trial = None;
        tokio::select! {
            _=answer_pipe(&p,&m,&v)=>panic!(),
            _=st.watch(&config,&p,None,t,&mut trial)=>panic!(),
            _=sleep(Duration::from_millis(70))=>{}
        }
        assert_eq!(serde_json::to_value(&st.status).unwrap()["phase"], phase);
        st.saved.observe(&manifest(&v, Mode::Full)).unwrap();
    }
}

// Portable guest check. Only the adapter is replaced. All requests use the
// actual CLI listener and encrypted clients, including the trial and rollback.
#[tokio::test]
#[ignore = "requires BIFROST_BIN and curl, loopback only"]
async fn profile_sync_five_listeners() {
    use std::process::{Command, Stdio};
    let bin = fs::canonicalize(std::env::var("BIFROST_BIN").unwrap()).unwrap();
    let root = tempfile::tempdir().unwrap();
    let mut ports = std::collections::HashSet::new();
    let mut free = || loop {
        let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = tcp.local_addr().unwrap();
        if addr.port() != 9900
            && ports.insert(addr.port())
            && std::net::UdpSocket::bind(addr).is_ok()
        {
            break addr.port();
        }
    };
    let port = free();
    let mut cmd = tokio::process::Command::new(bin);
    cmd.kill_on_drop(true)
        .current_dir(root.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", root.path())
        .env("BIFROST_DATA_DIR", root.path().join("data"))
        .env("BIFROST_DISABLE_TRAY", "1")
        .env("BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL", "1")
        .env("BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER", "1")
        .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1")
        .env("BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL", r#"{"rules":[]}"#)
        .args([
            "start",
            "--port",
            &port.to_string(),
            "--host",
            "127.0.0.1",
            "--access-mode",
            "local_only",
            "--no-system-proxy",
            "--no-intercept",
            "--skip-cert-check",
            "--vpn",
            "--vpn-bind",
            "127.0.0.1",
        ]);
    for flag in [
        "--https",
        "--ss-port",
        "--tuic-port",
        "--hysteria2-port",
        "--wireguard-port",
        "--trojan-port",
    ] {
        cmd.arg(flag).arg(free().to_string());
    }
    // The Windows resolver needs SystemRoot to locate the hosts file.
    #[cfg(windows)]
    cmd.env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
        .env("TEMP", root.path())
        .env("TMP", root.path());
    let mut server = cmd.spawn().unwrap();
    let api = |suffix: &str, body: Value| {
        let mut curl = Command::new("curl");
        curl.args([
            "-q",
            "-fs",
            "--max-time",
            "5",
            "--noproxy",
            "*",
            "-H",
            "Content-Type: application/json",
        ]);
        if !body.is_null() {
            curl.arg("--data-binary").arg(body.to_string());
        }
        let out = curl
            .arg(format!(
                "http://127.0.0.1:{port}/_bifrost/api/policy{suffix}"
            ))
            .output()
            .unwrap();
        serde_json::from_slice::<Value>(&out.stdout).unwrap_or_default()
    };
    timeout(Duration::from_secs(25), async {
        while api("/devices", Value::Null)["listeners"]
            .as_array()
            .is_none_or(|a| a.len() != 5)
        {
            if let Some(status) = server.try_wait().unwrap() {
                panic!("gateway exited {status}");
            }
            sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap();
    for proto in ["ss", "trojan", "hysteria2", "tuic", "wireguard"] {
        let private = proto == "wireguard";
        let rev = api("/devices", Value::Null)["revision"].clone();
        let created = api(
            "/devices",
            if private {
                json!({"action":"create_private_wireguard","revision":rev,"name":proto})
            } else {
                json!({"action":"create","revision":rev,"name":proto,"protocol":proto,"target":"auto"})
            },
        );
        let row = created["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["managed"] == true && r["name"] == proto)
            .unwrap();
        let bundle = api(
            "/devices",
            json!({"action":if private{"export_private_wireguard"}else{"export"},"id":row["id"],"revision":created["revision"],"host":"127.0.0.1"}),
        );
        let dir = &root.path().join(proto);
        profile::prepare(dir).unwrap();
        fs::write(
            profile::path(dir, "demo").unwrap(),
            STANDARD.decode(bundle["bpf"].as_str().unwrap()).unwrap(),
        )
        .unwrap();
        let p = profile::load(dir, "demo").unwrap();
        let mut good = 0;
        for phase in ["applied", "rolled_back"] {
            let template = if phase == "applied" {
                json!({"keepalive":13,"final_outbound":"gateway"})
            } else if private {
                json!({"wireguard_port":free()})
            } else {
                json!({"gateway_port":free()})
            };
            let rev = api("", Value::Null)["revision"].clone();
            let published = api(
                "",
                json!({"action":"publish","revision":rev,"document":{"profile_sync":{"mode":"full","template":template}}}),
            );
            let generation =
                published["revision"].as_u64().unwrap() + created["revision"].as_u64().unwrap();
            if phase == "applied" {
                good = generation
            }
            let mut st = State::open(dir, "demo", &p).unwrap().unwrap();
            let config = ModeConfig {
                mode: if private { "private" } else { "profile" },
                direct: vec![],
            };
            let rt = st.start(&config).await.unwrap();
            let (dev, _app) = memory().await;
            let opts = options();
            tokio::select! {
                r=st.run(config,rt,dir,&opts,std::slice::from_ref(&dev),"memory")=>panic!("{r:?}"),
                _=sleep(Duration::from_secs(45))=>panic!("{proto} {phase} timed out"),
                _=async{
                    loop{
                        sleep(Duration::from_millis(150)).await;
                        let stats=api("/stats",Value::Null);
                        let receipt=&stats["profile_sync"][format!("{proto}/{}",row["id"].as_str().unwrap())];
                        if receipt["target"]==generation && receipt["outcome"]==phase{
                            assert_eq!(receipt["active"],good);
                            break
                        }
                    }
                }=>{}
            }
            assert_eq!(
                State::open(dir, "demo", &p)
                    .unwrap()
                    .unwrap()
                    .saved
                    .generation(),
                good
            );
            println!("PASS {proto} {phase} target={generation} active={good}");
        }
    }
    server.kill().await.unwrap();
}
