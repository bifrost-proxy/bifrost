use super::*;
use tempfile::TempDir;

pub(super) fn install_studio() -> Value {
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../../examples/plugins/studio/manifest.json"
    ))
    .unwrap();
    json!({"op":"install","package":{"manifest":manifest,"script":include_str!("../../../../examples/plugins/studio/main.js"),"react":include_str!("../../../../examples/plugins/studio/view.js")}})
}
fn read(instance: &str) -> Value {
    json!({"op":"run","instance":instance,"action":"palette","input":{}})
}
fn paint(key: &str) -> Value {
    json!({"op":"run","instance":"a","action":"paint","key":key,"input":{"name":"Iris","color":"#7766CC"}})
}
pub(super) fn mount(provider: &str) -> Value {
    json!({"op":"mount","instance":"a","provider":provider,"member":"me","permissions":["browse","paint"]})
}
fn call(dir: &Path, token: &str, v: Value) -> Result<Value> {
    let (out, _) = dispatch(&mut open(dir)?, token, serde_json::from_value(v)?)?;
    Ok(out)
}
struct Lab {
    dir: TempDir,
    key: String,
}
impl Lab {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let key = initialize(dir.path()).unwrap();
        let lab = Self { dir, key };
        lab.ok(install_studio());
        for i in ["a", "b"] {
            lab.ok(json!({"op":"create","plugin":"studio","space":"demo","instance":i}));
        }
        lab
    }
    fn ok(&self, v: Value) -> Value {
        call(self.dir.path(), &self.key, v).unwrap()
    }
    fn reject(&self, v: Value) {
        assert!(call(self.dir.path(), &self.key, v).is_err())
    }
}
#[test]
fn plugins_upgrade_retains_data_and_rolls_back_failures() {
    let lab = Lab::new();
    assert!(initialize(lab.dir.path()).is_err());
    lab.reject(install_studio());
    lab.reject(json!({"op":"create","plugin":"studio","space":"demo","instance":"a"}));
    lab.ok(paint("first"));
    let member = lab.ok(mount("p"));
    let token = member["token"].as_str().unwrap();
    lab.ok(json!({"op":"disable","plugin":"studio"}));
    lab.reject(read("a"));
    lab.ok(json!({"op":"enable","plugin":"studio"}));
    assert_eq!(lab.ok(read("a"))["revision"], 1);
    let mut upgrade = install_studio();
    upgrade["package"]["manifest"]["version"] = json!("1.1.0");
    for (path, value) in [
        ("/package/manifest/data/version", json!(2)),
        ("/package/manifest/host", json!(">999.0.0")),
        ("/package/manifest/actions/0/permission", json!("net")),
        ("/package/manifest/actions/0/example", json!({"x":1})),
        ("/package/manifest/views/0/query", json!("paint")),
        (
            "/package/manifest/views/0/components/0/field",
            json!("missing"),
        ),
        ("/package/manifest/id", json!("../x")),
        ("/package/react", json!("")),
        ("/package/react", json!("Bifrost.mount((")),
        ("/package/script", json!("{broken")),
    ] {
        let mut bad = upgrade.clone();
        *bad.pointer_mut(path).unwrap() = value;
        lab.reject(bad);
        assert_eq!(
            lab.ok(json!({"op":"describe","instance":"a"}))["version"],
            "1.0.0"
        );
    }
    lab.ok(upgrade.clone());
    assert_eq!(
        call(lab.dir.path(), token, read("a")).unwrap()["output"]["total"],
        1
    );
    lab.ok(json!({"op":"uninstall","plugin":"studio"}));
    assert_eq!(lab.ok(json!({"op":"list"}))["instances"], json!([]));
    lab.reject(read("a"));
    lab.ok(upgrade);
    assert!(call(lab.dir.path(), token, read("a")).is_err());
    assert_eq!(lab.ok(read("a"))["output"]["total"], 1);
    assert_eq!(lab.ok(read("b"))["revision"], 0);
}
#[test]
fn plugins_grants_are_bound_revocable_and_attenuated() {
    let lab = Lab::new();
    let dir = lab.dir.path();
    assert!(access::manager_lease(dir, "x", "me", "session").is_none());
    let grant = lab.ok(mount("x"));
    let mut readonly = mount("y");
    readonly["permissions"] = json!(["browse"]);
    let viewer = lab.ok(readonly);
    let viewer = viewer["token"].as_str().unwrap();
    let desc = call(dir, viewer, json!({"op":"describe","instance":"a"})).unwrap();
    assert_eq!(desc["actions"].as_array().unwrap().len(), 1);
    assert_eq!(desc["views"][0]["actions"], json!([]));
    assert_eq!(
        call(dir, viewer, json!({"op":"list"})).unwrap()["instances"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let manager = access::manager_lease(dir, "x", "me", "session").unwrap();
    let mut env = std::collections::BTreeMap::new();
    manager.attach(&mut env, Some(10001));
    let token = &env["BIFROST_PLUGIN_AGENT_TOKEN"];
    assert!(access::worker_lease(dir, viewer, "x", "session", "task").is_none());
    assert!(access::worker_lease(dir, token, "x", "wrong", "task").is_none());
    assert!(access::worker_lease(dir, token, "z", "session", "task").is_none());
    let worker = access::worker_lease(dir, token, "x", "session", "task").unwrap();
    let mut env = std::collections::BTreeMap::new();
    worker.attach(&mut env, None);
    let child = &env["BIFROST_PLUGIN_AGENT_TOKEN"];
    assert!(access::worker_lease(dir, child, "x", "task", "another").is_none());
    call(dir, token, paint("first")).unwrap();
    for t in [viewer, child] {
        assert_eq!(call(dir, t, read("a")).unwrap()["output"]["total"], 1);
        for op in [
            read("b"),
            paint("x"),
            mount("z"),
            json!({"op":"audit"}),
            install_studio(),
        ] {
            assert!(matches!(call(dir, t, op), Err(Error::Denied)));
        }
    }
    let mut spoof = read("a");
    spoof["role"] = json!("owner");
    lab.reject(spoof);
    assert!(call(dir, "forged", read("a")).is_err());
    lab.ok(json!({"op":"unmount","mount":grant["mount"]}));
    lab.ok(mount("x"));
    for t in [token, child] {
        assert!(call(dir, t, read("a")).is_err());
    }
    drop(manager);
    assert!(call(dir, token, json!({"op":"list"})).is_err());
    assert!(lab
        .ok(json!({"op":"audit"}))
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["outcome"] == "rejected"));
}

#[test]
fn plugins_concurrent_writes_and_receipts() {
    let lab = Lab::new();
    let race = |same: bool| {
        std::thread::scope(|scope| {
            let tasks: Vec<_> = (0..4)
                .map(|i| {
                    let mut v = paint(if same {
                        "retry"
                    } else {
                        ["b", "c", "d", "e"][i]
                    });
                    v["revision"] = json!(if same { 0 } else { 1 });
                    let lab = &lab;
                    scope.spawn(move || call(lab.dir.path(), &lab.key, v))
                })
                .collect();
            tasks
                .into_iter()
                .map(|task| task.join().unwrap())
                .filter(Result::is_ok)
                .count()
        })
    };
    assert_eq!(race(true), 4);
    assert_eq!(race(false), 1);
    lab.reject(paint("retry"));
    lab.reject(paint(""));
    for (field, value) in [
        ("input", json!({})),
        ("generation", json!("stale")),
        ("input", json!({"name":"X","color":"oops"})),
    ] {
        let mut v = paint("test");
        v[field] = value;
        lab.reject(v);
    }
    assert_eq!(lab.ok(read("a"))["revision"], 2);
}
#[test]
fn plugins_read_and_output_contracts() {
    let lab = Lab::new();
    for (i, body) in [
        "host.get().description = 'changed';",
        "return {};",
        "while(true){}",
    ]
    .iter()
    .enumerate()
    {
        let mut package = install_studio();
        package["package"]["manifest"]["version"] = json!(format!("2.{i}.0"));
        package["package"]["script"] = json!(package["package"]["script"]
            .as_str()
            .unwrap()
            .replace("const mix", &format!("{body} const mix")));
        package["replace_digest"] =
            lab.ok(json!({"op":"history","plugin":"studio"}))["digest"].clone();
        lab.ok(package);
        lab.reject(read("a"));
        assert_eq!(
            access::instance(&open(lab.dir.path()).unwrap(), "a")
                .unwrap()
                .2,
            i as i64
        );
        lab.ok(paint(&format!("other{i}")));
    }
}

#[tokio::test]
async fn plugins_http_limits_authorization_and_conflict() {
    let lab = Lab::new();
    let post = |token: &str, v: Value| {
        let req = Request::post("/api/plugins")
            .header("x-bifrost-plugin", token)
            .body(http_body_util::Full::new(bytes::Bytes::from(v.to_string())))
            .unwrap();
        handle_at(req, None, lab.dir.path().into(), "csrf-token", None)
    };
    let key = &lab.key;
    let member = lab.ok(mount("agent-test"))["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let delegated = |role: &str, token: &str, v: Value| {
        let req = Request::post("/api/plugins")
            .header("x-bifrost-plugin", token)
            .header("x-bifrost-delegated", role)
            .body(http_body_util::Full::new(bytes::Bytes::from(v.to_string())))
            .unwrap();
        handle_at(req, None, lab.dir.path().into(), "csrf-token", None)
    };
    for role in ["agent", "member", "owner", "unknown"] {
        assert_eq!(
            delegated(role, key, paint("http")).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    assert_eq!(
        delegated("member", &member, read("a")).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        delegated("agent", &member, paint("http")).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        delegated("member", &member, json!({"op":"disable","plugin":"studio"}))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    let first = post(key, paint("http")).await;
    assert_eq!(first.status(), StatusCode::OK);
    assert_eq!(first.headers()["cache-control"], "no-store");
    assert_eq!(post("", read("a")).await.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        post(&"0".repeat(64), read("a")).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(key, json!({"op":"list","role":"owner"}))
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(key, json!("X".repeat(1024 * 1024))).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    let mut collision = paint("http");
    collision["input"]["name"] = json!("different");
    assert_eq!(post(key, collision).await.status(), StatusCode::CONFLICT);
    let req = Request::get("/api/plugins")
        .body(http_body_util::Empty::new())
        .unwrap();
    assert_eq!(
        handle_at(req, None, lab.dir.path().into(), "csrf-token", None)
            .await
            .status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    let bad_app = Request::post("/_bifrost/api/plugins/app")
        .header("origin", "https://example.test")
        .header("host", "example.test")
        .header("x-bifrost-csrf", "1")
        .header("content-type", "application/json")
        .body(http_body_util::Full::new(bytes::Bytes::from("{}")))
        .unwrap();
    assert_eq!(
        handle_at(bad_app, None, lab.dir.path().into(), "csrf-token", None)
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    // Repeated failed claims via HTTP app handler return 429 Too Many Requests.
    for idx in 0..6 {
        let req = Request::post("/_bifrost/api/plugins/app")
            .header("origin", "https://ratelimit.test")
            .header("host", "ratelimit.test")
            .header("x-bifrost-csrf", "csrf-token")
            .header("content-type", "application/json")
            .body(http_body_util::Full::new(bytes::Bytes::from(
                json!({"plugin":"studio","request":{"command":"claim","code":"0".repeat(24)}})
                    .to_string(),
            )))
            .unwrap();
        let expected = if idx < 5 {
            StatusCode::FORBIDDEN
        } else {
            StatusCode::TOO_MANY_REQUESTS
        };
        assert_eq!(
            handle_at(
                req,
                None,
                lab.dir.path().into(),
                "csrf-token",
                Some("198.51.100.77"),
            )
            .await
            .status(),
            expected
        );
    }
    let mut invalid_mount = mount("x");
    invalid_mount["permissions"] = json!(["paint"]);
    lab.reject(invalid_mount);
}

mod asynchronous;
mod lifecycle_tests;
mod records;
mod worker;

mod approval;
mod delegation;
mod family;
pub(crate) use family::{channel_family, selected_report};
mod identity;
mod policy;
mod proposal;
mod skill_pack;
pub(crate) use proposal::{create_proposal_for_lease, proposal_im_fixture};

#[test]
fn reading_private_manager_report_is_bound_to_one_reader_and_current_mount() {
    use access::channel::{parse, Outcome, Turn};
    let lab = Lab::new();
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../../examples/plugins/reading/manifest.json"
    ))
    .unwrap();
    lab.ok(json!({"op":"install","package":{"manifest":manifest,
        "script":include_str!("../../../../examples/plugins/reading/main.js"),
        "react":include_str!("../../../../examples/plugins/reading/view.js")}}));
    lab.ok(json!({"op":"create","space":"demo","plugin":"reading","instance":"desk"}));
    let mount=lab.ok(json!({"op":"mount","instance":"desk","provider":"wx","member":"reader","permissions":["browse","log"]}));
    let dir = lab.dir.path();
    call(dir,mount["token"].as_str().unwrap(),json!({"op":"run","instance":"desk","action":"record","input":{"book":"North Star","minutes":15},"key":"sample"})).unwrap();
    let query = |user: &str, text: &str| {
        Turn {
            dir: dir.to_owned(),
            provider: "wx".into(),
            member: user.into(),
            session: "private".into(),
            chat: "reader".into(),
            event: "msg".into(),
            card: None,
        }
        .run(parse(dir, text).unwrap())
    };
    assert!(parse(dir, "阅读记录 ../desk 报表").is_none());
    assert!(matches!(
        query("other", "阅读记录 报表"),
        Outcome::Message(_)
    ));
    for cmd in ["阅读记录 报表", "阅读记录 desk 报表"] {
        let Outcome::Report(lease, id) = query("reader", cmd) else {
            panic!("reading report not selected")
        };
        let tree = lease
            .render_reply("wx", "reader", "private", &id, Some)
            .unwrap();
        assert!(tree.to_string().contains("North Star"));
    }
    lab.ok(json!({"op":"unmount","mount":mount["mount"]}));
    assert!(matches!(
        query("reader", "阅读记录 报表"),
        Outcome::Message(_)
    ));
}
