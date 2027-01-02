use super::*;
pub(super) fn fixture() -> Document {
    serde_json::from_value(json!({
 "nodes":[{"id":"sg","endpoint":"trojan://sg.test:8443","credential":"SG"}],
 "sets":[{"id":"media","entries":["example.org","192.0.2.0/24"]}],
 "groups":[{"id":"video","options":["sg","direct"],"default":"sg","mode":"select"}],
 "routes":[{"set":"media","group":"video"}],
 "bindings":[{"protocol":"trojan","user":"phone","target":"auto"},{"protocol":"ss","user":"phone","target":"direct"}]
 })).unwrap()
}
#[test]
fn udp_tunnel_policy_keys_are_isolated_by_protocol() {
    for protocol in ["hysteria2", "tuic", "wireguard"] {
        let mut doc = fixture();
        doc.bindings[0].protocol = protocol.to_string();
        doc.validate().unwrap();
        assert_eq!(doc.decide(protocol, "phone", "example.org").target, "sg");
        assert_eq!(doc.decide("ss", "phone", "example.org").target, "direct");
        assert_eq!(
            doc.decide("trojan", "phone", "example.org").target,
            "inherit"
        );
    }
}
#[test]
fn routing() {
    let mut doc = fixture();
    doc.validate().unwrap();
    for h in ["a.EXAMPLE.org", "example.org", "192.0.2.1"] {
        assert_eq!(doc.decide("trojan", "phone", h).target, "sg");
        assert_eq!(doc.decide("ss", "phone", h).target, "direct");
    }
    assert_eq!(
        doc.decide("trojan", "other", "example.org").target,
        "inherit"
    );
    assert_eq!(
        doc.decide("trojan", "phone", "notexample.org").target,
        "inherit"
    );
    doc.bindings[0].target = "deny".into();
    assert_eq!(doc.decide("trojan", "phone", "example.org").target, "deny");
}
#[test]
fn publish_and_recover() {
    let dir = tempfile::tempdir().unwrap();
    let center = Center::open(dir.path());
    assert!(center.publish(0, fixture()).is_ok());
    assert!(center.publish(0, Document::default()).is_err());
    center.publish(1, Document::default()).unwrap();
    let loaded = Center::open(dir.path());
    loaded.rollback(2, 1).unwrap();
    assert_eq!(loaded.view().revision, 3);
    assert!(loaded.rollback(3, 99).is_err());
    assert_eq!(loaded.view().document, fixture());
    std::fs::write(dir.path().join("policies.json"), "invalid").unwrap();
    assert!(Center::open(dir.path()).view().broken);
}
#[test]
fn reject_bad_documents() {
    let doc = fixture();
    for change in [
        "trojan://bad:pass@host:88",
        "hysteria2://bad:pass@host:8445",
        "tuic://uuid:pass@host:8446",
        "http://host:9",
        "trojan://host:9?env=X",
        "hysteria2://host:8445?env=X",
        "trojan://host",
    ] {
        let mut d = doc.clone();
        d.nodes[0].endpoint = change.into();
        assert!(d.validate().is_err(), "expected invalid endpoint: {change}");
    }
    // Reject invalid udp_relay_mode or using udp_relay_mode on non-TUIC nodes
    {
        let mut d = doc.clone();
        d.nodes[0].udp_relay_mode = Some("native".into());
        assert!(d.validate().is_err());
    }
    {
        let mut d = doc.clone();
        d.nodes[0].endpoint = "tuic://sg.example.org:8446".into();
        d.nodes[0].udp_relay_mode = Some("bogus".into());
        assert!(d.validate().is_err());
    }
    {
        let mut d = doc.clone();
        d.nodes[0].endpoint = "hysteria2://sg.example.org:8445".into();
        d.nodes[0].tls = Some(NodeTls {
            server_name: Some("bad host!".into()),
        });
        assert!(d.validate().is_err());
    }
    // Valid hysteria2 and tuic upstream nodes serialize and resolve proxy rules properly.
    {
        let mut d = doc.clone();
        d.nodes.push(Node {
            id: "sg-hy2".into(),
            endpoint: "hysteria2://sg.example.org:8445".into(),
            credential: "SG_HY2".into(),
            tls: Some(NodeTls {
                server_name: Some("sg.example.org".into()),
            }),
            udp_relay_mode: None,
        });
        d.nodes.push(Node {
            id: "sg-tuic".into(),
            endpoint: "tuic://sg.example.org:8446".into(),
            credential: "SG_TUIC".into(),
            tls: Some(NodeTls {
                server_name: Some("sg.example.org".into()),
            }),
            udp_relay_mode: Some("native".into()),
        });
        d.validate().unwrap();
        assert_eq!(
            d.decide_target("sg-hy2", "example.org").proxy.as_deref(),
            Some("hysteria2://sg.example.org:8445?env=SG_HY2&sni=sg.example.org")
        );
        assert_eq!(
            d.decide_target("sg-tuic", "example.org").proxy.as_deref(),
            Some("tuic://sg.example.org:8446?env=SG_TUIC&sni=sg.example.org&udp_relay_mode=native")
        );
    }
    let mut d = doc.clone();
    d.bindings.push(d.bindings[0].clone());
    assert!(d.validate().is_err());
    let mut d = doc.clone();
    d.groups[0].options.clear();
    assert!(d.validate().is_err());
    let mut d = doc.clone();
    d.nodes.clear();
    assert!(d.validate().is_err());
    let mut d = doc.clone();
    d.sets.clear();
    assert!(d.validate().is_err());
    let mut d = doc;
    d.groups.clear();
    assert!(d.validate().is_err());
}

#[test]
fn history_limit_and_sources() {
    let dir = tempfile::tempdir().unwrap();
    let center = Center::open(dir.path());
    for i in 0..12 {
        center.publish(i, fixture()).unwrap();
    }
    assert_eq!(center.view().history.len(), 10);
    assert!(center.rollback(12, 1).is_err());
    let mut doc = fixture();
    doc.nodes[0].id = "auto".into();
    assert!(doc.validate().is_err());
    doc = fixture();
    doc.sets[0].entries = vec!["::1".into()];
    doc.validate().unwrap();
    assert_eq!(doc.decide("trojan", "phone", "::1").target, "sg");
    doc.sets[0].srs = Some("http://invalid".into());
    assert!(doc.validate().is_err());
    doc.sets[0].srs = None;
    doc.sets[0].entries = vec!["a b".into()];
    assert!(doc.validate().is_err());
}
#[tokio::test]
async fn feed_is_loopback_only_and_reloadable() {
    let dir = tempfile::tempdir().unwrap();
    let center = Arc::new(Center::open(dir.path()));
    let file = dir.path().join("feeds.json");
    std::fs::write(&file, "[]").unwrap();
    let public = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    assert!(serve(center.clone(), public, file.clone()).await.is_err());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(serve(center, listener, file));
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for _ in 0..100 {
        if let Ok(response) = client.get(format!("http://{addr}/other")).send().await {
            assert_eq!(response.status(), 404);
            assert_eq!(response.headers()["cache-control"], "private, no-store");
            task.abort();
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("feed did not listen")
}
#[test]
fn counters_are_revision_scoped() {
    let dir = tempfile::tempdir().unwrap();
    let center = Center::open(dir.path());
    let old = center.publish(0, fixture()).unwrap();
    let hit = old.document.decide("trojan", "phone", "example.org");
    center.observe(&old, "trojan", "phone", &hit);
    assert_eq!(
        center.stats()["accounts"]["trojan/phone"]["last_set"],
        "media"
    );
    center.publish(1, Document::default()).unwrap();
    center.observe(&old, "trojan", "phone", &hit);
    assert_eq!(center.stats()["accounts"], json!({}));
}
