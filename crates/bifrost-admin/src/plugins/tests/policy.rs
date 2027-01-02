use super::*;

fn install() -> Value {
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../../../examples/plugins/policy/manifest.json"
    ))
    .unwrap();
    json!({"op":"install","package":{"manifest":manifest,
        "script":include_str!("../../../../../examples/plugins/policy/main.js")}})
}

fn setup(package: Value) -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    lab.ok(package);
    lab.ok(json!({"op":"create","plugin":"policy","space":"demo","instance":"a"}));
    for (role, permissions) in [
        ("reader", json!(["browse"])),
        ("admin", json!(["browse", "manage"])),
    ] {
        lab.ok(json!({"op":"space","command":"role","space":"demo","role":role,"plugin":"policy","permissions":permissions}));
    }
    lab
}

fn bind(lab: &Lab, subject: &str, role: &str, provider: &str) -> String {
    if !role.is_empty() {
        lab.ok(
            json!({"op":"space","command":"assign","space":"demo","subject":subject,"role":role}),
        );
    }
    let pending=lab.ok(json!({"op":"space","command":"bind","space":"demo","subject":subject,"provider":provider,"member":"local"}));
    lab.ok(json!({"op":"space","command":"confirm","challenge":pending["challenge"]}))["token"]
        .as_str()
        .unwrap()
        .to_string()
}
fn summary() -> Value {
    json!({"op":"run","instance":"a","action":"summary","input":{}})
}
fn annotate(id: &str, key: &str) -> Value {
    json!({"op":"run","instance":"a","action":"annotate","input":{"id":id,"note":"edited"},"key":key})
}
fn award(member: &Value, delta: i64) -> Value {
    json!({"op":"run","instance":"a","action":"award","input":{"member":member,"delta":delta,"note":"shared","review":99},"key":format!("k{delta}")})
}
fn who(lab: &Lab, token: &str) -> Value {
    call(lab.dir.path(), token, summary()).unwrap()["output"]["member"].clone()
}

// Exercise a deliberately uncooperative action through the real QuickJS bridge.
fn probe(script: &str) -> Value {
    let mut package = install();
    let src = package["package"]["script"].as_str().unwrap();
    package["package"]["script"] = json!(src.replace(
        "if (note.length",
        &format!("const db = host.db, c = 'ledger'; {script} if (note.length")
    ));
    package
}

#[test]
fn policy_same_subject_shares_rows_and_receipts_but_cross_subject_does_not() {
    let lab = setup(install());
    let dir = lab.dir.path();
    let a = bind(&lab, "alex", "reader", "one");
    let b = bind(&lab, "alex", "", "two");
    let other = bind(&lab, "bea", "reader", "three");
    let manager = bind(&lab, "parent", "admin", "four");
    let member = who(&lab, &a);
    assert_eq!(member, who(&lab, &b));
    assert_ne!(member, who(&lab, &other));
    assert!(call(dir, &a, award(&member, 1)).is_err());
    assert!(call(dir, &manager, award(&json!("alex"), 1)).is_err());
    call(dir, &manager, award(&member, 5)).unwrap();
    call(dir, &manager, award(&who(&lab, &other), 9)).unwrap();
    let data = call(dir, &b, summary()).unwrap();
    assert_eq!(
        data["output"],
        json!({"member":member,"balance":5,"count":1,
            "rows":[{"id":"entry-0","member":member,"delta":5,"note":"shared"}]})
    );
    let write = annotate("entry-0", "once");
    let receipt = call(dir, &a, write.clone()).unwrap();
    assert_eq!(receipt, call(dir, &b, write.clone()).unwrap());
    assert!(receipt["output"]["entry"].get("review").is_none());
    assert!(call(dir, &other, write).is_err());
    let data = call(dir, &manager, summary()).unwrap();
    assert_eq!(data["revision"], 3);
    assert_eq!(data["output"]["balance"], 14);
    assert_eq!(data["output"]["rows"][1]["review"], 99);
    assert_eq!(data["output"]["rows"][1]["note"], "edited");
    let describe = json!({"op":"describe","instance":"a"});
    let access = call(dir, &a, describe.clone()).unwrap();
    assert_eq!(
        access["record_access"]["ledger"],
        json!({
            "own":{"read":["delta","member","note"],"write":["note"],"remove":false},
            "all":{"read":[],"write":[],"remove":false}
        })
    );
    assert_eq!(
        call(dir, &manager, describe).unwrap()["record_access"]["ledger"]["all"]["remove"],
        true
    );
    let visible = lab.ok(json!({"op":"records","instance":"a"}));
    assert_eq!(visible["ledger"]["policy"]["owner"], "member");
    assert!(call(dir, &a, json!({"op":"records","instance":"a"})).is_err());
}

#[test]
fn policy_filtered_cursors_indexes_and_aggregates_include_only_visible_staged_rows() {
    let lab = setup(probe(
        r#"
        if(id==="continue") return {entry:db.query(c,{after:Number(note),limit:1})};
        if (db.get(c,"entry-0")!==null || db.get(c,"entry-2")!==null) throw Error();
        db.batch([{op:"update",collection:c,id:"entry-1",data:{note:"edited"}},
                  {op:"update",collection:c,id:"entry-3",data:{note:"again"}}]);
        const page=db.query(c,{limit:1});
        const next=db.query(c,{after:page.next,limit:1});
        const desc=db.query(c,{limit:1,descending:true});
        const last=db.query(c,{after:desc.next,limit:1,descending:true});
        return {entry:{page,next,desc,last,
            filtered:db.query(c,{where:{note:"edited",member:host.context.member}}),
            total:db.aggregate(c),previous:db.aggregate(c,{where:{note:"shared"}}),
            sums:["min","max","avg","sum"].map(op=>db.aggregate(c,{field:"delta",op})),
            current:db.aggregate(c,{op:"sum",field:"delta",where:{note:"edited"}})}};
    "#,
    ));
    let a = bind(&lab, "alex", "reader", "one");
    let other = bind(&lab, "bea", "reader", "two");
    let member = who(&lab, &a);
    let theirs = who(&lab, &other);
    for (id, delta) in [
        (&theirs, 20),
        (&member, 2),
        (&theirs, 30),
        (&member, 4),
        (&theirs, 40),
    ] {
        lab.ok(award(id, delta));
    }
    let response = call(lab.dir.path(), &a, annotate("entry-1", "edit")).unwrap();
    let out = &response["output"]["entry"];
    assert_eq!(out["total"], 2);
    assert_eq!(out["previous"], 0);
    assert_eq!(out["sums"], json!([2, 4, 3, 6]));
    assert_eq!(out["current"], 2);
    assert_eq!(out["page"]["next"], 1);
    assert_eq!(out["desc"]["next"], 1);
    assert!(out["next"]["next"].is_null() && out["last"]["next"].is_null());
    assert_eq!(out["page"]["rows"], out["last"]["rows"]);
    assert_eq!(out["desc"]["rows"], out["next"]["rows"]);
    assert_eq!(out["filtered"]["rows"], out["page"]["rows"]);
    assert_eq!(out["page"]["rows"][0]["id"], "entry-1");
    assert_eq!(out["next"]["rows"][0]["id"], "entry-3");
    assert!(!out.to_string().contains("review"));
    let mut resume = annotate("continue", "resume");
    resume["input"]["note"] = json!(out["page"]["next"].to_string());
    let resumed = call(lab.dir.path(), &a, resume.clone()).unwrap();
    assert_eq!(resumed["output"]["entry"], out["next"]);
    let other_page = call(lab.dir.path(), &other, resume).unwrap();
    assert_eq!(other_page["output"]["entry"]["rows"][0]["id"], "entry-2");
    assert!(!other_page.to_string().contains("review"));
    assert_eq!(lab.ok(summary())["output"]["rows"][1]["review"], 99);
}

#[test]
fn policy_hidden_operands_forged_owners_and_unauthorized_batch_poison_the_action() {
    for attack in [
        "db.query(c,{where:{review:99}})",
        "db.aggregate(c,{where:{review:99}})",
        "db.aggregate(c,{op:'sum',field:'review'})",
        "db.update(c,id,{review:98})",
        "db.update(c,id,{delta:999})",
        "db.update(c,id,{member:'f'.repeat(64)})",
        "db.update(c,'entry-1',{note:'not mine'})",
        "db.remove(c,id)",
        "db.remove(c,'entry-1')",
        "db.insert(c,'self',{delta:1,note:'own',review:1})",
        "db.batch([{op:'update',collection:c,id,data:{note:'ok'}},{op:'update',collection:c,id:'entry-1',data:{note:'no'}}])",
    ] {
        let lab=setup(probe(&format!("db.update(c,id,{{note:'staged'}}); try{{ {attack} }}catch(_){{}}")));
        let a=bind(&lab,"alex","reader","red");
        let b=bind(&lab,"bea","reader","blue");
        lab.ok(award(&who(&lab,&a),2));
        lab.ok(award(&who(&lab,&b),4));
        assert!(call(lab.dir.path(),&a,annotate("entry-0","bad")).is_err(),"{attack}");
        let summary=lab.ok(summary());
        assert_eq!(summary["revision"],2);
        assert_eq!(summary["output"]["rows"][1]["note"],"shared");
    }
}

#[test]
fn policy_own_inserts_use_host_identity_and_delete_requires_a_separate_grant() {
    let mut package = probe(
        r#"
        const data={note:"test",review:1,delta:3};
        if(id==="spoof") data.member="f".repeat(64);
        if(id==="change") {db.update(c,"own",{member:"f".repeat(64)});return {entry:{}};}
        if(id==="delete") {
            db.remove(c,"own");return {entry:{count:db.aggregate(c),removed:db.get(c,"own")}};
        }
        db.insert(c,id,data);
        return {entry:db.get(c,id)};
    "#,
    );
    let rule = &mut package["package"]["manifest"]["collections"]["ledger"]["policy"]["rules"][0];
    rule["write"] = json!(["member", "note", "review", "delta"]);
    rule["remove"] = json!(true);
    let lab = setup(package);
    let a = bind(&lab, "alex", "reader", "red");
    let b = bind(&lab, "bea", "reader", "blue");
    let run = |token: &str, op: &str| call(lab.dir.path(), token, annotate(op, op));
    assert!(run(&a, "spoof").is_err());
    let own = run(&a, "own").unwrap();
    assert_eq!(
        own["output"]["entry"],
        json!({"member":who(&lab,&a),"note":"test","delta":3})
    );
    assert!(run(&a, "change").is_err());
    assert!(run(&b, "delete").is_err());
    assert_eq!(
        run(&a, "delete").unwrap()["output"]["entry"],
        json!({"count":0,"removed":null})
    );
    assert_eq!(lab.ok(summary())["output"]["count"], 0);
}

#[test]
fn policy_composes_all_and_own_without_extending_private_filters_to_shared_rows() {
    let mut package = probe(
        r#"
        return {entry:{rows:db.query(c,{}).rows,
            byNote:db.query(c,{where:{note:"shared"}}).rows,
            count:db.aggregate(c),sum:db.aggregate(c,{field:"delta",op:"sum"})}};
    "#,
    );
    let rules = &mut package["package"]["manifest"]["collections"]["ledger"]["policy"]["rules"];
    rules
        .as_array_mut()
        .unwrap()
        .push(json!({"permission":"browse","scope":"all","read":["member"]}));
    let lab = setup(package);
    let a = bind(&lab, "alex", "reader", "red");
    let b = bind(&lab, "bea", "reader", "blue");
    lab.ok(award(&who(&lab, &a), 5));
    let other = who(&lab, &b);
    lab.ok(award(&other, 12));
    let result = call(lab.dir.path(), &a, annotate("entry-0", "mix")).unwrap();
    let entry = &result["output"]["entry"];
    assert_eq!(entry["rows"][1]["data"], json!({"member":other}));
    assert_eq!(entry["byNote"], json!([entry["rows"][0]]));
    assert_eq!(entry["count"], 2);
    assert_eq!(entry["sum"], 5);
}

#[test]
fn policy_rejects_invalid_rules_and_defaults_to_deny() {
    for invalid in [
        Value::Null,
        json!({"owner":"delta","rules":[]}),
        json!({"owner":"member","rules":[{"permission":"unknown","scope":"own","read":["delta"]}]}),
        json!({"owner":"member","rules":[{"permission":"browse","scope":"own","read":["missing"]}]}),
        json!({"owner":"member","rules":[{"permission":"browse","scope":"any","remove":true}]}),
        json!({"owner":"member","rules":[{"permission":"browse","scope":"own","write":["note","note"]}]}),
    ] {
        let mut pkg = install();
        pkg["package"]["manifest"]["collections"]["ledger"]["policy"] = invalid;
        assert!(!serde_json::from_value::<Package>(pkg["package"].take())
            .is_ok_and(|p| p.validate().is_ok()));
    }
    let mut pkg = install();
    pkg["package"]["manifest"]["collections"]["ledger"]["policy"]["rules"] = json!([]);
    let lab = setup(pkg);
    let a = bind(&lab, "alex", "admin", "red");
    assert!(call(lab.dir.path(), &a, summary()).is_err());
    assert!(call(lab.dir.path(), &a, award(&who(&lab, &lab.key), 5)).is_err());
    assert_eq!(lab.ok(summary())["output"]["count"], 0);
}

#[test]
fn policy_upgrade_and_rollback_check_relaxation_and_revoke_grants() {
    let lab = setup(install());
    let a = bind(&lab, "alex", "reader", "red");
    lab.ok(award(&who(&lab, &a), 2));
    let update = |version: &str| {
        let mut pkg = install();
        pkg["replace_digest"] = lab.ok(json!({"op":"history","plugin":"policy"}))["digest"].clone();
        pkg["package"]["manifest"]["version"] = json!(version);
        pkg
    };
    let mut narrow = update("1.1.0");
    narrow["package"]["manifest"]["collections"]["ledger"]["policy"]["rules"][0]["write"] =
        json!([]);
    lab.ok(narrow);
    assert!(call(lab.dir.path(), &a, annotate("entry-0", "try")).is_err());
    assert_eq!(
        call(lab.dir.path(), &a, summary()).unwrap()["output"]["balance"],
        2
    );
    lab.reject(json!({"op":"rollback","plugin":"policy","version":"1.0.0"}));
    let mut widen = update("1.2.0");
    let collection = &mut widen["package"]["manifest"]["collections"]["ledger"];
    collection["policy"]["rules"][0]["scope"] = json!("all");
    lab.reject(widen.clone());
    widen["confirm_permissions"] = json!(true);
    let mut changed = widen.clone();
    changed["package"]["manifest"]["collections"]["ledger"]["policy"]["owner"] = json!("note");
    lab.reject(changed);
    assert_eq!(lab.ok(widen)["grants_revoked"], true);
    assert!(call(lab.dir.path(), &a, summary()).is_err());
    let mut share = update("1.3.0");
    share["package"]["manifest"]["collections"]["ledger"]
        .as_object_mut()
        .unwrap()
        .remove("policy");
    share["confirm_permissions"] = json!(true);
    lab.reject(share.clone()); // even confirmation cannot replace the scope
    share["package"]["manifest"]["collections"]["ledger"]["shared"] = json!(true);
    share["confirm_permissions"] = json!(false);
    lab.reject(share.clone());
    share["confirm_permissions"] = json!(true);
    assert_eq!(lab.ok(share)["grants_revoked"], true);
    assert_eq!(lab.ok(summary())["output"]["balance"], 2);
}

#[test]
fn policy_revocation_blocks_old_receipt_even_when_action_remains_allowed() {
    let lab = setup(install());
    let a = bind(&lab, "alex", "admin", "red");
    let b = bind(&lab, "alex", "", "blue");
    lab.ok(award(&who(&lab, &a), 2));
    let edit = annotate("entry-0", "original");
    assert_eq!(
        call(lab.dir.path(), &a, edit.clone()).unwrap()["output"]["entry"]["review"],
        99
    );
    lab.ok(json!({"op":"space","command":"override","subject":"alex","space":"demo","instance":"a","permissions":["browse"]}));
    assert!(matches!(
        call(lab.dir.path(), &b, edit),
        Err(Error::Conflict)
    ));
    let result = call(lab.dir.path(), &b, annotate("entry-0", "new")).unwrap();
    assert_eq!(result["revision"], 3);
    assert!(result["output"]["entry"].get("review").is_none());
}

#[test]
fn policy_revocation_between_snapshot_and_commit_discards_staged_changes() {
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };
    static WAITING: AtomicBool = AtomicBool::new(false);
    let lab = setup(install());
    let token = bind(&lab, "alex", "admin", "red");
    lab.ok(award(&who(&lab, &token), 2));
    let mut reader = open(lab.dir.path()).unwrap();
    reader
        .fixture_mut()
        .busy_handler(Some(|tries| {
            WAITING.store(true, Ordering::Release);
            std::thread::sleep(Duration::from_millis(5));
            tries < 1000
        }))
        .unwrap();
    let mut writer = open(lab.dir.path()).unwrap();
    let lock = writer.write().unwrap();
    // WAL lets JS read the old grant, then blocks its final IMMEDIATE transaction.
    let pending = std::thread::spawn(move || {
        dispatch(
            &mut reader,
            &token,
            serde_json::from_value(annotate("entry-0", "race")).unwrap(),
        )
    });
    for _ in 0..1000 {
        if WAITING.load(Ordering::Acquire) || pending.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(WAITING.load(Ordering::Acquire));
    lock.fixture()
        .execute(
            "INSERT INTO identity_overrides VALUES('demo','alex','a',?)",
            [r#"["browse"]"#],
        )
        .unwrap();
    lock.commit().unwrap();
    assert!(matches!(pending.join().unwrap(), Err(Error::Denied)));
    let result = lab.ok(summary());
    assert_eq!(result["revision"], 1);
    assert_eq!(result["output"]["rows"][0]["note"], "shared");
}

#[test]
fn policy_member_debit_binds_owner_without_an_owner_write_grant_and_worker_only_reads() {
    let mut pkg = install();
    let m = &mut pkg["package"]["manifest"];
    m["permissions"] = json!(["browse", "manage", "redeem"]);
    m["mounts"]
        .as_array_mut()
        .unwrap()
        .push(json!(["browse", "redeem"]));
    m["collections"]["ledger"]["policy"]["rules"]
        .as_array_mut()
        .unwrap()
        .push(json!({"permission":"redeem","scope":"own","write":["delta","note","review"]}));
    m["actions"].as_array_mut().unwrap().push(json!({
        "id":"debit","description":"Spend points","permission":"redeem","mode":"write",
        "input":{"units":"integer","note":"string"},"output":{"balance":"integer"},
        "example":{"units":2,"note":"book"}
    }));
    let source = pkg["package"]["script"].as_str().unwrap();
    pkg["package"]["script"] = json!(source.replacen(
        "summary(_, host)",
        r#"
        debit({units,note},host) {
            const balance = () => host.db.aggregate("ledger",{op:"sum",field:"delta"});
            if(units <= 0 || balance() < units) throw Error();
            host.db.insert("ledger","debit",{delta:-units,note,review:0});
            return {balance:balance()};
        },
        summary(_, host)"#,
        1
    ));
    let lab = setup(pkg);
    let dir = lab.dir.path();
    lab.ok(json!({"op":"space","command":"role","space":"demo","role":"spender","plugin":"policy","permissions":["browse","redeem"]}));
    let a = bind(&lab, "alex", "spender", "red");
    let b = bind(&lab, "alex", "", "blue");
    let other = bind(&lab, "bea", "reader", "green");
    lab.ok(award(&who(&lab, &a), 5));
    lab.ok(award(&who(&lab, &other), 20));
    let debit = json!({"op":"run","instance":"a","action":"debit","key":"book","input":{"units":2,"note":"book"}});
    let mut forged = debit.clone();
    forged["input"]["member"] = who(&lab, &other);
    assert!(call(dir, &a, forged).is_err());
    let mut excess = debit.clone();
    excess["input"]["units"] = json!(6);
    assert!(call(dir, &a, excess).is_err());
    let lease_key = |lease: &access::Lease| {
        let mut env = std::collections::BTreeMap::new();
        lease.attach(&mut env, None);
        env.remove("BIFROST_PLUGIN_AGENT_TOKEN").unwrap()
    };
    let manager = access::manager_lease(dir, "red", "local", "s").unwrap();
    let worker = access::worker_lease(dir, &lease_key(&manager), "red", "s", "task").unwrap();
    let key = lease_key(&worker);
    assert!(call(dir, &key, debit.clone()).is_err());
    let desc = call(dir, &key, json!({"op":"describe","instance":"a"})).unwrap();
    assert_eq!(desc["record_access"]["ledger"]["own"]["write"], json!([]));
    let receipt = call(dir, &lease_key(&manager), debit.clone()).unwrap();
    assert_eq!(receipt["output"]["balance"], 3);
    assert_eq!(call(dir, &b, debit).unwrap(), receipt);
    let data = call(dir, &key, summary()).unwrap();
    assert_eq!(data["output"]["balance"], 3);
    assert_eq!(data["output"]["rows"][0]["member"], who(&lab, &a));
    assert!(data["output"]["rows"][0].get("review").is_none());
    assert_eq!(
        call(dir, &other, summary()).unwrap()["output"]["balance"],
        20
    );
}

#[test]
fn policy_role_scope_isolates_team_rows_and_prevents_cross_team_escalation() {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let manifest = json!({
        "id": "team_ledger",
        "title": "Team Ledger",
        "version": "1.0.0",
        "host": ">=0.0.243, <1",
        "permissions": ["browse", "team_edit", "manage"],
        "mounts": [
            ["browse"],
            ["browse", "team_edit"],
            ["browse", "team_edit", "manage"]
        ],
        "data": {"version": 1, "fields": {}, "initial": {}},
        "collections": {
            "tasks": {
                "fields": {
                    "owner": "string",
                    "team": "string",
                    "title": "string",
                    "points": "integer",
                    "audit_note": "string"
                },
                "indexes": ["owner", "team"],
                "policy": {
                    "owner": "owner",
                    "scope_field": "team",
                    "rules": [
                        {
                            "permission": "browse",
                            "scope": "role",
                            "read": ["owner", "team", "title", "points"]
                        },
                        {
                            "permission": "team_edit",
                            "scope": "role",
                            "write": ["owner", "team", "title", "points"]
                        },
                        {
                            "permission": "manage",
                            "scope": "all",
                            "read": ["owner", "team", "title", "points", "audit_note"],
                            "write": ["owner", "team", "title", "points", "audit_note"],
                            "remove": true
                        }
                    ]
                }
            }
        },
        "actions": [
            {
                "id": "seed",
                "description": "Insert a team task",
                "mode": "write",
                "permission": "manage",
                "input": {"id": "string", "owner": "string", "team": "string", "title": "string", "points": "integer"},
                "example": {"id": "t1", "owner": "", "team": "alpha", "title": "Init", "points": 1},
                "output": {"ok": "boolean"}
            },
            {
                "id": "list_tasks",
                "description": "List visible tasks",
                "mode": "read",
                "permission": "browse",
                "input": {},
                "example": {},
                "output": {"rows": "array", "total": "integer", "sum": "integer"}
            },
            {
                "id": "edit_task",
                "description": "Edit a task",
                "mode": "write",
                "permission": "team_edit",
                "input": {"id": "string", "title": "string", "team": "string"},
                "example": {"id": "t1", "title": "Updated", "team": ""},
                "output": {"ok": "boolean"}
            },
            {
                "id": "add_team_task",
                "description": "Create a task for a teammate",
                "mode": "write",
                "permission": "team_edit",
                "input": {"id": "string", "owner": "string", "team": "string", "title": "string"},
                "example": {"id": "t4", "owner": "", "team": "alpha", "title": "Peer"},
                "output": {"ok": "boolean"}
            }
        ],
        "views": []
    });
    let script = r#"({
        seed({id, owner, team, title, points}, host) {
            host.db.insert("tasks", id, {owner, team, title, points, audit_note: "secret"});
            return {ok: true};
        },
        list_tasks(_, host) {
            const page = host.db.query("tasks", {limit: 20});
            const total = host.db.aggregate("tasks");
            const sum = host.db.aggregate("tasks", {op: "sum", field: "points"}) ?? 0;
            return {rows: page.rows, total, sum};
        },
        edit_task({id, title, team}, host) {
            const patch = team ? {title, team} : {title};
            host.db.update("tasks", id, patch);
            return {ok: true};
        },
        add_team_task({id, owner, team, title}, host) {
            host.db.insert("tasks", id, {owner, team, title, points: 5, audit_note: ""});
            return {ok: true};
        }
    })"#;

    // Invalid role policy declarations fail manifest validation.
    for invalid_policy in [
        // Missing scope_field when using scope: "role"
        json!({"owner": "owner", "rules": [{"permission": "browse", "scope": "role", "read": ["title"]}]}),
        // scope_field equals owner
        json!({"owner": "owner", "scope_field": "owner", "rules": [{"permission": "browse", "scope": "role", "read": ["title"]}]}),
        // scope_field not indexed
        json!({"owner": "owner", "scope_field": "title", "rules": [{"permission": "browse", "scope": "role", "read": ["title"]}]}),
    ] {
        let mut bad_manifest = manifest.clone();
        bad_manifest["collections"]["tasks"]["policy"] = invalid_policy;
        assert!(
            verify_package(json!({"manifest": bad_manifest, "script": script}), None, 0).is_err()
        );
    }

    lab.ok(json!({"op":"install","package":{"manifest":manifest,"script":script}}));
    lab.ok(json!({"op":"create","plugin":"team_ledger","space":"org","instance":"main"}));
    for (role, perms) in [
        ("alpha", json!(["browse", "team_edit"])),
        ("beta", json!(["browse", "team_edit"])),
    ] {
        lab.ok(json!({"op":"space","command":"role","space":"org","role":role,"plugin":"team_ledger","permissions":perms}));
    }
    let bind_member = |subject: &str, role: &str, provider: &str| {
        lab.ok(
            json!({"op":"space","command":"assign","space":"org","subject":subject,"role":role}),
        );
        let p = lab.ok(json!({"op":"space","command":"bind","space":"org","subject":subject,"provider":provider,"member":"u"}));
        lab.ok(json!({"op":"space","command":"confirm","challenge":p["challenge"]}))["token"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let alice = bind_member("alice", "alpha", "p1");
    let alex = bind_member("alex", "alpha", "p2");
    let bob = bind_member("bob", "beta", "p3");
    let d = lab.dir.path();
    let id_of = |tok: &str| {
        call(d, tok, json!({"op":"describe","instance":"main"})).unwrap()["member"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let alice_id = id_of(&alice);
    let alex_id = id_of(&alex);
    let bob_id = id_of(&bob);

    // Owner seeds rows across team alpha and team beta.
    lab.ok(json!({"op":"run","instance":"main","action":"seed","key":"s1","input":{"id":"t1","owner":alice_id,"team":"alpha","title":"A1","points":10}}));
    lab.ok(json!({"op":"run","instance":"main","action":"seed","key":"s2","input":{"id":"t2","owner":alex_id,"team":"alpha","title":"A2","points":15}}));
    lab.ok(json!({"op":"run","instance":"main","action":"seed","key":"s3","input":{"id":"t3","owner":bob_id,"team":"beta","title":"B1","points":40}}));

    // Alice (role=alpha) sees both alpha rows (own + teammate), excludes beta rows & hidden audit_note.
    let alpha_view = call(
        d,
        &alice,
        json!({"op":"run","instance":"main","action":"list_tasks","input":{}}),
    )
    .unwrap();
    assert_eq!(alpha_view["output"]["total"], 2);
    assert_eq!(alpha_view["output"]["sum"], 25);
    assert!(!alpha_view.to_string().contains("secret"));

    // Bob (role=beta) sees only beta rows.
    let beta_view = call(
        d,
        &bob,
        json!({"op":"run","instance":"main","action":"list_tasks","input":{}}),
    )
    .unwrap();
    assert_eq!(beta_view["output"]["total"], 1);
    assert_eq!(beta_view["output"]["sum"], 40);

    // Alice can update teammate Alex's alpha task, cannot update Bob's beta task, and cannot move team.
    call(d, &alice, json!({"op":"run","instance":"main","action":"edit_task","key":"e1","input":{"id":"t2","title":"A2-edited","team":""}})).unwrap();
    assert!(call(d, &alice, json!({"op":"run","instance":"main","action":"edit_task","key":"e2","input":{"id":"t3","title":"Hijack","team":""}})).is_err());
    assert!(call(d, &alice, json!({"op":"run","instance":"main","action":"edit_task","key":"e3","input":{"id":"t1","title":"Move","team":"beta"}})).is_err());
    // Role-scoped insert: Alice cannot insert into another team (beta), nor write hidden audit_note.
    assert!(call(d, &alice, json!({"op":"run","instance":"main","action":"add_team_task","key":"i1","input":{"id":"t4","owner":alex_id,"team":"beta","title":"Cross"}})).is_err());
    assert!(call(d, &alice, json!({"op":"run","instance":"main","action":"add_team_task","key":"i2","input":{"id":"t5","owner":alex_id,"team":"alpha","title":"Hidden"}})).is_err());
}

#[test]
fn policy_role_change_invalidates_receipts_commits_and_blocks_cross_team_self_insert() {
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };
    static WAITING: AtomicBool = AtomicBool::new(false);

    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let manifest = json!({
        "id": "team_items",
        "title": "Team Items",
        "version": "1.0.0",
        "host": ">=0.0.243, <1",
        "permissions": ["browse", "team_edit"],
        "mounts": [["browse"], ["browse", "team_edit"]],
        "data": {"version": 1, "fields": {}, "initial": {}},
        "collections": {
            "items": {
                "fields": {
                    "owner": "string",
                    "team": "string",
                    "title": "string"
                },
                "indexes": ["owner", "team"],
                "policy": {
                    "owner": "owner",
                    "scope_field": "team",
                    "rules": [
                        {
                            "permission": "browse",
                            "scope": "role",
                            "read": ["owner", "team", "title"]
                        },
                        {
                            "permission": "team_edit",
                            "scope": "role",
                            "write": ["owner", "team", "title"]
                        }
                    ]
                }
            }
        },
        "actions": [
            {
                "id": "create_self",
                "description": "Insert own team item",
                "mode": "write",
                "permission": "team_edit",
                "input": {"id": "string", "team": "string", "title": "string"},
                "example": {"id": "a1", "team": "alpha", "title": "Doc"},
                "output": {"team": "string", "count": "integer"}
            },
            {
                "id": "list_items",
                "description": "List visible team items",
                "mode": "read",
                "permission": "browse",
                "input": {},
                "example": {},
                "output": {"count": "integer"}
            }
        ],
        "views": []
    });
    let script = r#"({
        create_self({id, team, title}, host) {
            host.db.insert("items", id, {owner: host.context.member, team, title});
            return {team, count: host.db.aggregate("items")};
        },
        list_items(_, host) {
            return {count: host.db.aggregate("items")};
        }
    })"#;

    lab.ok(json!({"op":"install","package":{"manifest":manifest,"script":script}}));
    lab.ok(json!({"op":"create","plugin":"team_items","space":"org","instance":"main"}));
    // Both alpha and beta grant the exact same permission names.
    for role in ["alpha", "beta"] {
        lab.ok(json!({"op":"space","command":"role","space":"org","role":role,"plugin":"team_items","permissions":["browse","team_edit"]}));
    }
    lab.ok(json!({"op":"space","command":"assign","space":"org","subject":"alice","role":"alpha"}));
    let pending = lab.ok(json!({"op":"space","command":"bind","space":"org","subject":"alice","provider":"p1","member":"u1"}));
    let alice = lab.ok(json!({"op":"space","command":"confirm","challenge":pending["challenge"]}))
        ["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let d = lab.dir.path();

    // P2 regression: inserting a self-owned row targeting another team ("beta") must fail closed.
    let cross_team = json!({"op":"run","instance":"main","action":"create_self","key":"spoof","input":{"id":"bad","team":"beta","title":"Injected"}});
    assert!(call(d, &alice, cross_team).is_err());
    assert_eq!(
        lab.ok(json!({"op":"run","instance":"main","action":"list_items","input":{}}))["output"]
            ["count"],
        0
    );

    // Inserting a self-owned row for own team ("alpha") succeeds.
    let own_team = json!({"op":"run","instance":"main","action":"create_self","key":"k-alpha","input":{"id":"i1","team":"alpha","title":"Mine"}});
    let receipt = call(d, &alice, own_team.clone()).unwrap();
    assert_eq!(receipt["output"]["team"], "alpha");
    assert_eq!(receipt["output"]["count"], 1);

    // P1 regression (receipt replay): reassigning alice from alpha -> beta (same permissions!)
    // must invalidate replaying the stale alpha receipt with the same idempotency key.
    lab.ok(json!({"op":"space","command":"assign","space":"org","subject":"alice","role":"beta"}));
    assert!(matches!(call(d, &alice, own_team), Err(Error::Conflict)));

    // P1 regression (in-flight commit race): an action that snapshots under beta must fail closed
    // at commit time if the member is reassigned to alpha before the write transaction acquires lock.
    let mut reader = open(d).unwrap();
    reader
        .fixture_mut()
        .busy_handler(Some(|tries| {
            WAITING.store(true, Ordering::Release);
            std::thread::sleep(Duration::from_millis(5));
            tries < 1000
        }))
        .unwrap();
    let mut writer = open(d).unwrap();
    let lock = writer.write().unwrap();
    let in_flight_token = alice.clone();
    let pending_run = std::thread::spawn(move || {
        dispatch(
            &mut reader,
            &in_flight_token,
            serde_json::from_value(json!({
                "op":"run","instance":"main","action":"create_self","key":"k-race",
                "input":{"id":"i2","team":"beta","title":"Raced"}
            }))
            .unwrap(),
        )
    });
    for _ in 0..1000 {
        if WAITING.load(Ordering::Acquire) || pending_run.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(WAITING.load(Ordering::Acquire));
    lock.fixture()
        .execute(
            "UPDATE identity_members SET role='alpha' WHERE space='org' AND subject='alice'",
            [],
        )
        .unwrap();
    lock.commit().unwrap();
    assert!(matches!(pending_run.join().unwrap(), Err(Error::Denied)));
    // Only the original i1 row exists; the raced i2 insert was discarded.
    assert_eq!(
        lab.ok(json!({"op":"run","instance":"main","action":"list_items","input":{}}))["output"]
            ["count"],
        1
    );
}
