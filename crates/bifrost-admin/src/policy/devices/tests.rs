use super::*;
use http_body_util::Full;
use hyper::body::Bytes;

fn setup(dir: &Path) -> Arc<Center> {
    let center = Arc::new(Center::open(dir));
    for p in ["tuic", "hysteria2", "trojan", "ss", "wireguard"] {
        let ep = match p {
            "wireguard" => Endpoint::Wireguard {
                public_key: "public".into(),
                reserved: vec![[10, 77, 0, 2].into()],
            },
            "ss" => Endpoint::Shadowsocks {
                method: "2022-blake3-aes-128-gcm".into(),
                identity: "identity".into(),
            },
            _ => Endpoint::Tls {
                name: "vpn.test".into(),
                ca: "certificate".into(),
            },
        };
        center.devices.attach(
            p,
            8000,
            ep,
            vec![("phone".into(), "private-bootstrap".into())],
        );
    }
    center
}

async fn request(center: &Arc<Center>, method: Method, body: String, status: StatusCode) -> Value {
    let req = Request::builder()
        .method(method)
        .body(Full::new(Bytes::from(body)))
        .unwrap();
    let r = handle(req, center.clone()).await;
    assert_eq!(r.status(), status);
    if status == StatusCode::OK {
        assert_eq!(r.headers()["cache-control"], "no-store");
    }
    serde_json::from_slice(&r.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

fn apply(c: &Center, mut command: Value) -> Result<Value, String> {
    command["revision"] = json!(c.devices.state.read().store.revision);
    c.devices_api(Some(serde_json::from_value(command).unwrap()))
}

#[tokio::test]
async fn five_protocol_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let center = setup(dir.path());
    center.publish(0, super::super::tests::fixture()).unwrap();
    let mut changes = center.devices.subscribe();
    for protocol in ["tuic", "hysteria2", "wireguard", "trojan", "ss"] {
        let result = apply(
            &center,
            json!({"action":"create","name":"手机","target":"auto","protocol":protocol}),
        )
        .unwrap();
        changes.changed().await.unwrap();
        assert!(!result.to_string().contains("private-bootstrap"));
        let account = center.devices.accounts(protocol).pop().unwrap();
        assert_eq!(account.secret.len(), if protocol == "ss" { 24 } else { 44 });
        assert!(!result.to_string().contains(&account.secret));
        let id = &account.id;
        assert_eq!(
            center.devices.device_name(protocol, id).as_deref(),
            Some("手机")
        );
        assert_eq!(center.devices.device_name("unknown", id), None);
        let export = json!({"action":"export","id":id,"host":"vpn.test"});
        let p = apply(&center, export.clone()).unwrap();
        let cfg = &p["config"];
        assert_eq!(cfg["route"]["final"], "DIRECT");
        assert_eq!(cfg["route"]["rule_set"].as_array().unwrap().len(), 15);
        assert!(p["frames"].as_array().unwrap().len() > 1);
        assert!(cfg.to_string().contains(&account.secret));
        assert!(!cfg.to_string().contains("private-bootstrap"));
        if protocol == "wireguard" {
            assert_eq!(cfg["endpoints"][0]["address"][0], "10.77.0.3/32");
            let alias = center.devices.accounts("tuic").pop().unwrap();
            assert!(alias.rules_only);
            assert_ne!(alias.secret, account.secret);
            assert_eq!(cfg["http_clients"][0]["detour"], "rules-only");
            assert_eq!(cfg["outbounds"][1]["password"], alias.secret);
        } else if protocol == "ss" {
            assert_eq!(
                cfg["outbounds"][1]["password"],
                format!("identity:{}", account.secret)
            );
        } else {
            assert_eq!(cfg["outbounds"][1]["tls"]["certificate"], "certificate");
        }
        let connection = account.connect("127.0.0.1:443".parse().unwrap());
        connection.record(20, 50);
        let list = request(&center, Method::GET, String::new(), StatusCode::OK).await;
        let row = list["rows"].as_array().unwrap().last().unwrap();
        assert_eq!(row["online"], true);
        assert_eq!(row["down"], 50);
        assert_eq!(row["up"], 20);
        assert_eq!(row["ip"], "127.0.0.1");
        drop(connection);
        let explain = || {
            center
                .execute(Action::Explain {
                    protocol: protocol.into(),
                    user: id.clone(),
                    host: "example.org".into(),
                })
                .unwrap()
        };
        assert_eq!(explain()["target"], "sg");
        apply(
            &center,
            json!({"action":"edit","id":id,"name":"tablet","target":"direct"}),
        )
        .unwrap();
        assert_eq!(explain()["target"], "direct");
        assert_eq!(
            setup(dir.path())
                .devices
                .accounts(protocol)
                .last()
                .unwrap()
                .secret,
            account.secret
        );
        apply(&center, json!({"action":"rotate","id":id})).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(1), account.revoked())
            .await
            .unwrap();
        assert_ne!(apply(&center, export.clone()).unwrap()["config"], *cfg);
        apply(&center, json!({"action":"enable","id":id,"enabled":false})).unwrap();
        assert!(apply(&center, export.clone()).is_err());
        assert_eq!(explain()["target"], "deny");
        assert_eq!(setup(dir.path()).devices.accounts(protocol).len(), 1);
        apply(&center, json!({"action":"enable","id":id,"enabled":true})).unwrap();
        assert!(apply(
            &center,
            json!({"action":"export","id":id,"host":"user@host"})
        )
        .is_err());
        apply(&center, json!({"action":"delete","id":id})).unwrap();
        assert!(apply(&center, export).is_err());
        assert_eq!(center.devices.accounts(protocol).len(), 1);
        assert!(!std::fs::read_to_string(dir.path().join("policies.json"))
            .unwrap()
            .contains(&account.secret));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(dir.path().join("devices.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[tokio::test]
async fn invalid_and_conflicting_updates_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());
    let create =
        json!({"action":"create","revision":0,"protocol":"tuic","name":"phone","target":"auto"});
    request(&c, Method::POST, create.to_string(), StatusCode::OK).await;
    request(&c, Method::POST, create.to_string(), StatusCode::CONFLICT).await;
    request(&c, Method::POST, "{}".into(), StatusCode::BAD_REQUEST).await;
    request(
        &c,
        Method::POST,
        "x".repeat(4097),
        StatusCode::PAYLOAD_TOO_LARGE,
    )
    .await;
    request(
        &c,
        Method::PUT,
        String::new(),
        StatusCode::METHOD_NOT_ALLOWED,
    )
    .await;
    for (field, bad) in [("protocol", "bad"), ("name", "  "), ("target", "unknown")] {
        let mut doc = create.clone();
        doc[field] = json!(bad);
        assert!(apply(&c, doc).is_err());
    }
    let id = c.devices.accounts("tuic").pop().unwrap().id;
    let bootstrap = json!({"action":"delete","id":"phone"});
    assert!(apply(&c, bootstrap).is_err());
    let mut state = c.devices.state.write();
    state.listeners.remove("tuic");
    assert!(state.listener("wireguard").is_err());
    drop(state);
    assert!(c.devices.accounts("tuic").is_empty());
    assert!(apply(&c, json!({"action":"rotate","id":id})).is_err());
    std::fs::write(dir.path().join("devices.json"), "{").unwrap();
    assert!(setup(dir.path()).devices_api(None).is_err());
    assert_eq!(
        Document::default().decide_target("missing", "host").target,
        "deny"
    );
}

#[test]
fn local_admin_origin() {
    for (host, origin, expected) in [
        ("127.0.0.1:8888", "http://127.0.0.1:8888", true),
        ("127.0.0.1:8888", "https://127.0.0.1:8888", true),
        ("127.0.0.1:8888", "tauri://localhost", true),
        ("127.0.0.1:8888", "http://tauri.localhost", true),
        ("127.0.0.1:8888", "https://tauri.localhost", true),
        ("localhost", "http://localhost", true),
        ("localhost", "http://example.com", false),
        ("example.com", "http://example.com", false),
        ("bad host", "null", false),
        ("127.0.0.1:8888", "", false),
    ] {
        let req = Request::builder()
            .method(Method::POST)
            .header("Host", host)
            .header("Origin", origin)
            .header("Content-Type", "application/json; charset=utf-8")
            .body(())
            .unwrap();
        assert_eq!(local_request(&req), expected);
    }
    assert!(!local_request(&Request::new(())));

    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());
    assert!(!c.devices.accounts("tuic").is_empty());
    c.devices.detach("tuic");
    assert!(c.devices.accounts("tuic").is_empty());
}

#[test]
fn export_existing_accounts_without_mutation() {
    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());
    let mut d = super::super::tests::fixture();
    c.publish(0, d.clone()).unwrap();
    let startup = |protocol: &str| {
        apply(
            &c,
            json!({"action":"export_startup","id":"phone","protocol":protocol,"host":"example.org"}),
        )
    };
    let list = c.devices_api(None).unwrap();
    let row = |p: &str| {
        list["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["protocol"] == p)
            .unwrap()
    };
    assert_eq!(row("ss")["export_blocked"], "requires_auto");
    assert_eq!(row("wireguard")["export_blocked"], "missing_credentials");
    assert!(row("trojan")["export_blocked"].is_null());
    for p in ["ss", "wireguard", "tuic", "unknown"] {
        assert!(startup(p).is_err());
    }
    let profile = startup("trojan").unwrap();
    assert_eq!(
        profile["config"]["outbounds"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["password"],
        "private-bootstrap"
    );
    assert_eq!(startup("trojan").unwrap()["config"], profile["config"]);
    assert_eq!(c.devices_api(None).unwrap(), list);
    assert!(!dir.path().join("devices.json").exists());
    d.bindings[0].target = "deny".into();
    c.publish(1, d).unwrap();
    assert!(startup("trojan").is_err());
    let created = apply(
        &c,
        json!({"action":"create","name":"tablet","protocol":"tuic","target":"auto"}),
    )
    .unwrap();
    let id = &created["rows"].as_array().unwrap().last().unwrap()["id"];
    let cmd = json!({"action":"export","id":id,"host":"example.org"});
    let before = apply(&c, cmd.clone()).unwrap();
    let after = apply(&setup(dir.path()), cmd).unwrap();
    assert_eq!(after["config"], before["config"]);
}

#[test]
fn startup_export_rechecks_credentials_and_rejects_ambiguous_ids() {
    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());
    let mut doc = super::super::tests::fixture();
    doc.bindings[0].device = "iphone".into();
    doc.bindings[1].target = "auto".into();
    c.publish(0, doc.clone()).unwrap();
    let export = |protocol: &str, id: &str| {
        apply(
            &c,
            json!({"action":"export_startup","protocol":protocol,"id":id,"host":"example.org"}),
        )
    };
    assert!(export("trojan", "phone").is_ok());
    assert!(export("ss", "phone").is_err()); // Fixture key has the wrong length for AES 128.
    let allowed = apply(
        &c,
        json!({"action":"create","name":"test","protocol":"trojan","target":"auto"}),
    )
    .unwrap();
    let id = allowed["rows"].as_array().unwrap().last().unwrap()["id"]
        .as_str()
        .unwrap();
    doc.bindings[0].user = id.into();
    c.publish(1, doc).unwrap();
    c.devices.attach(
        "trojan",
        8001,
        Endpoint::Tls {
            name: "vpn.test".into(),
            ca: "cert".into(),
        },
        vec![(id.into(), "other".into())],
    );
    assert!(export("trojan", id).is_err());
    assert!(apply(&c, json!({"action":"export","id":id,"host":"example.org"})).is_err());
    let listed = c.devices_api(None).unwrap();
    let conflicts = listed["rows"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["id"] == id && r["export_blocked"] == "conflict")
        .count();
    assert_eq!(conflicts, 2);
}
