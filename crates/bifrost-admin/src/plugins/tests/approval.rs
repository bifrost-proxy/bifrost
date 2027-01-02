use super::*;

fn example() -> Value {
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../../../examples/plugins/approval/manifest.json"
    ))
    .unwrap();
    json!({"op":"install","package":{"manifest":manifest,
        "script":include_str!("../../../../../examples/plugins/approval/main.js"),
        "react":include_str!("../../../../../examples/plugins/approval/view.js")}})
}
fn lab_with(pkg: Value) -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    lab.ok(pkg);
    lab.ok(json!({"op":"create","plugin":"approval","instance":"a","space":"demo"}));
    lab
}
fn grant(lab: &Lab, name: &str, permissions: Value) -> Value {
    lab.ok(json!({"op":"mount","instance":"a","provider":"local","member":name,"permissions":permissions}))
}
fn child(lab: &Lab, name: &str) -> String {
    grant(lab, name, json!(["browse", "redeem"]))["token"]
        .as_str()
        .unwrap()
        .into()
}
fn draft(key: &str) -> Value {
    json!({"op":"approval","command":"request","instance":"a","action":"debit","input":{"units":2},"key":key})
}
fn select(command: &str, t: &Value) -> Value {
    json!({"op":"approval","command":command,"instance":"a","id":t["id"]})
}
fn list() -> Value {
    json!({"op":"approval","command":"list","instance":"a"})
}
fn balance(lab: &Lab, token: &str) -> Value {
    call(
        lab.dir.path(),
        token,
        json!({"op":"run","instance":"a","action":"summary","input":{}}),
    )
    .unwrap()["output"]["balance"]
        .clone()
}
fn bind(lab: &Lab, provider: &str) -> Value {
    let challenge=lab.ok(json!({"op":"space","command":"bind","space":"demo","subject":"alex","provider":provider,"member":"me"}));
    lab.ok(json!({"op":"space","command":"confirm","challenge":challenge["challenge"]}))
}
fn leased(lease: &access::Lease) -> String {
    let mut env = std::collections::BTreeMap::new();
    lease.attach(&mut env, None);
    env.remove("BIFROST_PLUGIN_AGENT_TOKEN").unwrap()
}

#[test]
fn child_preview_is_non_mutating_and_only_parent_can_compensate_once() {
    let lab = lab_with(example());
    let dir = lab.dir.path();
    let a = child(&lab, "a");
    let b = child(&lab, "b");
    let parent = grant(&lab, "parent", json!(["browse", "review", "manage"]));
    let p = parent["token"].as_str().unwrap();
    let act = |v| call(dir, &a, v);
    let review = |v| call(dir, p, v);
    let mut preview = draft("k");
    preview["command"] = json!("preview");
    let quote = act(preview).unwrap();
    assert_eq!(quote["output"]["balance"], 98);
    assert_eq!(act(list()).unwrap(), json!([]));
    assert_eq!(balance(&lab, &a), 100);
    for bad in [
        json!({"units":-1}),
        json!({"units":0}),
        json!({"units":101}),
        json!({"member":"b","units":1}),
    ] {
        let mut req = draft("k");
        req["input"] = bad;
        assert!(act(req).is_err());
    }
    for action in ["debit", "refund", "award"] {
        let direct =
            json!({"op":"run","instance":"a","action":action,"input":{"units":2},"key":"bypass"});
        lab.reject(direct.clone());
        assert!(act(direct).is_err());
    }
    let mut req = draft("k");
    req["digest"] = json!("invalid");
    assert!(act(req.clone()).is_err());
    req["digest"] = quote["digest"].clone();
    let t = act(req.clone()).unwrap();
    assert_eq!(t["id"], quote["id"]);
    assert_eq!(act(req.clone()).unwrap()["id"], t["id"]);
    req["input"]["units"] = json!(1);
    assert!(act(req).is_err());
    assert_eq!(call(dir, &b, list()).unwrap(), json!([]));
    assert!(act(select("approve", &t)).is_err());
    assert!(act(select("execute", &t)).is_err());
    assert!(review(select("cancel", &t)).is_err());
    assert!(review(draft("own")).is_err());
    assert_eq!(review(list()).unwrap()[0]["input"]["units"], 2);
    assert_eq!(review(select("approve", &t)).unwrap()["status"], "approved");
    assert!(review(select("approve", &t)).is_err());
    assert!(review(select("execute", &t)).is_err());
    lab.reject(select("execute", &t));
    assert!(call(dir, &b, select("execute", &t)).is_err());
    let mut forged = select("execute", &t);
    forged["input"] = json!({"units":10});
    assert!(act(forged).is_err());
    assert_eq!(balance(&lab, &a), 100);
    let first = act(select("execute", &t)).unwrap();
    assert_eq!(first["status"], "executed");
    assert_eq!(act(select("execute", &t)).unwrap(), first);
    assert_eq!(balance(&lab, &a), 98);
    assert_eq!(balance(&lab, &b), 100);
    assert!(act(select("undo", &t)).is_err());
    let undo = review(select("undo", &t)).unwrap();
    assert_eq!(undo["status"], "compensated");
    assert_eq!(review(select("undo", &t)).unwrap(), undo);
    lab.reject(select("undo", &t));
    assert!(act(select("execute", &t)).is_err());
    assert_eq!(balance(&lab, &a), 100);
    let db = open(dir).unwrap();
    for table in ["record_rows", "receipts"] {
        assert_eq!(
            db.fixture()
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
    }
    let doc: String = db
        .fixture()
        .query_row("SELECT doc FROM approval_requests", [], |r| r.get(0))
        .unwrap();
    assert!(!doc.contains(&a) && !doc.contains(p));
}

#[test]
fn same_subject_on_two_providers_cannot_approve_even_after_manager_drop() {
    let lab = lab_with(example());
    let dir = lab.dir.path();
    lab.ok(json!({"op":"space","command":"role","space":"demo","role":"editor","plugin":"approval","permissions":["browse","redeem","review","manage"]}));
    lab.ok(
        json!({"op":"space","command":"assign","space":"demo","subject":"alex","role":"editor"}),
    );
    let first = bind(&lab, "one");
    let second = bind(&lab, "two");
    let alias = second["token"].as_str().unwrap();
    let manager = access::manager_lease(dir, "one", "me", "private-turn").unwrap();
    let token = leased(&manager);
    let worker = access::worker_lease(dir, &token, "one", "private-turn", "task").unwrap();
    let t = call(dir, &token, draft("alias")).unwrap();
    // Under Stage 2, worker can inspect and preview approval-policy actions,
    // but can never approve, reject, cancel, execute, or undo them.
    let worker_tok = leased(&worker);
    let listed = call(dir, &worker_tok, list()).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["can_review"], false);
    assert_eq!(listed[0]["can_cancel"], false);
    assert_eq!(listed[0]["can_execute"], false);
    let mut worker_preview = draft("second");
    worker_preview["command"] = json!("preview");
    assert_eq!(
        call(dir, &worker_tok, worker_preview).unwrap()["status"],
        "preview"
    );
    for forbidden in [
        select("approve", &t),
        select("reject", &t),
        select("cancel", &t),
        select("execute", &t),
        select("undo", &t),
    ] {
        assert!(call(dir, &worker_tok, forbidden).is_err());
    }
    drop(manager);
    assert!(call(dir, &token, list()).is_err());
    for cmd in ["approve", "reject"] {
        assert!(call(dir, alias, select(cmd, &t)).is_err());
    }
    lab.ok(select("approve", &t));
    assert_eq!(
        call(dir, alias, select("execute", &t)).unwrap()["output"]["balance"],
        98
    );
    let next = call(dir, first["token"].as_str().unwrap(), draft("second")).unwrap();
    lab.ok(select("approve", &next));
    lab.ok(json!({"op":"space","command":"unbind","binding":first["binding"]}));
    bind(&lab, "one");
    assert!(call(dir, alias, select("execute", &next)).is_err());
    assert_eq!(lab.ok(list())[0]["status"], "stale");
    let doc: String = open(dir)
        .unwrap()
        .fixture()
        .query_row(
            "SELECT doc FROM approval_requests ORDER BY rowid LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!doc.contains("private-turn") && !doc.contains(&token));
}

#[test]
fn cancelled_rejected_expired_and_changed_requests_never_post() {
    let lab = lab_with(example());
    let a = child(&lab, "child");
    let act = |v| call(lab.dir.path(), &a, v);
    for command in ["reject", "cancel", "expire", "revoke"] {
        let t = act(draft(command)).unwrap();
        match command {
            "cancel" => {
                lab.ok(select("approve", &t));
                act(select("cancel", &t)).unwrap();
            }
            "reject" => {
                lab.ok(select("reject", &t));
            }
            "expire" => {
                open(lab.dir.path())
                    .unwrap()
                    .fixture()
                    .execute(
                        "UPDATE approval_requests SET doc=json_set(doc,'$.expires',0) WHERE id=?",
                        [t["id"].as_str().unwrap()],
                    )
                    .unwrap();
                lab.reject(select("approve", &t));
                assert_eq!(act(list()).unwrap()[0]["status"], "expired");
            }
            _ => {
                let p = grant(&lab, "reviewer", json!(["browse", "review", "manage"]));
                call(
                    lab.dir.path(),
                    p["token"].as_str().unwrap(),
                    select("approve", &t),
                )
                .unwrap();
                lab.ok(json!({"op":"unmount","mount":p["mount"]}));
            }
        }
        assert!(act(select("execute", &t)).is_err());
    }
    assert_eq!(balance(&lab, &a), 100);
    let t = act(draft("one")).unwrap();
    let other = act(draft("two")).unwrap();
    lab.ok(select("approve", &t));
    lab.ok(select("approve", &other));
    act(select("execute", &t)).unwrap();
    assert!(act(select("execute", &other)).is_err());
    assert_eq!(act(list()).unwrap()[0]["status"], "stale");
    let next = act(draft("next")).unwrap();
    lab.ok(select("approve", &next));
    for op in ["disable", "enable"] {
        lab.ok(json!({"op":op,"plugin":"approval"}));
    }
    assert!(act(select("execute", &next)).is_err());
    assert_eq!(balance(&lab, &a), 98);
}

#[test]
fn queued_effect_and_ledger_roll_back_together_and_cannot_be_undone() {
    let mut pkg = example();
    pkg["package"]["manifest"]["capabilities"] =
        json!([{"id":"changed","kind":"event","action":"debit","resource":"points.changed"}]);
    pkg["package"]["script"] = json!(pkg["package"]["script"].as_str().unwrap().replace(
        "const { member, approval }",
        r#"host.events.emit("points.changed", {units}); const { member, approval }"#
    ));
    let lab = lab_with(pkg);
    let dir = lab.dir.path();
    let a = child(&lab, "one");
    let act = |v| call(dir, &a, v);
    assert!(act(draft("one")).is_err());
    let mut grant = json!({"op":"jobs","instance":"a","command":"preview","capability":"changed"});
    grant["confirm"] = lab.ok(grant.clone())["confirm"].clone();
    grant["command"] = json!("grant");
    lab.ok(grant);
    let t = act(draft("one")).unwrap();
    lab.ok(select("approve", &t));
    let db = open(dir).unwrap();
    db.fixture().execute_batch("CREATE TRIGGER fail_receipt BEFORE INSERT ON receipts BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(act(select("execute", &t)).is_err());
    assert_eq!(balance(&lab, &a), 100);
    assert_eq!(lab.ok(list())[0]["status"], "approved");
    assert_eq!(db.fixture().query_row("SELECT (SELECT count(*) FROM async_jobs)+(SELECT count(*) FROM audit WHERE outcome='executed')",[],|r|r.get::<_,i64>(0)).unwrap(),0);
    db.fixture()
        .execute_batch("DROP TRIGGER fail_receipt")
        .unwrap();
    let out = act(select("execute", &t)).unwrap();
    assert_eq!(out["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(act(select("execute", &t)).unwrap(), out);
    lab.reject(select("undo", &t));
}

#[test]
fn invalid_rules_and_unconfirmed_removal_are_rejected() {
    let lab = lab_with(example());
    for changes in [
        json!({"action":"summary","permission":"review","ttl":1}),
        json!({"action":"debit","permission":"unknown","ttl":60}),
        json!({"action":"debit","permission":"review","ttl":0}),
        json!({"action":"debit","permission":"review","ttl":10,"compensate":"debit"}),
    ] {
        let mut pkg = example();
        pkg["package"]["manifest"]["approvals"] = json!([changes]);
        assert!(serde_json::from_value::<Package>(pkg["package"].clone())
            .unwrap()
            .validate()
            .is_err());
    }
    let mut upgrade = example();
    upgrade["package"]["manifest"]["version"] = json!("1.1.0");
    upgrade["package"]["manifest"]["approvals"] = json!([]);
    upgrade["replace_digest"] =
        lab.ok(json!({"op":"history","plugin":"approval"}))["digest"].clone();
    lab.reject(upgrade.clone());
    upgrade["confirm_permissions"] = json!(true);
    lab.ok(upgrade);
}

#[test]
fn racing_execution_and_compensation_write_once() {
    let lab = lab_with(example());
    let dir = lab.dir.path();
    let kid = child(&lab, "a");
    let t = call(dir, &kid, draft("racing")).unwrap();
    lab.ok(select("approve", &t));
    for (cmd, actor) in [("execute", &kid), ("undo", &lab.key)] {
        let request = select(cmd, &t);
        std::thread::scope(|s| {
            let once = || call(dir, actor, request.clone()).unwrap();
            let a = s.spawn(once);
            let b = s.spawn(once);
            assert_eq!(a.join().unwrap(), b.join().unwrap());
        });
    }
    assert_eq!(balance(&lab, &kid), 100);
    assert_eq!(lab.ok(list())[0]["status"], "compensated");
    assert_eq!(
        open(dir)
            .unwrap()
            .fixture()
            .query_row("SELECT count(*) FROM record_rows", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn compensation_must_not_destroy_original_record() {
    let mut pkg = example();
    pkg["package"]["script"] = json!(pkg["package"]["script"].as_str().unwrap().replace(
        "return { returned: units }",
        r#"host.db.remove("ledger", id); return { returned: units }"#
    ));
    let lab = lab_with(pkg);
    let dir = lab.dir.path();
    let kid = child(&lab, "a");
    let t = call(dir, &kid, draft("remove")).unwrap();
    lab.ok(select("approve", &t));
    call(dir, &kid, select("execute", &t)).unwrap();
    lab.reject(select("undo", &t));
    assert_eq!(balance(&lab, &kid), 98);
    assert_eq!(lab.ok(list())[0]["status"], "executed");
}

#[test]
fn jobs_cannot_invoke_protected_event_listener() {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let mut pkg = install_studio();
    pkg["package"]["manifest"]["approvals"] =
        json!([{"action":"onSwatch","permission":"paint","ttl":60}]);
    lab.ok(pkg);
    lab.ok(json!({"op":"create","instance":"a","plugin":"studio","space":"demo"}));
    let mut grant =
        json!({"op":"jobs","instance":"a","command":"preview","capability":"swatchEvent"});
    grant["confirm"] = lab.ok(grant.clone())["confirm"].clone();
    grant["command"] = json!("grant");
    lab.ok(grant);
    lab.ok(json!({"op":"events","command":"subscribe","instance":"a","topic":"swatch.added","action":"onSwatch"}));
    let mut req = paint("event");
    req["action"] = json!("announce");
    let receipt = lab.ok(req);
    assert!(jobs::tick(&mut open(lab.dir.path()).unwrap()).unwrap());
    let job = lab.ok(json!({"op":"jobs","instance":"a","command":"show","job":receipt["jobs"][0]}));
    assert_ne!(job["status"], "succeeded");
    assert_eq!(lab.ok(read("a"))["revision"], 1);
}
