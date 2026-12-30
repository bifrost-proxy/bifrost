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
                private_network: false,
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

#[test]
fn private_network_wireguard_export_precedes_private_direct() {
    let dir = tempfile::tempdir().unwrap();
    let center = setup(dir.path());
    center.publish(0, super::super::tests::fixture()).unwrap();
    apply(
        &center,
        json!({"action":"create","name":"phone","target":"auto","protocol":"wireguard"}),
    )
    .unwrap();
    let account = center.devices.accounts("wireguard").pop().unwrap();
    let export = json!({"action":"export","id":account.id,"host":"vpn.test"});
    let before = apply(&center, export.clone()).unwrap();
    assert_ne!(
        before["config"]["route"]["rules"][0]["ip_cidr"],
        json!(["10.77.0.0/24"])
    );
    center.devices.attach(
        "wireguard",
        8000,
        Endpoint::Wireguard {
            public_key: "public".into(),
            reserved: vec![[10, 77, 0, 2].into()],
            private_network: true,
        },
        vec![("phone".into(), "private-bootstrap".into())],
    );
    let after = apply(&center, export).unwrap();
    assert_eq!(
        after["config"]["route"]["rules"][1],
        json!({"ip_cidr":["10.77.0.0/24"],"action":"route","outbound":"gateway"})
    );
}

#[test]
fn mixed_profile_keeps_internet_gateway_and_private_route_separate() {
    let dir = tempfile::tempdir().unwrap();
    let center = setup(dir.path());
    center.publish(0, super::super::tests::fixture()).unwrap();
    for protocol in ["hysteria2", "wireguard"] {
        apply(
            &center,
            json!({"action":"create","name":protocol,"target":"auto","protocol":protocol}),
        )
        .unwrap();
    }
    let proxy = center.devices.accounts("hysteria2").pop().unwrap();
    let private = center.devices.accounts("wireguard").pop().unwrap();
    let export =
        json!({"action":"export_mixed","id":proxy.id,"private_id":private.id,"host":"vpn.test"});
    assert!(apply(&center, export.clone()).is_err());
    center.devices.attach(
        "wireguard",
        8001,
        Endpoint::Wireguard {
            public_key: "public".into(),
            reserved: vec![[10, 77, 0, 2].into()],
            private_network: true,
        },
        vec![],
    );
    let profile = apply(&center, export.clone()).unwrap();
    let cfg = &profile["config"];
    assert_eq!(
        cfg["route"]["rules"][1],
        json!({"ip_cidr":["10.77.0.0/24"],"action":"route","outbound":"private-network"})
    );
    assert_eq!(cfg["dns"]["rules"][0]["server"], "private-dns");
    assert_eq!(cfg["dns"]["servers"][4]["detour"], "private-network");
    assert_eq!(cfg["route"]["rules"][2]["action"], "reject");
    assert_eq!(cfg["route"]["final"], "DIRECT");
    assert_eq!(cfg["outbounds"][1]["type"], "hysteria2");
    assert_eq!(cfg["outbounds"][1]["password"], proxy.secret);
    assert_eq!(cfg["http_clients"][0]["detour"], "gateway");
    assert_eq!(
        cfg["endpoints"][0]["peers"][0]["allowed_ips"],
        json!(["10.77.0.0/24"])
    );
    assert_eq!(cfg["endpoints"][0]["peers"][0]["port"], 8001);
    assert_eq!(cfg["endpoints"][0]["private_key"], private.secret);
    assert_eq!(cfg["endpoints"][0]["system"], false);
    assert!(apply(
        &center,
        json!({"action":"export_mixed","id":proxy.id,"private_id":proxy.id,"host":"vpn.test"})
    )
    .is_err());
    apply(
        &center,
        json!({"action":"enable","id":private.id,"enabled":false}),
    )
    .unwrap();
    assert!(apply(&center, export).is_err());
}

#[test]
fn private_endpoint_management_and_mixed_export_without_tuic() {
    let dir = tempfile::tempdir().unwrap();
    let center = setup(dir.path());
    center.publish(0, super::super::tests::fixture()).unwrap();
    center.devices.detach("tuic");
    center.devices.attach(
        "wireguard",
        8001,
        Endpoint::Wireguard {
            public_key: "public".into(),
            reserved: vec![[10, 77, 0, 2].into()],
            private_network: true,
        },
        vec![],
    );
    for protocol in ["hysteria2", "wireguard"] {
        apply(
            &center,
            json!({"action":"create","name":protocol,"target":"auto","protocol":protocol}),
        )
        .unwrap();
    }
    let proxy = center.devices.accounts("hysteria2").pop().unwrap();
    let private = center.devices.accounts("wireguard").pop().unwrap();
    let listed = center.devices_api(None).unwrap();
    let row = listed["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == private.id)
        .unwrap();
    assert_eq!(row["available"], false);
    assert_eq!(row["private_endpoint_available"], true);
    assert!(listed["listeners"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| { l["protocol"] == "wireguard" && l["supported"].as_bool() == Some(true) }));
    assert!(apply(
        &center,
        json!({"action":"export","id":private.id,"host":"vpn.test"})
    )
    .is_err());
    let mixed =
        json!({"action":"export_mixed","id":proxy.id,"private_id":private.id,"host":"vpn.test"});
    let profile = apply(&center, mixed.clone()).unwrap();
    assert_eq!(profile["config"]["http_clients"][0]["detour"], "gateway");
    assert_eq!(
        profile["config"]["endpoints"][0]["private_key"],
        private.secret
    );
    apply(&center, json!({"action":"rotate","id":private.id})).unwrap();
    let rotated = apply(&center, mixed.clone()).unwrap();
    assert_ne!(
        rotated["config"]["endpoints"][0]["private_key"],
        private.secret
    );
    apply(
        &center,
        json!({"action":"enable","id":private.id,"enabled":false}),
    )
    .unwrap();
    let listed = center.devices_api(None).unwrap();
    let row = listed["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == private.id)
        .unwrap();
    assert_eq!(row["private_endpoint_available"], false);
    assert!(apply(&center, mixed).is_err());
}

#[test]
fn private_dns_labels_are_stable_and_ambiguous_names_fail_closed() {
    let dir = tempfile::tempdir().unwrap();
    let center = setup(dir.path());
    center.publish(0, super::super::tests::fixture()).unwrap();
    center.devices.attach(
        "wireguard",
        8001,
        Endpoint::Wireguard {
            public_key: "public".into(),
            reserved: vec![],
            private_network: true,
        },
        vec![],
    );
    let create = || {
        apply(
            &center,
            json!({"action":"create","protocol":"wireguard","name":"studio","target":"auto"}),
        )
        .unwrap()
    };
    create();
    let first = center.devices.accounts("wireguard").pop().unwrap();
    assert_eq!(
        center.devices.private_dns_lookup("studio").unwrap().0,
        first.id
    );
    create();
    assert!(center.devices.private_dns_lookup("studio").is_none());
    let stable = format!("device-{}", first.id);
    let (found, ip) = center.devices.private_dns_lookup(&stable).unwrap();
    assert_eq!(found, first.id);
    assert_eq!(Some(IpAddr::V4(ip)), first.address);
    apply(
        &center,
        json!({"action":"edit","id":first.id,"name":"studio-renamed","target":"auto"}),
    )
    .unwrap();
    assert_eq!(
        center.devices.private_dns_lookup(&stable).unwrap().0,
        first.id
    );
    assert_eq!(
        center
            .devices
            .private_dns_lookup("studio-renamed")
            .unwrap()
            .0,
        first.id
    );
    apply(
        &center,
        json!({"action":"enable","id":first.id,"enabled":false}),
    )
    .unwrap();
    assert!(center.devices.private_dns_lookup(&stable).is_none());
    assert!(center
        .devices
        .private_dns_lookup("studio-renamed")
        .is_none());
    assert!(center.devices.private_dns_lookup("unknown").is_none());
    center.devices.detach("wireguard");
    assert!(center.devices.private_dns_lookup("studio").is_none());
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
        let _presence = (protocol == "wireguard").then(|| {
            let presence = account.wireguard_session();
            presence.authenticated("127.0.0.1:443".parse().unwrap());
            presence
        });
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
        assert!(!account.is_revoked());
        apply(&center, json!({"action":"rotate","id":id})).unwrap();
        assert!(account.is_revoked());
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
fn remote_admin_origin_and_headers() {
    for (host, origin, sec_fetch_site, content_type, method, expected) in [
        (
            "43.160.209.254",
            Some("https://43.160.209.254"),
            Some("same-origin"),
            Some("application/json; charset=utf-8"),
            Method::POST,
            true,
        ),
        (
            "43.160.209.254:443",
            Some("https://43.160.209.254"),
            Some("same-origin"),
            None,
            Method::GET,
            true,
        ),
        (
            "admin.example.net:9443",
            Some("https://ADMIN.EXAMPLE.NET:9443"),
            Some("same-origin"),
            Some("application/json"),
            Method::POST,
            true,
        ),
        (
            "[2001:db8::1]:9443",
            Some("https://[2001:db8::1]:9443"),
            None,
            None,
            Method::GET,
            true,
        ),
        (
            "192.168.1.25:9900",
            Some("http://192.168.1.25:9900"),
            None,
            Some("application/json"),
            Method::POST,
            true,
        ),
        (
            "43.160.209.254",
            None,
            None,
            Some("application/json"),
            Method::POST,
            true,
        ),
        (
            "43.160.209.254",
            Some("https://43.160.209.254"),
            Some("cross-site"),
            None,
            Method::GET,
            false,
        ),
        (
            "43.160.209.254",
            Some("https://evil.example"),
            Some("same-origin"),
            None,
            Method::GET,
            false,
        ),
        (
            "43.160.209.254",
            Some("tauri://localhost"),
            None,
            None,
            Method::GET,
            false,
        ),
        (
            "43.160.209.254",
            Some("https://43.160.209.254:8443"),
            None,
            None,
            Method::GET,
            false,
        ),
        (
            "43.160.209.254:443",
            Some("http://43.160.209.254"),
            None,
            None,
            Method::GET,
            false,
        ),
        (
            "43.160.209.254",
            Some("null"),
            None,
            None,
            Method::GET,
            false,
        ),
        (
            "43.160.209.254",
            Some("https://user@43.160.209.254"),
            None,
            None,
            Method::GET,
            false,
        ),
        (
            "43.160.209.254",
            Some("https://43.160.209.254"),
            None,
            Some("text/plain"),
            Method::POST,
            false,
        ),
        ("user@43.160.209.254", None, None, None, Method::GET, false),
        ("", None, None, None, Method::GET, false),
    ] {
        let mut builder = Request::builder().method(method).header("Host", host);
        if let Some(origin) = origin {
            builder = builder.header("Origin", origin);
        }
        if let Some(site) = sec_fetch_site {
            builder = builder.header("Sec-Fetch-Site", site);
        }
        if let Some(ct) = content_type {
            builder = builder.header("Content-Type", ct);
        }
        let req = builder.body(()).unwrap();
        assert_eq!(
            remote_request(&req),
            expected,
            "host={host} origin={origin:?} site={sec_fetch_site:?} ct={content_type:?}"
        );
    }
    assert!(!remote_request(&Request::new(())));
    assert!(!is_same_origin_for_host(
        "https://43.160.209.254",
        "bad host"
    ));

    // Duplicate Origin headers must fail closed for both local and remote requests.
    let dup_remote = Request::builder()
        .method(Method::GET)
        .header("Host", "43.160.209.254")
        .header("Origin", "https://43.160.209.254")
        .header("Origin", "https://evil.example")
        .body(())
        .unwrap();
    assert!(!remote_request(&dup_remote));

    let dup_local = Request::builder()
        .method(Method::GET)
        .header("Host", "127.0.0.1:9900")
        .header("Origin", "http://127.0.0.1:9900")
        .header("Origin", "https://evil.example")
        .body(())
        .unwrap();
    assert!(!local_request(&dup_local));

    // Local cross-site requests without an allowed Origin fail closed, while Tauri WebView passes.
    let local_cross_site_no_origin = Request::builder()
        .method(Method::GET)
        .header("Host", "127.0.0.1:9900")
        .header("Sec-Fetch-Site", "cross-site")
        .body(())
        .unwrap();
    assert!(!local_request(&local_cross_site_no_origin));

    let tauri_cross_site = Request::builder()
        .method(Method::GET)
        .header("Host", "127.0.0.1:9900")
        .header("Origin", "tauri://localhost")
        .header("Sec-Fetch-Site", "cross-site")
        .body(())
        .unwrap();
    assert!(local_request(&tauri_cross_site));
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

#[test]
fn default_host_avoids_local_placeholder_and_uses_lan_ips() {
    let dir = tempfile::tempdir().unwrap();
    let center = Arc::new(Center::open(dir.path()));
    center.devices.attach(
        "tuic",
        8446,
        Endpoint::Tls {
            name: "bifrost.local".into(),
            ca: "ca-pem".into(),
        },
        vec![],
    );
    center.devices.attach(
        "hysteria2",
        8445,
        Endpoint::Tls {
            name: "43.160.209.254".into(),
            ca: "ca-pem".into(),
        },
        vec![],
    );
    center.devices.attach(
        "trojan",
        8444,
        Endpoint::Tls {
            name: "vpn.example.org".into(),
            ca: "ca-pem".into(),
        },
        vec![],
    );
    center.devices.attach(
        "ss",
        8388,
        Endpoint::Shadowsocks {
            method: "2022-blake3-aes-128-gcm".into(),
            identity: "identity".into(),
        },
        vec![],
    );
    center.devices.attach(
        "wireguard",
        51820,
        Endpoint::Wireguard {
            public_key: "public".into(),
            reserved: vec![],
            private_network: false,
        },
        vec![],
    );

    let doc = Document::default();
    let state = center.devices.state.read();
    let lan_ips = vec!["192.168.8.48".to_string(), "192.168.8.68".to_string()];
    let listed = state.list_with_local_ips(&doc, &lan_ips);
    assert_eq!(listed["local_ips"], json!(lan_ips));
    let host_for = |value: &Value, proto: &str| -> String {
        value["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["protocol"] == proto)
            .unwrap()["host"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(host_for(&listed, "tuic"), "192.168.8.48");
    assert_eq!(host_for(&listed, "hysteria2"), "43.160.209.254");
    assert_eq!(host_for(&listed, "trojan"), "vpn.example.org");
    assert_eq!(host_for(&listed, "ss"), "192.168.8.48");
    assert_eq!(host_for(&listed, "wireguard"), "192.168.8.48");

    let listed_no_lan = state.list_with_local_ips(&doc, &[]);
    assert_eq!(listed_no_lan["local_ips"], json!([]));
    assert_eq!(host_for(&listed_no_lan, "tuic"), "");
    assert_eq!(host_for(&listed_no_lan, "ss"), "");
    assert_eq!(host_for(&listed_no_lan, "wireguard"), "");
    assert_eq!(host_for(&listed_no_lan, "hysteria2"), "43.160.209.254");
    assert_eq!(host_for(&listed_no_lan, "trojan"), "vpn.example.org");
    drop(state);

    center.devices.attach(
        "tuic",
        8446,
        Endpoint::Tls {
            name: "127.0.0.1".into(),
            ca: "ca-pem".into(),
        },
        vec![],
    );
    let state = center.devices.state.read();
    assert_eq!(
        host_for(&state.list_with_local_ips(&doc, &lan_ips), "tuic"),
        "192.168.8.48"
    );
    assert_eq!(
        host_for(&state.list_with_local_ips(&doc, &[]), "tuic"),
        "127.0.0.1"
    );
    drop(state);

    for non_default in ["", "0.0.0.0", "224.0.0.1", "invalid host"] {
        center.devices.attach(
            "tuic",
            8446,
            Endpoint::Tls {
                name: non_default.into(),
                ca: "ca-pem".into(),
            },
            vec![],
        );
        let state = center.devices.state.read();
        assert_eq!(host_for(&state.list_with_local_ips(&doc, &[]), "tuic"), "");
    }
}

#[test]
fn export_rejects_unresolvable_local_hosts_and_preserves_tls_sni_for_lan_ip() {
    let dir = tempfile::tempdir().unwrap();
    let center = Arc::new(Center::open(dir.path()));
    center.devices.attach(
        "tuic",
        8446,
        Endpoint::Tls {
            name: "bifrost.local".into(),
            ca: "ca-pem".into(),
        },
        vec![],
    );
    let created = apply(
        &center,
        json!({"action":"create","name":"iPhone","protocol":"tuic","target":"auto"}),
    )
    .unwrap();
    let id = created["rows"].as_array().unwrap()[0]["id"]
        .as_str()
        .unwrap();

    for bad_host in [
        "bifrost.local",
        "BIFROST.LOCAL",
        "macbook.local",
        "local",
        "rules.bifrost.invalid",
        "invalid",
        "localhost",
        "sub.localhost",
    ] {
        let err = apply(&center, json!({"action":"export","id":id,"host":bad_host})).unwrap_err();
        assert!(
            err.contains(".local, .invalid, or localhost"),
            "expected clear error for {bad_host}, got: {err}"
        );
    }

    for invalid_host in ["", "   ", "0.0.0.0", "224.0.0.1", "user@host"] {
        let err = apply(
            &center,
            json!({"action":"export","id":id,"host":invalid_host}),
        )
        .unwrap_err();
        assert_eq!(err, "Invalid server host", "host={invalid_host}");
    }

    let exported = apply(
        &center,
        json!({"action":"export","id":id,"host":" 192.168.8.48 "}),
    )
    .unwrap();
    let outbound = &exported["config"]["outbounds"][1];
    assert_eq!(outbound["server"], "192.168.8.48");
    assert_eq!(outbound["tls"]["server_name"], "bifrost.local");
    assert_eq!(outbound["tls"]["certificate"], "ca-pem");

    let loopback = apply(
        &center,
        json!({"action":"export","id":id,"host":"127.0.0.1"}),
    )
    .unwrap();
    assert_eq!(loopback["config"]["outbounds"][1]["server"], "127.0.0.1");
    assert_eq!(
        loopback["config"]["outbounds"][1]["tls"]["server_name"],
        "bifrost.local"
    );

    let mut doc = super::super::tests::fixture();
    doc.bindings.push(Binding {
        protocol: "tuic".into(),
        user: "startup-phone".into(),
        target: "auto".into(),
        device: "iPhone".into(),
    });
    center.publish(0, doc).unwrap();
    center.devices.attach(
        "tuic",
        8446,
        Endpoint::Tls {
            name: "bifrost.local".into(),
            ca: "ca-pem".into(),
        },
        vec![("startup-phone".into(), "startup-secret".into())],
    );
    let startup_err = apply(
        &center,
        json!({
            "action": "export_startup",
            "protocol": "tuic",
            "id": "startup-phone",
            "host": "bifrost.local"
        }),
    )
    .unwrap_err();
    assert!(startup_err.contains(".local, .invalid, or localhost"));
}

#[test]
fn wireguard_presence_requires_fresh_authenticated_input_and_generation() {
    let account = Account::new("peer".into(), "secret".into(), Some([10, 77, 0, 3].into()));
    let endpoint: SocketAddr = "192.0.2.1:1234".parse().unwrap();
    // Metered traffic from rule feeds or outgoing packets cannot mark a peer online.
    let traffic = account.connect(endpoint);
    traffic.record(0, 100);
    assert!(!account.wireguard_status().online);
    let first = account.wireguard_session();
    first.handshake(None);
    assert!(!account.wireguard_status().online);
    first.authenticated(endpoint);
    let view = account.wireguard_status();
    assert!(view.online);
    assert_eq!(view.ip, Some(endpoint.ip()));
    assert_eq!(view.handshake_rtt_ms, None);
    assert_eq!(view.reconnects, 0);
    first.handshake(Some(15));
    assert_eq!(account.wireguard_status().handshake_rtt_ms, Some(15));
    // Force expiry without sleeping or changing wall-clock time.
    account.wireguard.lock().last.as_mut().unwrap().2 = Instant::now() - WIREGUARD_FRESHNESS;
    traffic.record(0, 100);
    assert!(!account.wireguard_status().online);
    assert_eq!(account.wireguard_status().handshake_rtt_ms, None);
    first.authenticated(endpoint);
    assert_eq!(account.wireguard_status().reconnects, 1);
    assert_eq!(account.wireguard_status().handshake_rtt_ms, None);
    let second = account.wireguard_session();
    assert!(!account.wireguard_status().online);
    let moved: SocketAddr = "198.51.100.1:1235".parse().unwrap();
    second.authenticated(moved);
    first.authenticated(endpoint);
    drop(first);
    let view = account.wireguard_status();
    assert!(view.online);
    assert_eq!(view.ip, Some(moved.ip()));
    assert_eq!(view.reconnects, 2);
    assert_eq!(view.endpoint_changes, 1);
    second.disconnected();
    assert!(!account.wireguard_status().online);
    second.authenticated(moved);
    assert!(account.wireguard_status().online);
    account.revoked.send_replace(true);
    assert!(!account.wireguard_status().online);
}

#[tokio::test]
async fn private_identity_requires_explicit_managed_binding_and_fences_generations() {
    let dir = tempfile::tempdir().unwrap();
    let center = setup(dir.path());
    center.publish(0, super::super::tests::fixture()).unwrap();
    let enable_private = |center: &Center| {
        center.devices.attach(
            "wireguard",
            8000,
            Endpoint::Wireguard {
                public_key: "public".into(),
                reserved: vec![[10, 77, 0, 2].into()],
                private_network: true,
            },
            vec![("phone".into(), "private-bootstrap".into())],
        );
    };
    enable_private(&center);
    let create = |center: &Center, protocol: &str| {
        apply(
            center,
            json!({"action":"create","name":"same-name","target":"auto","protocol":protocol}),
        )
        .unwrap();
        center
            .devices
            .accounts(protocol)
            .into_iter()
            .filter(|a| a.id != "phone" && !a.rules_only)
            .last()
            .unwrap()
    };
    // A legacy database does not gain grants just because labels match.
    let legacy: Store = serde_json::from_value(json!({"revision":0,"rows":{}})).unwrap();
    assert!(legacy.private_bindings.is_empty());
    let canonical = create(&center, "wireguard");
    let source = create(&center, "hysteria2");
    assert!(center
        .devices
        .private_identity("hysteria2", &source)
        .is_none());
    assert!(center
        .devices
        .private_identity("wireguard", &canonical)
        .is_some());
    // A managed rule-feed alias still has no canonical private-data identity.
    let feed = center
        .devices
        .accounts("tuic")
        .into_iter()
        .find(|a| a.rules_only)
        .unwrap();
    assert!(center.devices.private_identity("tuic", &feed).is_none());
    assert!(center
        .devices
        .private_identity("wireguard", &feed)
        .is_none());
    let bootstrap = center.devices.accounts("hysteria2").remove(0);
    assert!(center
        .devices
        .private_identity("hysteria2", &bootstrap)
        .is_none());
    assert!(apply(
        &center,
        json!({"action":"bind_private","id":source.id,"private_id":source.id})
    )
    .is_err());
    assert!(apply(
        &center,
        json!({"action":"bind_private","id":bootstrap.id,"private_id":canonical.id})
    )
    .is_err());
    let bind = json!({"action":"bind_private","id":source.id,"private_id":canonical.id});
    let list = apply(&center, bind.clone()).unwrap();
    assert!(source.is_revoked());
    assert_eq!(
        list["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == source.id)
            .unwrap()["private_device_id"],
        canonical.id
    );
    let source = center.devices.accounts("hysteria2").pop().unwrap();
    assert!(center.devices.private_identity("tuic", &source).is_none());
    // A fabricated account with the same identifier is not the authenticated
    // generation and cannot acquire a capability.
    let fabricated = Account::new(source.id.clone(), source.secret.clone(), None);
    assert!(center
        .devices
        .private_identity("hysteria2", &fabricated)
        .is_none());
    let identity = center
        .devices
        .private_identity("hysteria2", &source)
        .unwrap();
    assert_eq!(identity.device_id(), canonical.id);
    assert_eq!(IpAddr::V4(identity.address()), canonical.address.unwrap());
    assert!(center.devices.validate_private_identity(&identity));
    let proxy_only = apply(
        &center,
        json!({"action":"export","id":source.id,"host":"vpn.test"}),
    )
    .unwrap();
    let config = &proxy_only["config"];
    assert!(config.get("endpoints").is_none());
    assert_eq!(config["route"]["rules"][1]["outbound"], "gateway");
    assert_eq!(
        config["route"]["rules"][1]["ip_cidr"],
        json!(["10.77.0.0/24"])
    );
    assert_eq!(config["dns"]["servers"][4]["detour"], "gateway");
    // Repeated binding is idempotent: it does not interrupt a live credential.
    apply(&center, bind).unwrap();
    assert!(!source.is_revoked());
    assert!(center.devices.validate_private_identity(&identity));

    // Persistence and migration preserve only explicitly bound UUIDs.
    let reopened = setup(dir.path());
    enable_private(&reopened);
    let persisted_source = reopened.devices.accounts("hysteria2").pop().unwrap();
    assert_eq!(
        reopened
            .devices
            .private_identity("hysteria2", &persisted_source)
            .unwrap()
            .device_id(),
        canonical.id
    );
    assert!(!reopened.devices.validate_private_identity(&identity));

    // Rotating the canonical key revokes all previously issued private grants;
    // the legitimate independent proxy credential can authenticate again.
    apply(&center, json!({"action":"rotate","id":canonical.id})).unwrap();
    tokio::time::timeout(Duration::from_secs(1), identity.revoked())
        .await
        .unwrap();
    assert!(!center.devices.validate_private_identity(&identity));
    let identity = center
        .devices
        .private_identity("hysteria2", &source)
        .unwrap();
    // A listener restart cannot resurrect a previous-generation token.
    center.devices.detach("wireguard");
    enable_private(&center);
    assert!(!center.devices.validate_private_identity(&identity));
    let identity = center
        .devices
        .private_identity("hysteria2", &source)
        .unwrap();
    apply(
        &center,
        json!({"action":"enable","id":canonical.id,"enabled":false}),
    )
    .unwrap();
    assert!(!center.devices.validate_private_identity(&identity));
    assert!(center
        .devices
        .private_identity("hysteria2", &source)
        .is_none());
    apply(
        &center,
        json!({"action":"enable","id":canonical.id,"enabled":true}),
    )
    .unwrap();
    assert!(!center.devices.validate_private_identity(&identity));

    let identity = center
        .devices
        .private_identity("hysteria2", &source)
        .unwrap();
    apply(&center, json!({"action":"unbind_private","id":source.id})).unwrap();
    assert!(source.is_revoked());
    assert!(!center.devices.validate_private_identity(&identity));
    let source = center.devices.accounts("hysteria2").pop().unwrap();
    assert!(center
        .devices
        .private_identity("hysteria2", &source)
        .is_none());
    apply(
        &center,
        json!({"action":"bind_private","id":source.id,"private_id":canonical.id}),
    )
    .unwrap();
    let source = center.devices.accounts("hysteria2").pop().unwrap();
    let identity = center
        .devices
        .private_identity("hysteria2", &source)
        .unwrap();
    let address = canonical.address;
    apply(&center, json!({"action":"delete","id":canonical.id})).unwrap();
    assert!(!center.devices.validate_private_identity(&identity));
    let replacement = create(&center, "wireguard");
    assert_eq!(replacement.address, address);
    assert_ne!(replacement.id, canonical.id);
    assert!(center
        .devices
        .private_identity("hysteria2", &source)
        .is_none());
    assert!(center
        .devices
        .state
        .read()
        .store
        .private_bindings
        .is_empty());
    // Even after the last binding is deleted and the new process has no
    // enabled private WG listener, old exported proxy-only profiles cannot
    // accidentally dial the host LAN's reserved addresses.
    let reopened = setup(dir.path());
    assert!(reopened.devices.private_network_reserved());
}

#[test]
fn managed_cross_protocol_private_identity_all_supported_ingresses() {
    let dir = tempfile::tempdir().unwrap();
    let center = setup(dir.path());
    center.publish(0, super::super::tests::fixture()).unwrap();
    center.devices.attach(
        "wireguard",
        8000,
        Endpoint::Wireguard {
            public_key: "public".into(),
            reserved: vec![],
            private_network: true,
        },
        vec![],
    );
    apply(
        &center,
        json!({"action":"create","protocol":"wireguard","name":"mac","target":"auto"}),
    )
    .unwrap();
    let canonical = center.devices.accounts("wireguard").pop().unwrap();
    for protocol in ["hysteria2", "tuic", "ss", "trojan"] {
        apply(
            &center,
            json!({"action":"create","protocol":protocol,"name":"phone","target":"auto"}),
        )
        .unwrap();
        let source = center
            .devices
            .accounts(protocol)
            .into_iter()
            .find(|a| a.id != "phone" && !a.rules_only)
            .unwrap();
        apply(
            &center,
            json!({"action":"bind_private","id":source.id,"private_id":canonical.id}),
        )
        .unwrap();
        let current = center
            .devices
            .accounts(protocol)
            .into_iter()
            .find(|a| a.id == source.id)
            .unwrap();
        let identity = center.devices.private_identity(protocol, &current).unwrap();
        assert_eq!(identity.device_id(), canonical.id);
        assert!(center.devices.validate_private_identity(&identity));
        // A startup identifier collision must never inherit the managed grant.
        let endpoint = if protocol == "ss" {
            Endpoint::Shadowsocks {
                method: "2022-blake3-aes-128-gcm".into(),
                identity: "identity".into(),
            }
        } else {
            Endpoint::Tls {
                name: "vpn.test".into(),
                ca: "certificate".into(),
            }
        };
        center.devices.attach(
            protocol,
            8000,
            endpoint,
            vec![(current.id.clone(), "replacement".into())],
        );
        let bootstrap = center
            .devices
            .accounts(protocol)
            .into_iter()
            .find(|a| a.id == current.id)
            .unwrap();
        assert!(center
            .devices
            .private_identity(protocol, &bootstrap)
            .is_none());
        assert!(!center.devices.validate_private_identity(&identity));
    }
}

#[test]
fn pure_wireguard_namespace_reservation_persists_without_binding() {
    let dir = tempfile::tempdir().unwrap();
    let center = Center::open(dir.path());
    assert!(!center.devices.private_network_reserved());
    assert!(center.reserve_private_network_namespace().is_ok());
    let revision = center.devices.state.read().store.revision;
    assert_eq!(revision, 1);
    assert!(center.reserve_private_network_namespace().is_ok());
    assert_eq!(center.devices.state.read().store.revision, revision);
    let reopened = Center::open(dir.path());
    assert!(reopened.devices.private_network_reserved());
    assert_eq!(reopened.devices.state.read().store.revision, revision);
    let ephemeral = Center::default();
    assert!(ephemeral.reserve_private_network_namespace().is_err());
    assert!(ephemeral.devices.private_network_reserved());
    std::fs::write(dir.path().join("devices.json"), b"invalid").unwrap();
    assert!(Center::open(dir.path())
        .reserve_private_network_namespace()
        .is_err());
}

#[test]
fn private_only_static_scope_and_address_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let center = Center::open(dir.path());
    let create = |name| json!({"action":"create_private_wireguard","name":name});
    assert!(apply(&center, create("A")).is_err());
    center
        .seed_private_network_policy(
            Some(PrivateNetworkPolicySpec {
                enabled: true,
                ..Default::default()
            }),
            false,
        )
        .unwrap();
    center.devices.set_private_policy_runtime(true);
    center.devices.attach(
        "wireguard",
        8000,
        Endpoint::Wireguard {
            public_key: STANDARD.encode([11; 32]),
            reserved: vec![[10, 77, 0, 2].into()],
            private_network: true,
        },
        vec![],
    );
    let first = apply(&center, create("A")).unwrap();
    let id = first["rows"][0]["id"].as_str().unwrap().to_owned();
    let first_profile = apply(
        &center,
        json!({"action":"export_private_wireguard","id":id,"host":"127.0.0.1"}),
    )
    .unwrap();
    // These are offline serialization fixtures, not endpoint probes.
    for host in ["192.168.1.1", "10.12.0.1", "172.16.0.1", "fd00::1", "::1"] {
        assert!(apply(
            &center,
            json!({"action":"export_private_wireguard","id":id,"host":host})
        )
        .is_ok());
    }
    for host in [
        "192.0.2.1",
        "2001:db8::1",
        "0.0.0.0",
        "::",
        "169.254.1.1",
        "fe80::1",
        "224.0.0.1",
        "ff02::1",
        "100.64.1.1",
        "10.77.0.1",
        "::ffff:192.168.1.1",
        "gateway.example",
    ] {
        assert!(apply(
            &center,
            json!({"action":"export_private_wireguard","id":id,"host":host})
        )
        .is_err());
    }
    let before = center.devices.accounts("wireguard").pop().unwrap();
    assert!(before.private_only());
    assert_eq!(before.address, Some([10, 77, 0, 3].into()));
    assert_eq!(
        first_profile["config"]["endpoints"][0]["peers"][0]["allowed_ips"],
        json!(["10.77.0.0/24"])
    );
    assert!(first_profile["config"].get("http_clients").is_none());
    assert!(first_profile["config"].get("outbounds").is_none());
    assert!(apply(
        &center,
        json!({"action":"export","id":id,"host":"127.0.0.1"})
    )
    .is_err());
    assert!(apply(
        &center,
        json!({"action":"edit","id":id,"name":"A","target":"direct"})
    )
    .is_err());
    assert!(center.devices.accounts("tuic").is_empty());
    apply(&center, create("B")).unwrap();
    let b = center
        .devices
        .accounts("wireguard")
        .into_iter()
        .find(|a| a.id != id)
        .unwrap();
    assert_ne!(before.address, b.address);
    assert!(before.secret != b.secret);
    apply(&center, json!({"action":"rotate","id":id})).unwrap();
    assert!(before.is_revoked());
    let rotated = center
        .devices
        .accounts("wireguard")
        .into_iter()
        .find(|a| a.id == id)
        .unwrap();
    assert!(rotated.private_only() && rotated.secret != before.secret);
    assert_eq!(rotated.address, before.address);
    apply(&center, json!({"action":"enable","id":id,"enabled":false})).unwrap();
    assert!(rotated.is_revoked());
    assert!(apply(
        &center,
        json!({"action":"export_private_wireguard","id":id,"host":"127.0.0.1"})
    )
    .is_err());
    drop(center);
    let reopened = Center::open(dir.path());
    let state = reopened.devices.state.read();
    assert!(!state.broken);
    assert_eq!(state.store.rows[&id].address, before.address);
    assert!(state.store.rows[&id]
        .secret
        .starts_with(PRIVATE_ONLY_KEY_PREFIX));
    assert!(STANDARD.decode(&state.store.rows[&id].secret).is_err());
    assert!(state.store.rows[&id].feed_secret.is_none());
}

#[test]
fn private_only_invalid_tag_flag_and_duplicate_public_identity_fail_closed() {
    let id = "00000000-0000-0000-0000-000000000001";
    let other = "00000000-0000-0000-0000-000000000002";
    let raw = [42u8; 32];
    let mut equivalent = raw;
    equivalent[0] ^= 1;
    let key = STANDARD.encode(raw);
    for (flag, secret, feed, address, duplicate, reserved) in [
        (true, key.clone(), None, Some("10.77.0.3"), false, true),
        (
            false,
            format!("{PRIVATE_ONLY_KEY_PREFIX}{key}"),
            None,
            Some("10.77.0.3"),
            false,
            true,
        ),
        (
            true,
            format!("{PRIVATE_ONLY_KEY_PREFIX}{key}"),
            Some("fixture"),
            Some("10.77.0.3"),
            false,
            true,
        ),
        (
            true,
            format!("{PRIVATE_ONLY_KEY_PREFIX}{key}"),
            None,
            None,
            false,
            true,
        ),
        (
            true,
            format!("{PRIVATE_ONLY_KEY_PREFIX}{key}"),
            None,
            Some("10.77.0.3"),
            true,
            true,
        ),
        (
            true,
            format!("{PRIVATE_ONLY_KEY_PREFIX}{key}"),
            None,
            Some("10.77.0.3"),
            false,
            false,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let mut rows = json!({(id):{"protocol":"wireguard","name":"A","target":"auto","enabled":true,"secret":secret,"address":address,"private_only":flag,"feed_secret":feed}});
        if duplicate {
            rows[other] = json!({"protocol":"wireguard","name":"B","target":"auto","enabled":true,"secret":STANDARD.encode(equivalent),"address":"10.77.0.4","feed_secret":null});
        }
        std::fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(
                &json!({"revision":1,"private_namespace_reserved":reserved,"rows":rows}),
            )
            .unwrap(),
        )
        .unwrap();
        let center = Center::open(dir.path());
        assert!(center.devices.state.read().broken);
        assert!(center.devices.private_network_reserved());
        assert!(center.devices.accounts("wireguard").is_empty());
        assert!(center.devices_api(None).is_err());
    }
    let bad_unflagged = Record {
        protocol: "wireguard".into(),
        name: "bad".into(),
        target: "auto".into(),
        enabled: true,
        secret: format!("{PRIVATE_ONLY_KEY_PREFIX}{key}"),
        feed_secret: None,
        address: Some([10, 77, 0, 3].into()),
        private_only: false,
    };
    assert!(Account::from_record(id.into(), &bad_unflagged).is_none());
}

#[test]
fn private_only_guards_reject_mixed_binding_unavailable_listener_and_invalid_gateway() {
    let dir = tempfile::tempdir().unwrap();
    let center = Center::open(dir.path());
    center
        .seed_private_network_policy(
            Some(PrivateNetworkPolicySpec {
                enabled: true,
                ..Default::default()
            }),
            false,
        )
        .unwrap();
    center.devices.set_private_policy_runtime(true);
    center.devices.attach(
        "tuic",
        8444,
        Endpoint::Tls {
            name: "vpn.test".into(),
            ca: "certificate".into(),
        },
        vec![],
    );
    center.devices.attach(
        "wireguard",
        8000,
        Endpoint::Wireguard {
            public_key: STANDARD.encode([11; 32]),
            reserved: vec![[10, 77, 0, 2].into()],
            private_network: false,
        },
        vec![],
    );
    assert_eq!(
        apply(
            &center,
            json!({"action":"create_private_wireguard","name":"no-private-listener"})
        )
        .unwrap_err(),
        "Private WireGuard listener unavailable"
    );

    center.devices.attach(
        "wireguard",
        8000,
        Endpoint::Wireguard {
            public_key: STANDARD.encode([11; 32]),
            reserved: vec![[10, 77, 0, 2].into()],
            private_network: true,
        },
        vec![],
    );
    center.devices.attach(
        "hysteria2",
        8443,
        Endpoint::Tls {
            name: "vpn.test".into(),
            ca: "certificate".into(),
        },
        vec![],
    );
    let created_private = apply(
        &center,
        json!({"action":"create_private_wireguard","name":"scoped"}),
    )
    .unwrap();
    let private_id = created_private["rows"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    apply(
        &center,
        json!({"action":"create","name":"hy2","target":"auto","protocol":"hysteria2"}),
    )
    .unwrap();
    let hy2_id = center.devices.accounts("hysteria2").pop().unwrap().id;
    apply(
        &center,
        json!({"action":"create","name":"wg-ordinary","target":"auto","protocol":"wireguard"}),
    )
    .unwrap();
    let ordinary_wg_id = center
        .devices
        .accounts("wireguard")
        .into_iter()
        .find(|a| a.id != private_id)
        .unwrap()
        .id;

    assert_eq!(
        apply(
            &center,
            json!({"action":"bind_private","id":hy2_id,"private_id":private_id})
        )
        .unwrap_err(),
        "Scoped credential cannot bind to another protocol"
    );
    assert_eq!(
        apply(
            &center,
            json!({"action":"export_mixed","id":hy2_id,"private_id":private_id,"host":"vpn.test"})
        )
        .unwrap_err(),
        "Private-only credential cannot export mixed profile"
    );
    assert_eq!(
        apply(
            &center,
            json!({"action":"export_private_wireguard","id":ordinary_wg_id,"host":"127.0.0.1"})
        )
        .unwrap_err(),
        "Private-only credential unavailable"
    );

    let private_row = center.devices.state.read().store.rows[&private_id].clone();
    let non_private_listener = Listener {
        epoch: watch::channel(false).0,
        port: 8000,
        endpoint: Endpoint::Wireguard {
            public_key: STANDARD.encode([11; 32]),
            reserved: vec![],
            private_network: false,
        },
        bootstrap: vec![],
    };
    let zero_key_listener = Listener {
        epoch: watch::channel(false).0,
        port: 8000,
        endpoint: Endpoint::Wireguard {
            public_key: STANDARD.encode([0; 32]),
            reserved: vec![],
            private_network: true,
        },
        bootstrap: vec![],
    };
    assert_eq!(
        export::profile(
            &private_id,
            &private_row,
            &non_private_listener,
            "127.0.0.1",
            None
        )
        .unwrap_err(),
        "Private-only scope cannot use general profile"
    );
    assert_eq!(
        export::private_only_profile(&private_row, &non_private_listener, "127.0.0.1").unwrap_err(),
        "Private listener unavailable"
    );
    assert_eq!(
        export::private_only_profile(&private_row, &zero_key_listener, "127.0.0.1").unwrap_err(),
        "Invalid gateway identity"
    );

    center.devices.set_private_policy_runtime(false);
    assert_eq!(
        apply(
            &center,
            json!({"action":"export_private_wireguard","id":private_id,"host":"127.0.0.1"})
        )
        .unwrap_err(),
        "Private network unavailable"
    );
}

#[test]
fn managed_device_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let open = || {
        let c = setup(dir.path());
        c.seed_private_network_policy(
            Some(PrivateNetworkPolicySpec {
                enabled: true,
                ..Default::default()
            }),
            false,
        )
        .unwrap();
        c.devices.set_private_policy_runtime(true);
        c.devices.attach(
            "wireguard",
            8001,
            Endpoint::Wireguard {
                public_key: "wg".into(),
                reserved: vec![[10, 77, 0, 2].into()],
                private_network: true,
            },
            vec![],
        );
        c
    };
    let c = open();
    let create = |network: Value| json!({"action":"create","name":"mac","protocol":"hysteria2","target":"auto","network":network});
    for bad in [
        json!({"ip":"10.77.0.2"}),
        json!({"ip":"192.0.2.1"}),
        json!({"tcp":[1,1]}),
        json!({"udp":[0]}),
    ] {
        assert!(apply(&c, create(bad)).is_err());
    }
    assert!(c.devices.state.read().store.rows.is_empty());
    let result = apply(
        &c,
        create(json!({"ip":"10.77.0.9","tcp":[7455,8080],"udp":[55],"via_proxy":true})),
    )
    .unwrap();
    let id = &result["created_id"];
    let rows = result["rows"].as_array().unwrap();
    let row = rows.iter().find(|r| r["id"] == *id).unwrap();
    let peer = &row["pair"]["id"];
    assert_eq!(row["private_ip"], "10.77.0.9");
    assert!(rows
        .iter()
        .any(|r| r["owner_id"] == *id && r["id"] == *peer));
    assert!(apply(&c, create(json!({"ip":"10.77.0.9"}))).is_err());
    for bad in [
        json!({"action":"delete","id":peer}),
        json!({"action":"export_mixed","id":id,"private_id":peer,"host":"vpn.test"}),
        json!({"action":"bind_private","id":id,"private_id":peer}),
    ] {
        assert!(apply(&c, bad).is_err());
    }
    let export = json!({"action":"export","id":id,"host":"vpn.test"});
    let before = apply(&c, export.clone()).unwrap();
    let cfg = &before["config"];
    assert_eq!(cfg["endpoints"][0]["detour"], "gateway");
    assert_eq!(cfg["endpoints"][0]["peers"][0]["address"], "127.0.0.1");
    assert_eq!(cfg["route"]["rules"][0]["port"], json!([7455, 8080]));
    assert_eq!(cfg["route"]["rules"][1]["network"], "udp");
    assert_eq!(cfg["route"]["rules"][2]["action"], "reject");
    drop(c);
    let c = open();
    assert_eq!(apply(&c, export.clone()).unwrap()["config"], *cfg);
    for enabled in [false, true] {
        let state = apply(&c, json!({"action":"enable","id":id,"enabled":enabled})).unwrap();
        assert!(state["rows"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["managed"] == true)
            .all(|r| r["enabled"] == enabled));
        assert_eq!(apply(&c, export.clone()).is_ok(), enabled);
    }
    let service = json!({"service":"sill","transport":"tcp","port":7455});
    assert!(apply(&c,json!({"action":"set_services","id":peer,"services":[{"service":"test","transport":"udp","port":999}]})).is_err());
    apply(&c,json!({"action":"set_services","id":peer,"services":[service,{"service":"dns","transport":"udp","port":55}]})).unwrap();
    assert!(apply(
        &c,
        json!({"action":"edit","id":id,"name":"mac","target":"auto","network":{}})
    )
    .is_err());
    apply(&c, json!({"action":"set_services","id":peer,"services":[]})).unwrap();
    let edit = |network: Value| json!({"action":"edit","id":id,"name":"studio","target":"direct","network":network});
    assert!(apply(&c, edit(json!({"ip":"10.77.0.8"}))).is_err());
    assert!(apply(&c, edit(json!({"system_interface":true,"tcp":[22]}))).is_err());
    apply(&c, edit(json!({"system_interface":true,"via_proxy":true}))).unwrap();
    let system = apply(&c, export.clone()).unwrap();
    assert_eq!(system["config"]["endpoints"][0]["system"], true);
    assert_eq!(system["config"]["endpoints"][0]["detour"], "gateway");
    assert_eq!(cfg["endpoints"][0]["system"], false);
    apply(&c, edit(json!({}))).unwrap();
    apply(&c, json!({"action":"rotate","id":id})).unwrap();
    let after = apply(&c, export.clone()).unwrap();
    let after = &after["config"];
    assert!(after["endpoints"][0]["detour"].is_null());
    assert_eq!(after["route"]["rules"][0]["action"], "reject");
    assert_ne!(
        after["endpoints"][0]["private_key"],
        cfg["endpoints"][0]["private_key"]
    );
    assert_ne!(
        after["outbounds"].as_array().unwrap().last().unwrap()["password"],
        cfg["outbounds"].as_array().unwrap().last().unwrap()["password"]
    );
    let other = apply(&c, create(json!({}))).unwrap();
    let second = other["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == other["created_id"])
        .unwrap();
    assert_eq!(second["private_ip"], "10.77.0.3");
    let other = &second["pair"]["id"];
    let spec=serde_json::from_value(json!({"enabled":true,"rules":[{"from":other,"to":peer,"tcp":[80]}],"groups":[{"id":"test","members":[other,peer],"mutual":true,"udp":[53]},{"id":"full","members":[peer,other],"mutual":true,"full":true}]})).unwrap();
    c.set_private_network_policy(1, spec).unwrap();
    let watcher = c.subscribe_private_network_policy();
    apply(&c, json!({"action":"delete","id":id})).unwrap();
    assert_eq!(*watcher.borrow(), 3);
    let policy = c.private_network_policy();
    assert!(policy.rules.is_empty());
    assert!(!policy.groups[0].mutual);
    assert!(!policy.groups[1].mutual && !policy.groups[1].full);
    assert_eq!(policy.groups[0].members.len(), 1);
    assert!(apply(&c, export).is_err());
    assert_eq!(open().devices.state.read().store.rows.len(), 2);

    // Static private-only identities share the address pool, never the proxy scope.
    let mixed = apply(
        &c,
        json!({"action":"create_private_wireguard","name":"LAN"}),
    )
    .unwrap();
    let private = mixed["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["private_only"] == true)
        .unwrap();
    assert_eq!(private["private_ip"], "10.77.0.4");
    let static_id = &private["id"];
    assert!(apply(
        &c,
        json!({"action":"edit","id":static_id,"name":"LAN","target":"auto","network":{}})
    )
    .is_err());
    assert!(apply(&c, create(json!({"ip":"10.77.0.4"}))).is_err());
    // Paired WireGuard peers never mint or expose rules-only TUIC credentials.
    c.devices.attach(
        "tuic",
        8444,
        Endpoint::Tls {
            name: "vpn.test".into(),
            ca: "certificate".into(),
        },
        vec![],
    );
    assert!(c.devices.accounts("tuic").is_empty());
    let reopened = open();
    let state = reopened.devices.state.read();
    assert!(state.accounts[static_id.as_str().unwrap()].private_only());
    assert!(!state.accounts[other.as_str().unwrap()].private_only());
    assert!(state.store.rows[other.as_str().unwrap()]
        .feed_secret
        .is_none());
    assert!(state.store.valid_pairs());
    drop(state);

    // Paired export rejects a denied proxy target and unreserved namespace.
    let other_owner = second["id"].as_str().unwrap().to_owned();
    {
        let mut s = reopened.devices.state.write();
        s.store.rows.get_mut(&other_owner).unwrap().target = "deny".into();
    }
    assert_eq!(
        apply(
            &reopened,
            json!({"action":"export","id":other_owner,"host":"vpn.test"})
        )
        .unwrap_err(),
        "Device unavailable"
    );
    {
        let mut s = reopened.devices.state.write();
        s.store.rows.get_mut(&other_owner).unwrap().target = "auto".into();
        s.store.private_namespace_reserved = false;
    }
    assert_eq!(
        apply(
            &reopened,
            json!({"action":"export","id":other_owner,"host":"vpn.test"})
        )
        .unwrap_err(),
        "Private network policy is disabled"
    );
    assert_eq!(
        apply(&reopened, create(json!({}))).unwrap_err(),
        "Enable private networking before pairing devices"
    );
    assert!(reopened.devices.private_network_reserved());
}

#[test]
fn valid_pairs_rejects_out_of_pool_or_duplicate_addresses_and_reserves_namespace() {
    let dir = tempfile::tempdir().unwrap();
    let owner = "00000000-0000-0000-0000-000000000011";
    let peer = "00000000-0000-0000-0000-000000000012";
    let extra = "00000000-0000-0000-0000-000000000013";
    for (peer_ip, duplicate) in [
        (None, false),
        (Some("192.0.2.10"), false),
        (Some("10.77.0.9"), true),
    ] {
        let mut rows = json!({
            (owner): {"protocol":"hysteria2","name":"A","target":"auto","enabled":true,"secret":"s1","feed_secret":null,"address":null},
            (peer): {"protocol":"wireguard","name":"A","target":"auto","enabled":true,"secret":"s2","feed_secret":null,"address":peer_ip},
        });
        if duplicate {
            rows[extra] = json!({"protocol":"wireguard","name":"B","target":"auto","enabled":true,"secret":"s3","feed_secret":null,"address":peer_ip});
        }
        let store = json!({
            "revision": 1,
            "rows": rows,
            "pairs": {(owner): {"id": peer, "network": {"ip": peer_ip, "via_proxy": false, "tcp": [], "udp": []}}}
        });
        std::fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(&store).unwrap(),
        )
        .unwrap();
        let center = Center::open(dir.path());
        assert!(center.devices.state.read().broken);
    }

    // Valid persisted pair without durable marker still reserves on open and migrates on seed.
    let valid = json!({
        "revision": 1,
        "rows": {
            (owner): {"protocol":"hysteria2","name":"A","target":"auto","enabled":true,"secret":"s1","feed_secret":null,"address":null},
            (peer): {"protocol":"wireguard","name":"A","target":"auto","enabled":true,"secret":"s2","feed_secret":null,"address":"10.77.0.9"},
        },
        "pairs": {(owner): {"id": peer, "network": {"ip": "10.77.0.9", "via_proxy": false, "tcp": [], "udp": []}}}
    });
    std::fs::write(
        dir.path().join("devices.json"),
        serde_json::to_vec(&valid).unwrap(),
    )
    .unwrap();
    let center = Center::open(dir.path());
    assert!(!center.devices.state.read().broken);
    assert!(center.devices.private_network_reserved());
    center.seed_private_network_policy(None, false).unwrap();
    assert!(center.devices.state.read().store.private_namespace_reserved);
}

#[tokio::test]
async fn profile_sync_managed_snapshot_generation_and_receipts() {
    use crate::policy::profile_sync::{
        Manifest, Mode, Outcome, Receipt, Request as Query, Snapshot,
    };
    let dir = tempfile::tempdir().unwrap();
    let center = setup(dir.path());
    for protocol in ["trojan", "ss", "tuic", "hysteria2"] {
        apply(
            &center,
            json!({"action":"create","protocol":protocol,"name":protocol,"target":"auto"}),
        )
        .unwrap();
        let mut accounts = center.devices.accounts(protocol);
        let account = accounts.pop().unwrap();
        let mut doc = super::super::tests::fixture();
        doc.profile_sync = Some(serde_json::from_value(json!({"mode":"off"})).unwrap());
        doc.plans =
            serde_json::from_value(json!([{"id":"plan","profile_sync":{"mode":"rules_only"}}]))
                .unwrap();
        doc.assignments =
            serde_json::from_value(json!([{"user":account.id,"protocol":protocol,"plan":"plan"}]))
                .unwrap();
        assert_eq!(
            doc.sync_for(protocol, &account.id).unwrap().mode,
            Mode::RulesOnly
        );
        assert_eq!(doc.sync_for(protocol, "different").unwrap().mode, Mode::Off);
        doc.assignments[0].profile_sync=Some(serde_json::from_value(json!({"mode":"full","template":{"final_outbound":"gateway","final_dns":"System-DNS","route_rules":[{"action":"reject","domain":["allowed.example"]}],"dns_rules":[],"route_exclude_address":["10.0.0.0/8"]}})).unwrap());
        center.publish(center.view().revision, doc.clone()).unwrap();
        let request = |q| center.sync_response(protocol, &account, &q);
        let m: Manifest = serde_json::from_slice(&request(Query::Manifest).unwrap()).unwrap();
        assert_eq!(m.mode, Mode::Full);
        let g = m.generation;
        let raw = request(Query::Snapshot(g)).unwrap();
        assert_eq!(m.digest, super::super::profile_sync::digest(&raw));
        assert!(!std::str::from_utf8(&raw).unwrap().contains(&account.secret));
        let snap: Snapshot = serde_json::from_slice(&raw).unwrap();
        assert_eq!(snap.profile["route"]["final"], "gateway");
        assert_eq!(snap.profile["dns"]["final"], "System-DNS");
        assert_eq!(
            snap.profile["route"]["rule_set"].as_array().unwrap().len(),
            15
        );
        assert!(request(Query::Snapshot(g + 1)).is_none());
        assert!(center
            .sync_response(protocol, &accounts[0], &Query::Manifest)
            .is_none());
        let mut alias = account.clone();
        alias.rules_only = true;
        assert!(center
            .sync_response(protocol, &alias, &Query::Manifest)
            .is_none());
        for sequence in [4, 2] {
            assert!(request(Query::Receipt(Receipt {
                client: 1,
                sequence,
                active: g,
                target: g,
                outcome: Outcome::Applied
            }))
            .is_some());
        }
        assert_eq!(center.stats()["profile_sync"][&m.instance]["sequence"], 4);
        doc.assignments.clear();
        center.publish(center.view().revision, doc).unwrap();
        assert!(request(Query::Snapshot(g)).is_none());
        assert_eq!(
            serde_json::from_slice::<Manifest>(&request(Query::Manifest).unwrap())
                .unwrap()
                .mode,
            Mode::Off
        );
        apply(&center, json!({"action":"rotate","id":account.id})).unwrap();
        assert!(request(Query::Manifest).is_none());
    }
}

#[test]
fn profile_sync_private_key_is_never_exported() {
    use crate::policy::profile_sync::{Manifest, Request as Query, Snapshot};
    let dir = tempfile::tempdir().unwrap();
    let c = Center::open(dir.path());
    c.seed_private_network_policy(
        Some(PrivateNetworkPolicySpec {
            enabled: true,
            ..Default::default()
        }),
        false,
    )
    .unwrap();
    c.devices.set_private_policy_runtime(true);
    c.devices.attach(
        "wireguard",
        8000,
        Endpoint::Wireguard {
            public_key: STANDARD.encode([12; 32]),
            reserved: vec![],
            private_network: true,
        },
        vec![],
    );
    c.devices.attach(
        "trojan",
        8001,
        Endpoint::Tls {
            name: "vpn.test".into(),
            ca: "ca".into(),
        },
        vec![],
    );
    c.publish(
        0,
        serde_json::from_value(json!({"profile_sync":{"mode":"full","template":{"keepalive":15}}}))
            .unwrap(),
    )
    .unwrap();
    apply(&c, json!({"action":"create_private_wireguard","name":"wg"})).unwrap();
    apply(&c,json!({"action":"create","name":"pair","target":"auto","protocol":"trojan","network":{"via_proxy":true}})).unwrap();
    for a in c.devices.accounts("wireguard") {
        let m: Manifest =
            serde_json::from_slice(&c.sync_response("wireguard", &a, &Query::Manifest).unwrap())
                .unwrap();
        let raw = c
            .sync_response("wireguard", &a, &Query::Snapshot(m.generation))
            .unwrap();
        let snapshot: Snapshot = serde_json::from_slice(&raw).unwrap();
        assert_eq!(snapshot.keepalive, Some(15));
        assert!(snapshot.peer.is_some());
        assert_eq!(snapshot.profile.is_null(), a.private_only());
        assert!(!std::str::from_utf8(&raw).unwrap().contains(&a.secret));
    }
}

#[test]
fn profile_sync_template_boundary() {
    for value in [
        json!({"mode":"full","interval_seconds":59}),
        json!({"mode":"full","template":{"gateway_port":0}}),
        json!({"mode":"rules_only","template":{}}),
        json!({"mode":"full","template":{"route_rules":[{"inbound":"private-network"}]}}),
        json!({"mode":"full","template":{"dns_rules":[{"rules":[{"command":"unknown"}]}]}}),
    ] {
        let doc: Document = serde_json::from_value(json!({"profile_sync":value})).unwrap();
        assert!(doc.validate().is_err())
    }
}

#[test]
fn export_public_ip_adds_direct_bypass_and_keeps_valid_via_proxy_mtu() {
    let dir = tempfile::tempdir().unwrap();
    let c = setup(dir.path());
    c.publish(0, super::super::tests::fixture()).unwrap();
    c.seed_private_network_policy(
        Some(PrivateNetworkPolicySpec {
            enabled: true,
            ..Default::default()
        }),
        false,
    )
    .unwrap();
    c.devices.set_private_policy_runtime(true);
    c.devices.attach(
        "wireguard",
        51820,
        Endpoint::Wireguard {
            public_key: "public".into(),
            reserved: vec![[10, 77, 0, 2].into()],
            private_network: true,
        },
        vec![("phone".into(), "private-bootstrap".into())],
    );
    let created = apply(
        &c,
        json!({
            "action": "create",
            "name": "vm-pair",
            "target": "auto",
            "protocol": "hysteria2",
            "network": {"ip": "10.77.0.12", "via_proxy": true}
        }),
    )
    .unwrap();
    let id = created["created_id"].as_str().unwrap();

    // Public IPv4 host gets a DIRECT /32 bypass rule while keeping RFC 8200 minimum MTU=1280.
    let exported = apply(
        &c,
        json!({"action": "export", "id": id, "host": "43.160.209.254"}),
    )
    .unwrap();
    let cfg = &exported["config"];
    assert_eq!(cfg["endpoints"][0]["mtu"], 1280);
    assert_eq!(cfg["endpoints"][0]["detour"], "gateway");
    let rules = cfg["route"]["rules"].as_array().unwrap();
    assert!(rules.iter().any(|r| {
        r.get("ip_cidr") == Some(&json!(["43.160.209.254/32"]))
            && r.get("outbound") == Some(&json!("DIRECT"))
    }));

    // Public IPv6 host gets a DIRECT /128 bypass rule.
    let exported_v6 = apply(
        &c,
        json!({"action": "export", "id": id, "host": "2001:4860:4860::8888"}),
    )
    .unwrap();
    let rules_v6 = exported_v6["config"]["route"]["rules"].as_array().unwrap();
    assert!(rules_v6.iter().any(|r| {
        r.get("ip_cidr") == Some(&json!(["2001:4860:4860::8888/128"]))
            && r.get("outbound") == Some(&json!("DIRECT"))
    }));

    // Private LAN IP does not add a redundant /32 bypass rule.
    let exported_lan = apply(
        &c,
        json!({"action": "export", "id": id, "host": "192.168.1.50"}),
    )
    .unwrap();
    let rules_lan = exported_lan["config"]["route"]["rules"].as_array().unwrap();
    assert!(!rules_lan
        .iter()
        .any(|r| r.get("ip_cidr") == Some(&json!(["192.168.1.50/32"]))));

    // Disabling via_proxy keeps standard 1280 MTU and removes detour.
    apply(
        &c,
        json!({
            "action": "edit",
            "id": id,
            "name": "vm-pair",
            "target": "auto",
            "network": {"ip": "10.77.0.12", "via_proxy": false}
        }),
    )
    .unwrap();
    let direct_wg = apply(
        &c,
        json!({"action": "export", "id": id, "host": "43.160.209.254"}),
    )
    .unwrap();
    assert_eq!(direct_wg["config"]["endpoints"][0]["mtu"], 1280);
}
