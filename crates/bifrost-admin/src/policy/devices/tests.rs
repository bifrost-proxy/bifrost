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
        ("localhost", "http://localhost", true),
        ("localhost", "http://example.com", false),
        ("example.com", "http://example.com", false),
        ("bad host", "null", false),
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
}
