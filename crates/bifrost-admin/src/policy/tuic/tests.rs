use super::*;
use crate::policy::{tests::fixture, Binding};
use http_body_util::BodyExt;
use serde_json::Value;

fn doc() -> Document {
    let mut d = fixture();
    d.bindings.push(Binding {
        protocol: "tuic".into(),
        user: "tablet".into(),
        target: "auto".into(),
        device: "desk".into(),
    });
    d.routes[0].transport = Some("fakeip-tcp".into());
    d.sets[0]
        .entries
        .extend([".EXAMPLE.ORG".into(), "::1".into(), "192.0.2.1".into()]);
    d
}

fn get(url: &str) -> Request<()> {
    Request::get(url).body(()).unwrap()
}
async fn body(res: Response<Full<Bytes>>) -> Value {
    assert_eq!(res.status(), 200);
    serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap()
}

#[tokio::test]
async fn projection_and_negotiation() {
    let dir = tempfile::tempdir().unwrap();
    let center = Arc::new(Center::open(dir.path()));
    let feed = TuicRuleFeed::new(center.clone(), "tablet");
    let mut d = doc();
    center.publish(0, d.clone()).unwrap();
    let names = json!({"version":3,"rules":[{"domain_suffix":["example.org"]}]});
    let empty = json!({"version":3,"rules":[]});
    for rule in ["gateway", "local", "fakeip", "tcp", "ipv4"] {
        let expected = if matches!(rule, "local" | "ipv4") {
            &empty
        } else {
            &names
        };
        for url in [
            format!("/v1/rules?rule={rule}"),
            format!("/v1/rules?rule={rule}&client=sing-box&format=source"),
        ] {
            assert_eq!(&body(feed.response(&get(&url))).await, expected);
        }
    }
    let exact = body(feed.response(&get("/v1/rules?set=media"))).await;
    assert_eq!(exact["rules"][0]["domain_suffix"], json!(["example.org"]));
    assert_eq!(
        exact["rules"][1]["ip_cidr"],
        json!(["192.0.2.0/24", "192.0.2.1/32", "::1/128"])
    );
    d.routes[0].transport = Some("tcp".into());
    center.publish(1, d.clone()).unwrap();
    assert_eq!(
        body(feed.response(&get("/v1/rules?rule=ipv4"))).await,
        names
    );
    d.groups[0].options.push("local".into());
    d.groups[0].default = "local".into();
    center.publish(2, d.clone()).unwrap();
    assert_eq!(
        body(feed.response(&get("/v1/rules?rule=gateway"))).await,
        empty
    );
    assert_eq!(
        body(feed.response(&get("/v1/rules?rule=local"))).await,
        names
    );
    d.sets[0].srs = Some("https://raw.githubusercontent.com/a/b/c.srs".into());
    center.publish(3, d.clone()).unwrap();
    assert_eq!(feed.response(&get("/v1/rules?set=media")).status(), 422);
    d.routes.clear();
    center.publish(4, d).unwrap();
    assert_eq!(feed.response(&get("/v1/rules?set=media")).status(), 404);
}

#[tokio::test]
async fn authorization_precedes_cache_and_query() {
    let dir = tempfile::tempdir().unwrap();
    let center = Arc::new(Center::open(dir.path()));
    let feed = TuicRuleFeed::new(center.clone(), "tablet");
    let mut d = doc();
    let url = "/v1/rules?rule=gateway";
    assert_eq!(feed.response(&get(url)).status(), 404);
    center.publish(0, d.clone()).unwrap();
    assert_eq!(
        TuicRuleFeed::new(center.clone(), "phone")
            .response(&get(url))
            .status(),
        404
    );
    for path in [
        "/_bifrost/api/policy",
        "/v1/rules?set=missing",
        "/profiles/x",
    ] {
        assert_eq!(feed.response(&get(path)).status(), 404);
    }
    for path in [
        "/v1/rules",
        "/v1/rules?rule=no",
        "/v1/rules?client=other&set=media",
        "/v1/rules?set=media&rule=local",
        "/v1/rules?set=media&format=binary",
        "/v1/rules?set=media&set=x",
        "/v1/rules?rule=gateway&rule=local",
        "/v1/rules?rule=local&other=x",
    ] {
        assert_eq!(feed.response(&get(path)).status(), 400);
    }
    assert_eq!(
        feed.response(&Request::post(url).body(()).unwrap())
            .status(),
        404
    );
    let mut req = get(url);
    let res = feed.response(&req);
    req.headers_mut()
        .insert(header::IF_NONE_MATCH, res.headers()[header::ETAG].clone());
    assert_eq!(feed.response(&req).status(), 304);
    d.sets[0].entries.push("new.test".into());
    center.publish(1, d.clone()).unwrap();
    assert_eq!(
        body(feed.response(&req)).await["rules"][0]["domain_suffix"],
        json!(["example.org", "new.test"])
    );
    center.rollback(2, 1).unwrap();
    assert_eq!(feed.response(&req).status(), 304);
    d.bindings.last_mut().unwrap().target = "deny".into();
    center.publish(3, d).unwrap();
    assert_eq!(feed.response(&req).status(), 404);
    std::fs::write(dir.path().join("policies.json"), "malformed").unwrap();
    let broken = TuicRuleFeed::new(Arc::new(Center::open(dir.path())), "tablet");
    assert_eq!(broken.response(&req).status(), 404);
}

#[tokio::test]
async fn serve_inside_stream_without_tcp_listener() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir().unwrap();
    let center = Arc::new(Center::open(dir.path()));
    center.publish(0, doc()).unwrap();
    let feed = TuicRuleFeed::new(center, "tablet");
    let (mut client, server) = tokio::io::duplex(4096);
    let task = tokio::spawn(feed.serve(server));
    client
        .write_all(b"GET /v1/rules?set=media HTTP/1.1\r\nHost: rules.bifrost.invalid\r\n\r\n")
        .await
        .unwrap();
    let mut text = String::new();
    client.read_to_string(&mut text).await.unwrap();
    task.await.unwrap().unwrap();
    assert!(text.starts_with("HTTP/1.1 200") && text.contains("example.org"));
    assert!(!text.contains("tablet") && !text.contains("sg.test"));
}

#[tokio::test]
async fn private_feeds_follow_identity_cache_and_revocation() {
    let dir = tempfile::tempdir().unwrap();
    let center = Arc::new(Center::open(dir.path()));
    let mut d = doc();
    d.bindings.push(Binding {
        user: "other".into(),
        ..d.bindings.last().unwrap().clone()
    });
    d.assignments=serde_json::from_value(json!([{"protocol":"tuic","user":"tablet","rules":[{"pattern":"private.test","target":"reject"}]}])).unwrap();
    center.publish(0, d.clone()).unwrap();
    let feed = TuicRuleFeed::new(center.clone(), "tablet");
    for query in [
        "policy=a",
        "policy=local&rule=local",
        "policy=reject&set=media",
        "policy=reject&user=other",
    ] {
        assert_eq!(
            feed.response(&get(&format!("/v1/rules?{query}"))).status(),
            400
        );
    }
    let mut req = get("/v1/rules?policy=reject");
    let r = feed.response(&req);
    req.headers_mut()
        .insert(header::IF_NONE_MATCH, r.headers()[header::ETAG].clone());
    assert_eq!(
        body(r).await["rules"][0]["domain_suffix"],
        json!(["private.test"])
    );
    assert_eq!(feed.response(&req).status(), 304);
    let other = TuicRuleFeed::new(center.clone(), "other");
    assert_eq!(body(other.response(&req)).await["rules"], json!([]));
    assert_eq!(
        center.stats()["fetches"]["tuic/tablet"]["policy:reject"]["revision"],
        1
    );
    d.bindings[2].target = "deny".into();
    center.publish(1, d).unwrap();
    assert_eq!(feed.response(&req).status(), 404);
    assert_eq!(
        center.stats()["fetches"]["tuic/tablet"]["policy:reject"]["revision"],
        1
    );
}

#[test]
fn startup_feeds_require_published_protocol_and_user() {
    let dir = tempfile::tempdir().unwrap();
    let c = Arc::new(Center::open(dir.path()));
    let mut d = fixture();
    let status = |p, u: &str| {
        TuicRuleFeed::for_protocol(c.clone(), p, u)
            .response(&get("/v1/rules?rule=gateway"))
            .status()
    };
    c.publish(0, d.clone()).unwrap();
    assert_eq!(status("trojan", "phone"), 200);
    assert_eq!(status("trojan", "other"), 404);
    assert_eq!(status("ss", "phone"), 404);
    d.bindings[0].target = "deny".into();
    c.publish(1, d).unwrap();
    assert_eq!(status("trojan", "phone"), 404);
}

#[tokio::test]
async fn profile_sync_requires_explicit_authenticated_transport() {
    use crate::policy::{
        devices::Endpoint,
        profile_sync::{Outcome, Receipt, Request as Query, HOST},
    };
    let dir = tempfile::tempdir().unwrap();
    let c = Arc::new(Center::open(dir.path()));
    c.devices.attach(
        "tuic",
        8088,
        Endpoint::Tls {
            name: "vpn.test".into(),
            ca: "ca".into(),
        },
        vec![],
    );
    let create = Request::post("/")
        .body(Full::new(Bytes::from(
            json!({"revision":0,"action":"create","name":"test","protocol":"tuic","target":"auto"})
                .to_string(),
        )))
        .unwrap();
    assert_eq!(
        crate::policy::devices::handle(create, c.clone())
            .await
            .status(),
        200
    );
    c.publish(
        0,
        serde_json::from_value(json!({"profile_sync":{"mode":"full"}})).unwrap(),
    )
    .unwrap();
    let a = c.devices.accounts("tuic").pop().unwrap();
    let f = TuicRuleFeed::new(c, &a.id);
    let req = Request::get(Query::Manifest.path())
        .header("host", HOST)
        .body(())
        .unwrap();
    assert_eq!(f.response(&req).status(), 404);
    let f = f.authenticated(&a);
    let res = f.response(&req);
    assert_eq!(res.headers()["cache-control"], "no-store");
    let g = body(res).await["generation"].as_u64().unwrap();
    let req = Request::get(Query::Snapshot(g).path())
        .header("host", HOST)
        .header("bifrost-generation", g)
        .body(())
        .unwrap();
    assert_eq!(f.response(&req).status(), 200);
    let r = Receipt {
        client: 1,
        sequence: 1,
        target: g,
        active: g,
        outcome: Outcome::Applied,
    };
    let req = Request::post(Query::Receipt(r.clone()).path())
        .header("host", HOST)
        .header("bifrost-receipt", serde_json::to_string(&r).unwrap())
        .body(())
        .unwrap();
    assert_eq!(f.response(&req).status(), 200);
    for url in [
        "/v1/profile/manifest?user=alice",
        "/v1/profile/snapshot",
        "/v1/profile/receipt",
    ] {
        assert_eq!(
            f.response(&Request::get(url).header("host", HOST).body(()).unwrap())
                .status(),
            404
        );
    }
}
