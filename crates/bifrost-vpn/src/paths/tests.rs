use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn node(tag: &str) -> Value {
    json!({"type":"shadowsocks","tag":tag,"server":"127.0.0.1","server_port":3030,"method":"aes-256-gcm","password":"private-test-value"})
}
fn config() -> Value {
    let mut b = node("B");
    b["detour"] = json!("A");
    json!({"outbounds":[node("A"),b,
        {"type":"selector","tag":"main","outbounds":["A","B","auto"],"default":"B","interrupt_exist_connections":true},
        {"type":"direct","tag":"local"},
        {"type":"urltest","tag":"auto","outbounds":["A","local"],"interval":"5m"}],
        "route":{"final":"main","rules":[{"domain":"local.test","outbound":"local"},{"domain":"deny.test","action":"reject"}]}})
}
fn parse(v: Value) -> io::Result<profile::Profile> {
    profile::parse(&serde_json::to_vec(&v)?)
}

#[tokio::test]
async fn routes_switch_without_reinstalling_adapter() {
    let p = parse(config()).unwrap();
    let plan = p.plan;
    let g = &plan.paths;
    g.prepare().await.unwrap();
    g.prepare().await.unwrap();
    let mut r = g.route(2).unwrap();
    assert_eq!(r.path, [0, 1]);
    let c = g.client(&r).await.unwrap();
    assert!(Arc::ptr_eq(&g.client(&r).await.unwrap(), &c));
    let snap = plan.load(&c).await.unwrap();
    let t = policy::Target {
        name: "local.test",
        network: "tcp",
        addr: "127.0.0.1:8080".parse().unwrap(),
        query: "",
        inbound: "",
        process: "",
        source: None,
        protocol: "",
    };
    assert_eq!(plan.decide(&snap, &t), Some(policy::Decision::Direct));
    plan.change("/rules/rule/0/false").unwrap();
    assert_eq!(plan.decide(&snap, &t), Some(policy::Decision::Via(2)));
    plan.change("/rules/rule/0/true").unwrap();
    assert_eq!(plan.decide(&snap, &t), Some(policy::Decision::Direct));
    plan.change("/rules/select/2/0").unwrap();
    timeout(Duration::from_secs(1), r.interrupted())
        .await
        .unwrap();
    assert_eq!(g.route(2).unwrap().path, [0]);
    plan.change("/rules/select/2/4").unwrap();
    assert_eq!(g.route(2).unwrap().path, [0]);
    plan.change("/rules/node/0/false").unwrap();
    assert!(g.route(1).is_err());
    plan.change("/rules/node/0/true").unwrap();
    plan.change("/rules/test").unwrap();
    plan.change("/rules/refresh").unwrap();
    for path in [
        "/rules/unknown",
        "/rules/rule/1/false",
        "/rules/rule/0/no",
        "/rules/rule/3/true",
        "/rules/node/2/false",
        "/rules/select/2/3",
        "/rules/select/4/0",
        "/rules/select/0/1",
    ] {
        assert!(plan.change(path).is_err(), "{path}")
    }
    assert_eq!(plan.report()["outbounds"][1]["detour"], 0);
    assert!(!plan.report().to_string().contains("private-test-value"));
    assert_eq!(plan.report()["refresh"]["pending"], true);
}
#[test]
fn invalid_graphs_and_intervals_are_rejected() {
    for (path, value) in [
        ("/outbounds/1/tag", json!("A")),
        ("/outbounds/1/detour", json!("B")),
        ("/outbounds/1/detour", json!("main")),
        ("/outbounds/1/detour", json!("missing")),
        ("/outbounds/2/default", json!("local")),
        ("/outbounds/2/outbounds", json!([])),
        ("/outbounds/2/outbounds", json!(["A", "A"])),
        ("/outbounds/4/interval", json!("1d")),
        ("/outbounds/4/interval", json!("0s")),
        ("/outbounds/4/interval", json!("1x")),
        ("/outbounds/0/type", json!("vmess")),
    ] {
        let mut cfg = config();
        *cfg.pointer_mut(path).unwrap() = value;
        assert!(parse(cfg).is_err(), "{path}");
    }
    let mut cfg = config();
    cfg["outbounds"][2]["interval"] = json!("1m");
    assert!(parse(cfg).is_err());
    let mut cfg = config();
    cfg["outbounds"][4]["default"] = json!("A");
    assert!(parse(cfg).is_err());
    let mut cfg = config();
    cfg["outbounds"][4]["url"] = json!("file:///bad");
    assert!(parse(cfg).is_err());
    assert!(Graph::parse(&vec![node("test"); 257]).is_err());
    assert_eq!(
        duration("1h30m500ms").unwrap(),
        Duration::from_millis(5400500)
    );
    assert!(duration("bad-duration").is_err());
    let mut cfg = config();
    cfg["route"]["rule_set"] = json!([{"type":"remote","format":"source","tag":"subscription","url":"http://rules.bifrost.invalid/v1/rules?demo","update_interval":"bad-duration"}]);
    assert!(parse(cfg).is_err());
}
#[tokio::test]
async fn real_http_probe_selects_a_responsive_member() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut cfg = config();
    cfg["outbounds"][4]["url"] = json!(format!("http://{addr}/health"));
    let p = parse(cfg).unwrap();
    let g = &p.plan.paths;
    g.prepare().await.unwrap();
    g.enable(0, false).unwrap();
    let serve = async {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut data = [0; 500];
        let n = s.read(&mut data).await.unwrap();
        assert!(data[..n].starts_with(b"GET /health "));
        s.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
    };
    let run = async {
        let updates = &p.plan.updates;
        tokio::select! {
            _=g.probes(routes::uplink(addr).unwrap(),updates)=>unreachable!(),
            _=async{tokio::join!(serve,updates.next())}=>{}
        }
    };
    timeout(Duration::from_secs(4), run).await.unwrap();
    assert!(g.route(4).unwrap().path.is_empty());
    assert!(g.report()[3]["latency_ms"].is_number());
}

#[tokio::test]
async fn subscription_references_are_bound_to_their_own_outbounds() {
    let mut cfg = config();
    cfg["http_clients"] = json!([{"tag":"updates","detour":"A"}]);
    cfg["route"]["rule_set"] = json!([{"type":"remote","format":"source","tag":"feed","http_client":"updates","url":"http://rules.bifrost.invalid/v1/rules?demo","update_interval":"1h"}]);
    let p = parse(cfg.clone()).unwrap();
    assert_eq!(p.gateway.unwrap().tag, "B");
    let plan = p.plan;
    let g = &plan.paths;
    g.prepare().await.unwrap();
    let path = g.route(plan.default_index()).unwrap();
    assert_eq!(g.tags(&path), ["A", "B"]);
    let client = g.client(&path).await.unwrap();
    plan.change("/rules/node/0/false").unwrap();
    assert!(plan.load(&client).await.is_err());
    assert_eq!(plan.report()["feeds"][0]["update_interval"], "1h");
    assert_eq!(plan.report()["interval_seconds"], 900);
    for reference in ["local", "unavailable"] {
        cfg["http_clients"][0]["detour"] = json!(reference);
        assert!(parse(cfg.clone()).is_err());
    }
    cfg["http_clients"] = json!([]);
    assert!(parse(cfg).is_err());
}

#[tokio::test]
async fn live_gateway_updates_keep_the_original_address_and_interface() {
    let old = parse(config()).unwrap();
    let mut cfg = config();
    cfg["outbounds"][0]["server_port"] = json!(4040);
    let trial = parse(cfg.clone()).unwrap();
    let pinned = &trial.plan.paths;
    pinned.pin(&old.plan.paths, 42).unwrap();
    let servers = pinned.servers.get().unwrap();
    assert_eq!(servers[0], Some(("127.0.0.1:4040".parse().unwrap(), 42)));
    assert_eq!(servers[1], Some(("127.0.0.1:3030".parse().unwrap(), 42)));
    assert!(servers[2..].iter().all(Option::is_none));
    assert!(pinned.pin(&old.plan.paths, 19).is_err());

    old.plan.paths.prepare().await.unwrap();
    let prepared = parse(cfg.clone()).unwrap();
    prepared.plan.paths.pin(&old.plan.paths, 42).unwrap();
    let (dst, index) = prepared.plan.paths.servers.get().unwrap()[0].unwrap();
    assert_eq!(dst.port(), 4040);
    assert_eq!(index, routes::uplink(dst).unwrap());
    cfg["outbounds"][0]["server"] = json!("192.0.2.99");
    assert!(parse(cfg)
        .unwrap()
        .plan
        .paths
        .pin(&old.plan.paths, 42)
        .is_err());
    let direct = parse(json!({"outbounds":[{"type":"direct","tag":"A"}]})).unwrap();
    let fresh = parse(config()).unwrap();
    assert!(fresh.plan.paths.pin(&direct.plan.paths, 42).is_err());
    assert!(fresh.plan.paths.servers.get().is_none());
    let mut invalid = Route::default();
    invalid.path.push(3);
    assert!(pinned.client(&invalid).await.is_err());
    assert!(pinned.route(usize::MAX).is_err());
}

#[tokio::test]
async fn preview_distinguishes_live_process_rules_and_selected_gateway_paths() {
    let dst = "192.0.2.1:80".parse().unwrap();
    let mut direct = parse(json!({"outbounds":[{"type":"direct","tag":"one"}]})).unwrap();
    let out = internet::preview(&mut direct, dst, "test.invalid", "tcp")
        .await
        .unwrap();
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["route"], "Direct");
    let mut live=parse(json!({"outbounds":[{"type":"direct","tag":"one"}],"route":{"rules":[{"process_name":"curl","action":"reject"}]}})).unwrap();
    let err = internet::preview(&mut live, dst, "test.invalid", "tcp")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("process_name"));
    let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg = config();
    for i in 0..2 {
        cfg["outbounds"][i]["server_port"] = json!(socket.local_addr().unwrap().port());
    }
    for (domain, expected) in [
        ("test.invalid", json!(["A", "B"])),
        ("deny.test", json!([])),
    ] {
        let mut p = parse(cfg.clone()).unwrap();
        let out = internet::preview(&mut p, dst, domain, "tcp").await.unwrap();
        let v: Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["path"], expected);
        if domain == "deny.test" {
            assert_eq!(v["route"], "Reject");
        }
    }
}
