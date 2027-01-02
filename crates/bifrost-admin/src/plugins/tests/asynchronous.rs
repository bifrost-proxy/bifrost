use super::*;

pub(super) fn job(command: &str, capability: &str) -> Value {
    json!({"op":"jobs","instance":"a","command":command,"capability":capability})
}
pub(super) fn show(id: &Value) -> Value {
    json!({"op":"jobs","command":"show","instance":"a","job":id})
}
fn event(cmd: &str) -> Value {
    json!({"op":"events","command":cmd,"instance":"a","topic":"swatch.added","action":"onSwatch"})
}
fn announce(key: &str) -> Value {
    let mut req = paint(key);
    req["action"] = json!("announce");
    req
}
impl Lab {
    pub(super) fn grant_cap(&self, name: &str) {
        let mut grant = job("grant", name);
        grant["confirm"] = self.ok(job("preview", name))["confirm"].clone();
        self.ok(grant.clone());
        self.reject(grant);
    }

    pub(super) fn drain_one(&self) {
        assert!(jobs::tick(&mut open(self.dir.path()).unwrap()).unwrap())
    }
}

#[test]
fn transactional_events_replay_rollback_and_authenticated_delivery() {
    let lab = Lab::new();
    let cmds = json!({"op":"jobs","command":"list","instance":"a"});
    let grant = lab.ok(mount("p"));
    let token = grant["token"].as_str().unwrap();
    for req in [
        cmds.clone(),
        event("subscribe"),
        job("preview", "swatchEvent"),
    ] {
        assert!(matches!(
            call(lab.dir.path(), token, req),
            Err(Error::Denied)
        ));
    }
    lab.reject(announce("retry"));
    assert_eq!(lab.ok(read("a"))["revision"], 0);
    lab.grant_cap("swatchEvent");
    lab.ok(event("subscribe"));
    let first = lab.ok(announce("retry"));
    assert_eq!(first, lab.ok(announce("retry")));
    let id = &first["jobs"][0];
    assert_eq!(lab.ok(show(id))["status"], "queued");
    let mut other = announce("private");
    other["instance"] = json!("b");
    lab.reject(other);
    let mut forged = json!({"op":"run","action":"onSwatch","instance":"a","input":{"event":{"id":id,"payload":paint("a")["input"]}},"key":"direct"});
    lab.reject(forged.clone());
    forged["event"] = json!({"id":id});
    lab.reject(forged);
    assert_eq!(lab.ok(cmds.clone())["jobs"].as_array().unwrap().len(), 1);
    lab.drain_one();
    let done = lab.ok(show(id));
    assert_eq!(done["result"]["total"], 1);
    assert_eq!(done["status"], "succeeded");
    assert_eq!(lab.ok(read("a"))["revision"], 2);
    assert_eq!(lab.ok(read("b"))["revision"], 0);
    assert!(!jobs::tick(&mut open(lab.dir.path()).unwrap()).unwrap());
    assert_eq!(lab.ok(announce("retry")), first);
    assert_eq!(lab.ok(cmds)["jobs"].as_array().unwrap().len(), 1);
}

#[test]
fn revoked_credential_grant_generation_and_replaced_route_block_delivery() {
    let lab = Lab::new();
    lab.grant_cap("swatchEvent");
    lab.ok(event("subscribe"));
    let grant = lab.ok(mount("p"));
    let receipt = call(
        lab.dir.path(),
        grant["token"].as_str().unwrap(),
        announce("member"),
    )
    .unwrap();
    lab.ok(json!({"op":"unmount","mount":grant["mount"]}));
    lab.drain_one();
    assert_eq!(lab.ok(show(&receipt["jobs"][0]))["status"], "failed");
    let replaced = lab.ok(announce("replaced"));
    lab.ok(json!({"op":"events","command":"unsubscribe","instance":"a","topic":"swatch.added"}));
    lab.ok(event("subscribe"));
    lab.drain_one();
    assert_eq!(lab.ok(show(&replaced["jobs"][0]))["status"], "failed");
    let revoked = lab.ok(announce("revoked"));
    lab.ok(job("revoke", "swatchEvent"));
    assert_eq!(lab.ok(show(&revoked["jobs"][0]))["status"], "cancelled");
    lab.reject(announce("again"));
    lab.grant_cap("swatchEvent");
    let stale = lab.ok(announce("stale"));
    for op in ["disable", "enable"] {
        lab.ok(json!({"op":op,"plugin":"studio"}));
    }
    lab.drain_one();
    assert_eq!(lab.ok(show(&stale["jobs"][0]))["status"], "failed");
    lab.reject(announce("stale-grant"));
    assert_eq!(lab.ok(read("a"))["output"]["total"], 0);
}

#[test]
fn retries_recover_expired_claim_and_stop_at_limit() {
    let lab = Lab::new();
    lab.grant_cap("swatchEvent");
    lab.ok(event("subscribe"));
    let mut bad = announce("bad");
    bad["input"]["color"] = json!("invalid");
    let failed = lab.ok(bad);
    let db = open(lab.dir.path()).unwrap();
    db.fixture()
        .execute(
            "UPDATE async_jobs SET status='running',attempts=1,ready=0,lease='expired'",
            [],
        )
        .unwrap();
    for (status, count) in [("queued", 2), ("failed", 3)] {
        lab.drain_one();
        let detail = lab.ok(show(&failed["jobs"][0]));
        assert_eq!(detail["status"], status);
        assert_eq!(detail["attempts"], count);
        assert!(detail["error"].as_str().is_some());
        db.fixture()
            .execute("UPDATE async_jobs SET ready=0", [])
            .unwrap();
    }
    assert!(!jobs::tick(&mut open(lab.dir.path()).unwrap()).unwrap());
    assert_eq!(lab.ok(read("a"))["revision"], 1);
}

#[test]
fn invalid_capability_resources_are_rejected_during_install() {
    let lab = Lab::new();
    for (kind, resource) in [
        ("storage", "../out"),
        ("storage", "a//b"),
        ("storage", "C:\\file"),
        ("storage", "/etc/passwd"),
        ("http", "http://example.test/"),
        ("http", "http://169.254.169.254/"),
        ("http", "http://127.0.0.1:18880/a/%2e%2e/b"),
        ("http", "https://user:pass@example.test/path"),
        ("ai", "https://example.test/path?token=x"),
        ("tool", "shell"),
        ("plugin", "a/b/c"),
        ("event", "job.completed"),
        ("notify", "provider"),
    ] {
        let mut p = install_studio()["package"].take();
        p["manifest"]["capabilities"][0]["resource"] = json!(resource);
        p["manifest"]["capabilities"][0]["kind"] = json!(kind);
        assert!(
            serde_json::from_value::<Package>(p)
                .unwrap()
                .validate()
                .is_err(),
            "{resource}"
        );
    }
    lab.reject(
        json!({"op":"events","instance":"a","command":"subscribe","topic":"*","action":"paint"}),
    );
    lab.reject(json!({"op":"jobs","instance":"a","command":"list","role":"owner"}));
}

pub(super) fn async_package() -> Value {
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../../../examples/plugins/async-lab/manifest.json"
    ))
    .unwrap();
    json!({"op":"install","package":{"manifest":manifest,"script":include_str!("../../../../../examples/plugins/async-lab/main.js")}})
}
pub(super) fn lab_with(package: Value) -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    lab.ok(package);
    lab.ok(json!({"op":"create","plugin":"async-lab","space":"demo","instance":"a"}));
    lab
}
pub(super) fn submit(cap: &str, params: Value) -> Value {
    json!({"op":"run","instance":"a","action":"submit","key":fresh(),"input":{"capability":cap,"params":params}})
}
pub(super) fn approve(id: &Value, code: &Value) -> Value {
    json!({"op":"jobs","command":"approve","instance":"a","job":id,"confirm":code})
}
pub(super) fn list_jobs() -> Value {
    json!({"op":"jobs","instance":"a","command":"list"})
}
pub(super) fn subscribe(topic: &str) -> Value {
    json!({"op":"events","command":"subscribe","instance":"a","topic":topic,"action":"receive"})
}

#[test]
fn owner_only_review_local_storage_tools_and_result_events() {
    let lab = lab_with(async_package());
    for name in [
        "digest", "qr", "file", "alert", "reminder", "news", "classify",
    ] {
        lab.grant_cap(name)
    }
    let member=lab.ok(json!({"op":"mount","instance":"a","provider":"test","member":"test","permissions":["operate"]}));
    let token = member["token"].as_str().unwrap();
    for (cap, payload) in [
        ("file", json!({"op":"write","content":"a","path":"b"})),
        ("file", json!({"op":"read","path":"b"})),
        ("file", json!({"op":"exec"})),
        ("digest", json!({"text":"x".repeat(8193)})),
        ("news", json!({"url":"https://example.test/"})),
        ("alert", json!({"message":"m","confirm":true})),
        ("classify", json!({"prompt":"test","token":"secret"})),
        ("reminder", json!({"at":now()-1,"payload":{}})),
        ("reminder", json!({"at":now()+60,"payload":{}})),
    ] {
        lab.reject(submit(cap, payload))
    }
    let request = submit("alert", json!({"message":"New palette"}));
    let id = &call(lab.dir.path(), token, request).unwrap()["jobs"][0];
    assert!(!jobs::tick(&mut open(lab.dir.path()).unwrap()).unwrap());
    let review = lab.ok(show(id));
    let approve_request = approve(id, &review["confirm"]);
    assert!(call(lab.dir.path(), token, approve_request.clone()).is_err());
    lab.reject(approve(id, &json!("bad")));
    lab.ok(approve_request.clone());
    lab.reject(approve_request);
    lab.drain_one();
    assert_eq!(lab.ok(list_jobs())["inbox"][0]["message"], "New palette");
    for (cap, payload, field, want) in [
        (
            "file",
            json!({"op":"write","content":"ok"}),
            "ok",
            json!(true),
        ),
        ("file", json!({"op":"read"}), "content", json!("ok")),
        ("file", json!({"op":"delete"}), "ok", json!(true)),
        ("file", json!({"op":"read"}), "content", Value::Null),
        ("qr", json!({"text":"ok"}), "width", json!(21)),
    ] {
        let id = &lab.ok(submit(cap, payload))["jobs"][0];
        lab.drain_one();
        let result = lab.ok(show(id));
        assert_eq!(result["status"], "succeeded");
        assert_eq!(result["result"][field], want);
    }
    lab.ok(subscribe("job.completed"));
    let id = &lab.ok(submit("digest", json!({"text":"abc"})))["jobs"][0];
    lab.drain_one();
    lab.drain_one();
    let latest = lab.ok(json!({"op":"run","instance":"a","action":"latest","input":{}}));
    assert_eq!(latest["output"]["last"]["payload"]["job"], *id);
    assert_eq!(
        latest["output"]["last"]["payload"]["result"]["sha256"],
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    lab.ok(subscribe("studio.reminder"));
    let due = now() + 120;
    let id = &lab.ok(submit(
        "reminder",
        json!({"at":due,"payload":{"title":"event"}}),
    ))["jobs"][0];
    let preview = lab.ok(show(id));
    assert_eq!(preview["runs_utc_ms"], json!([due * 1000]));
    lab.ok(approve(id, &preview["confirm"]));
    assert!(!jobs::tick(&mut open(lab.dir.path()).unwrap()).unwrap());
    lab.ok(json!({"op":"jobs","instance":"a","command":"cancel","job":id}));
    assert_eq!(lab.ok(show(id))["status"], "cancelled");
}

#[test]
fn cross_instance_requires_same_space_authorized_actor_and_pinned_target() {
    let lab = lab_with(async_package());
    lab.ok(install_studio());
    lab.ok(json!({"op":"create","plugin":"studio","instance":"second","space":"other"}));
    lab.reject(job("preview", "snapshot"));
    open(lab.dir.path())
        .unwrap()
        .fixture()
        .execute(
            "UPDATE instances SET space='demo' WHERE instance='second'",
            [],
        )
        .unwrap();
    lab.grant_cap("snapshot");
    let active = || {
        let catalog = lab.ok(list_jobs());
        catalog["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["capability"]["id"] == "snapshot" && v["granted"] == true)
    };
    assert!(active());
    let member = lab.ok(
        json!({"op":"mount","instance":"a","provider":"p","member":"m","permissions":["operate"]}),
    );
    assert!(call(
        lab.dir.path(),
        member["token"].as_str().unwrap(),
        submit("snapshot", json!({}))
    )
    .is_err());
    lab.reject(submit("snapshot", json!({"actor":"owner"})));
    let id = &lab.ok(submit("snapshot", json!({})))["jobs"][0];
    lab.ok(approve(id, &lab.ok(show(id))["confirm"]));
    lab.drain_one();
    assert_eq!(lab.ok(show(id))["result"]["total"], 0);
    let id = &lab.ok(submit("snapshot", json!({})))["jobs"][0];
    lab.ok(approve(id, &lab.ok(show(id))["confirm"]));
    for op in ["disable", "enable"] {
        lab.ok(json!({"op":op,"plugin":"studio"}));
    }
    lab.drain_one();
    assert_eq!(lab.ok(show(id))["status"], "failed");
    lab.reject(submit("snapshot", json!({})));
    assert!(!active());
    lab.grant_cap("snapshot");
    assert!(active());
}

#[test]
fn outbox_rejects_recursive_handlers_and_partial_batches() {
    let mut package = async_package();
    package["package"]["manifest"]["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"repeat","action":"receive","kind":"event","resource":"studio.update"}));
    let js = package["package"]["script"]
        .as_str()
        .unwrap()
        .replace(
            "const received",
            "host.events.emit('studio.update', {}); const received",
        )
        .replace(
            "return { index:",
            "if(capability==='broken')host.jobs.enqueue('digest',{text:'a'}); return { index:",
        );
    package["package"]["script"] = json!(js);
    let lab = lab_with(package);
    for name in ["digest", "update", "repeat"] {
        lab.grant_cap(name)
    }
    lab.reject(submit("broken", json!({})));
    assert_eq!(lab.ok(list_jobs())["jobs"], json!([]));
    lab.ok(subscribe("studio.update"));
    lab.ok(submit("update", json!({})));
    lab.drain_one();
    lab.drain_one();
    let jobs = lab.ok(list_jobs());
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(jobs["jobs"][0]["error"], "recursive job chain");
    for _ in 0..58 {
        lab.ok(submit("digest", json!({"text":"x"})));
    }
    lab.reject(submit("digest", json!({"text":"over quota"})));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bounded_network_and_ai_use_only_preapproved_methods() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let mut package = async_package();
    for cap in package["package"]["manifest"]["capabilities"]
        .as_array_mut()
        .unwrap()
    {
        if cap["kind"] == "http" {
            cap["resource"] = json!(format!("{base}/data"))
        }
        if cap["kind"] == "ai" {
            cap["resource"] = json!(format!("{base}/ai"))
        }
    }
    let server = tokio::spawn(async move {
        for (method, status, text) in [
            ("GET /data", 200, "ok".into()),
            (
                "POST /ai",
                200,
                json!({"choices":[{"message":{"content":"cool"}}]}).to_string(),
            ),
            ("GET /data", 200, "x".repeat(12289)),
            ("GET /data", 302, String::new()),
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![];
            while !request.ends_with(b"\r\n\r\n") {
                request.push(socket.read_u8().await.unwrap());
                assert!(request.len() < 8192);
            }
            let headers = String::from_utf8(request).unwrap();
            assert!(headers.starts_with(method));
            assert!(!headers.to_lowercase().contains("authorization:"));
            if method.starts_with("POST") {
                let len = headers
                    .to_lowercase()
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("content-length: ")
                            .and_then(|s| s.parse::<usize>().ok())
                    })
                    .unwrap();
                let mut data = vec![0; len];
                socket.read_exact(&mut data).await.unwrap();
                let body: Value = serde_json::from_slice(&data).unwrap();
                assert_eq!(body["messages"][0]["content"], "blue");
            }
            socket.write_all(format!("HTTP/1.1 {status} response\r\nContent-Length: {}\r\nLocation: /other\r\nConnection: close\r\n\r\n{text}",text.len()).as_bytes()).await.unwrap();
        }
    });
    tokio::task::spawn_blocking(move || {
        let lab = lab_with(package);
        lab.grant_cap("news");
        lab.grant_cap("classify");
        for (cap, payload, expected) in [
            ("news", json!({}), Some("ok")),
            ("classify", json!({"prompt":"blue"}), Some("cool")),
            ("news", json!({}), None),
            ("news", json!({}), None),
        ] {
            let id = &lab.ok(submit(cap, payload))["jobs"][0];
            lab.ok(approve(id, &lab.ok(show(id))["confirm"]));
            lab.drain_one();
            let result = lab.ok(show(id));
            assert_eq!(
                result["status"],
                if expected.is_some() {
                    "succeeded"
                } else {
                    "failed"
                }
            );
            assert_eq!(result["result"]["text"].as_str(), expected);
        }
    })
    .await
    .unwrap();
    server.await.unwrap();
}
