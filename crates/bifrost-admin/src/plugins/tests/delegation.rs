use super::{asynchronous::*, *};

fn manager(lab: &Lab) -> (access::Lease, String) {
    let lease = access::manager_lease(lab.dir.path(), "test", "me", "private-turn").unwrap();
    let mut env = std::collections::BTreeMap::new();
    lease.attach(&mut env, None);
    (lease, env.remove("BIFROST_PLUGIN_AGENT_TOKEN").unwrap())
}
fn setup() -> Lab {
    let lab = lab_with(async_package());
    lab.ok(json!({"op":"mount","instance":"a","provider":"test","member":"me","permissions":["operate"]}));
    lab.ok(subscribe("studio.reminder"));
    lab
}
#[test]
fn delayed_manager_task_after_drop() {
    // No in-memory lease or database connection survives this process boundary.
    if let Ok(time) = std::env::var("BIFROST_TEST_DELEGATION_TIME") {
        let time = time.parse().unwrap();
        assert!(Path::new("plugins.sqlite3").is_file());
        let mut db = open(Path::new(".")).unwrap();
        assert!(jobs::tick_at(&mut db, time).unwrap());
        assert!(!jobs::tick_at(&mut db, time + 60).unwrap());
        return;
    }
    let lab = setup();
    delegate(&lab, "reminder");
    let dir = lab.dir.path();
    let (lease, token) = manager(&lab);
    let req = submit(
        "reminder",
        json!({"at":now()+1800,"payload":{"note":"family"}}),
    );
    let id = &call(dir, &token, req.clone()).unwrap()["jobs"][0];
    drop(lease);
    assert!(matches!(call(dir, &token, req), Err(Error::Denied)));
    let db = open(dir).unwrap();
    assert!(!db
        .fixture()
        .prepare("SELECT hash FROM credentials WHERE hash=?")
        .unwrap()
        .exists([access::hash(&token)])
        .unwrap());

    let saved: String = db
        .fixture()
        .query_row(
            "SELECT ticket || scope FROM async_jobs JOIN async_delegations ON job=id",
            [],
            |r| r.get(0),
        )
        .unwrap();
    for secret in [&token, &access::hash(&token), "private-turn"] {
        assert!(!saved.contains(secret));
    }
    let preview = lab.ok(show(id));
    lab.ok(approve(id, &preview["confirm"]));
    assert!(!jobs::tick_at(&mut open(dir).unwrap(), now() + 1000).unwrap());
    db.fixture()
        .execute(
            "UPDATE async_jobs SET status='running',attempts=1,ready=due+30,lease='lost'",
            [],
        )
        .unwrap();
    drop(db);
    assert!(std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "plugins::tests::delegation::delayed_manager_task_after_drop"
        ])
        .current_dir(dir)
        .env("BIFROST_TEST_DELEGATION_TIME", (now() + 1840).to_string())
        .status()
        .unwrap()
        .success());
    let result = lab.ok(show(id));
    assert_eq!(result["attempts"], 2);
    assert_eq!(result["result"]["received"], 1);
    assert_eq!(result["status"], "succeeded", "{:?}", result["error"]);
}
fn delegate(lab: &Lab, name: &str) {
    let mut preview = job("preview", name);
    preview["delegate_seconds"] = json!(3600);
    let p = lab.ok(preview);
    assert_eq!(p["delegate_seconds"], 3600);
    let mut grant = job("grant", name);
    grant["confirm"] = p["confirm"].clone();
    lab.reject(grant.clone());
    grant["delegate_seconds"] = json!(3601);
    lab.reject(grant.clone());
    grant["delegate_seconds"] = json!(3600);
    lab.ok(grant.clone());
    lab.reject(grant);
}

fn undelegate(id: &Value) -> Value {
    json!({"op":"jobs","command":"undelegate","instance":"a","job":id})
}

fn propose(lab: &Lab, cap: &str, input: Value) -> Value {
    let (lease, token) = manager(lab);
    let receipt = call(lab.dir.path(), &token, submit(cap, input)).unwrap();
    drop(lease);
    receipt["jobs"][0].clone()
}

#[test]
fn delegation_is_opt_in_and_limited_to_the_manager() {
    let lab = setup();
    for seconds in [0, -1, 604801] {
        let mut preview = job("preview", "alert");
        preview["delegate_seconds"] = json!(seconds);
        lab.reject(preview);
    }
    lab.grant_cap("digest");
    let id = propose(&lab, "digest", json!({"text":"abc"}));
    lab.drain_one();
    let detail = lab.ok(show(&id));
    assert!(detail["delegation"].is_null());
    assert_eq!(detail["status"], "failed");
    delegate(&lab, "alert");
    let input = json!({"message":"local"});
    let req = submit("alert", input.clone());
    let plain = &lab.ok(req.clone())["jobs"][0];
    assert!(lab.ok(show(plain))["delegation"].is_null());
    lab.reject(undelegate(plain));
    let (lease, token) = manager(&lab);
    let dir = lab.dir.path();
    let worker = access::worker_lease(dir, &token, "test", "private-turn", "task").unwrap();
    let mut env = std::collections::BTreeMap::new();
    worker.attach(&mut env, None);
    let child = &env["BIFROST_PLUGIN_AGENT_TOKEN"];
    assert!(call(dir, child, req.clone()).is_err());
    let id = &call(dir, &token, req.clone()).unwrap()["jobs"][0];
    for secret in [child, &token] {
        for denied in [
            list_jobs(),
            show(id),
            undelegate(id),
            job("preview", "alert"),
            approve(id, &lab.ok(show(id))["confirm"]),
        ] {
            assert!(matches!(call(dir, secret, denied), Err(Error::Denied)));
        }
    }
    drop(lease);
    let original = lab.ok(list_jobs())["jobs"].clone();
    let (_lease, next) = manager(&lab);
    assert_eq!(call(dir, &next, req).unwrap()["jobs"][0], *id);
    assert_eq!(lab.ok(list_jobs())["jobs"], original);
    let check = lab.ok(show(id));
    assert_eq!(check["status"], "pending");
    assert_eq!(check["delegation"]["root"], *id);
    lab.ok(undelegate(id));
    lab.reject(undelegate(id));
    lab.reject(approve(id, &check["confirm"]));
    let detail = lab.ok(show(id));
    assert_eq!(detail["status"], "cancelled");
    assert_eq!(detail["delegation"]["revoked"], true);
    let next = propose(&lab, "alert", input);
    lab.ok(approve(&next, &lab.ok(show(&next))["confirm"]));
    lab.drain_one();
    assert_eq!(lab.ok(list_jobs())["inbox"].as_array().unwrap().len(), 1);
    let audit = lab.ok(json!({"op":"audit"})).to_string();
    assert!(audit.contains("job.delegate") && audit.contains("job.undelegate"));
    assert!(!audit.contains("private-turn") && !audit.contains(&token));
}

#[test]
fn revoked_expired_cancelled_or_modified_jobs_do_not_commit() {
    let lab = setup();
    delegate(&lab, "alert");
    delegate(&lab, "digest");
    delegate(&lab, "reminder");
    let (lease, token) = manager(&lab);
    assert!(call(
        lab.dir.path(),
        &token,
        submit("reminder", json!({"at":now()+7200,"payload":{}}))
    )
    .is_err());
    drop(lease);
    let db = &mut open(lab.dir.path()).unwrap();
    let id = propose(&lab, "alert", json!({"message":"not delivered"}));
    let code = lab.ok(show(&id))["confirm"].clone();
    assert!(jobs::tick_at(db, now() + 3601).unwrap());
    lab.reject(approve(&id, &code));
    assert_eq!(lab.ok(show(&id))["error"], "delegation expired");
    let id = propose(&lab, "digest", json!({"text":"abc"}));
    assert!(jobs::tick_at(db, now() + 3601).unwrap());
    assert_eq!(lab.ok(show(&id))["status"], "failed");
    let id = propose(&lab, "digest", json!({"text":"abc"}));
    db.fixture()
        .execute(
            "UPDATE async_jobs SET ticket=json_set(ticket,'$.input.text','substituted') WHERE id=?",
            [id.as_str().unwrap()],
        )
        .unwrap();
    lab.drain_one();
    assert_eq!(lab.ok(show(&id))["status"], "failed");
    let id = propose(&lab, "digest", json!({"text":"abc"}));
    lab.ok(json!({"op":"jobs","instance":"a","command":"cancel","job":id}));
    let id = propose(&lab, "digest", json!({"text":"abc"}));
    lab.ok(job("revoke", "digest"));
    assert_eq!(lab.ok(show(&id))["status"], "cancelled");
    assert!(lab.ok(list_jobs())["inbox"].as_array().unwrap().is_empty());
    assert!(!jobs::tick(db).unwrap());
}

#[test]
fn space_binding_epoch_and_membership_recreation_invalidate_delegations() {
    let lab = lab_with(async_package());
    let role = json!({"op":"space","command":"role","space":"demo","role":"parent","plugin":"async-lab","permissions":["operate"]});
    let assign =
        json!({"op":"space","command":"assign","space":"demo","role":"parent","subject":"alex"});
    let bind = || {
        let p=lab.ok(json!({"op":"space","command":"bind","space":"demo","subject":"alex","provider":"test","member":"me"}));
        lab.ok(json!({"op":"space","command":"confirm","challenge":p["challenge"]}))
    };
    lab.ok(role.clone());
    lab.ok(assign.clone());
    let initial = bind();
    delegate(&lab, "digest");
    let issue = || propose(&lab, "digest", json!({"text":"demo"}));
    let good = issue();
    lab.drain_one();
    assert_eq!(lab.ok(show(&good))["status"], "succeeded");
    let first = issue();
    lab.ok(json!({"op":"space","command":"unbind","binding":initial["binding"]}));
    bind();
    let second = issue();
    lab.ok(role);
    let third = issue();
    lab.ok(json!({"op":"space","command":"remove","space":"demo","subject":"alex"}));
    lab.ok(assign);
    bind();
    for id in [first, second, third] {
        lab.drain_one();
        assert_eq!(lab.ok(show(&id))["status"], "failed");
    }
}

#[test]
fn target_and_completion_share_the_original_authorization() {
    let lab = setup();
    lab.ok(install_studio());
    lab.ok(json!({"op":"create","plugin":"studio","instance":"second","space":"demo"}));
    delegate(&lab, "snapshot");
    lab.ok(subscribe("job.completed"));
    let (lease, token) = manager(&lab);
    assert!(call(lab.dir.path(), &token, submit("snapshot", json!({}))).is_err());
    drop(lease);
    let mut target = mount("test");
    target["instance"] = json!("second");
    lab.ok(target.clone());
    for action in ["deliver", "revoke", "remount", "disable"] {
        let id = propose(&lab, "snapshot", json!({}));
        let review = lab.ok(show(&id));
        lab.ok(approve(&id, &review["confirm"]));
        if action == "disable" {
            for op in ["disable", "enable"] {
                lab.ok(json!({"op":op,"plugin":"studio"}));
            }
            lab.drain_one();
            assert_eq!(lab.ok(show(&id))["status"], "failed");
            break;
        }
        lab.drain_one();
        assert_eq!(lab.ok(show(&id))["result"]["total"], 0);
        let child = &lab.ok(list_jobs())["jobs"][0];
        assert_eq!(child["delegation"], review["delegation"]);
        if action == "revoke" {
            lab.ok(undelegate(&id));
            assert_eq!(lab.ok(show(&child["id"]))["status"], "cancelled");
        } else {
            if action == "remount" {
                lab.ok(target.clone());
            }
            lab.drain_one();
            let expected = if action == "deliver" {
                "succeeded"
            } else {
                "failed"
            };
            assert_eq!(lab.ok(show(&child["id"]))["status"], expected);
        }
    }
    assert_eq!(
        lab.ok(json!({"op":"run","instance":"a","action":"latest","input":{}}))["output"]
            ["received"],
        1
    );
}

#[test]
fn interrupted_external_effect_is_not_sent_again() {
    let lab = setup();
    delegate(&lab, "news");
    let id = propose(&lab, "news", json!({}));
    lab.ok(approve(&id, &lab.ok(show(&id))["confirm"]));
    open(lab.dir.path())
        .unwrap()
        .fixture()
        .execute(
            "UPDATE async_jobs SET status='running',attempts=1,ready=0,lease='lost'",
            [],
        )
        .unwrap();
    lab.drain_one();
    let result = lab.ok(show(&id));
    assert_eq!(result["attempts"], 1);
    assert_eq!(result["error"], "external outcome unknown");
    assert_eq!(result["status"], "failed");
}

// Set BIFROST_TEST_DELEGATION_CLI=1 with a built BIFROST_BIN to verify
// the real CLI and server on this test-only database, without an IM account.
#[test]
fn manager_notification_can_be_revoked_after_drop() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    let dir = tempfile::Builder::new()
        .prefix(".bifrost-e2e-delegation.")
        .tempdir_in(&root)
        .unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    lab.ok(async_package());
    lab.ok(json!({"op":"create","plugin":"async-lab","space":"demo","instance":"a"}));
    lab.ok(json!({"op":"mount","instance":"a","provider":"test","member":"me","permissions":["operate"]}));
    delegate(&lab, "alert");
    let id = propose(
        &lab,
        "alert",
        json!({"message":"Family redemption approved"}),
    );
    if cfg!(unix) && std::env::var("BIFROST_TEST_DELEGATION_CLI").as_deref() == Ok("1") {
        assert!(std::process::Command::new("bash")
            .arg(root.join("e2e-tests/tests/test_plugin_delegation.sh"))
            .arg("--from-test")
            .env("BIFROST_DATA_DIR", lab.dir.path())
            .env("DELEGATION_TEST_OWNER", &lab.key)
            .status()
            .unwrap()
            .success());
    } else {
        lab.ok(undelegate(&id));
    }
    assert_eq!(lab.ok(show(&id))["status"], "cancelled");
    assert_eq!(lab.ok(list_jobs())["inbox"], json!([]));
}

#[test]
fn recheck_claim_before_commit_and_deny_replay_or_replacement() {
    let lab = setup();
    let mut db = open(lab.dir.path()).unwrap();
    delegate(&lab, "digest");
    for action in ["revoked", "replaced", "completed", "upgraded"] {
        let id = propose(&lab, "digest", json!({"text":"abc"}));
        let claimed = jobs::claim(&mut db).unwrap().unwrap();
        let auth = jobs::Auth::Job(&claimed);
        let actor = auth.check(&db).unwrap();
        assert_eq!(actor.role, "manager");
        match action {
            "revoked" => {
                lab.ok(undelegate(&id));
            }
            "replaced" => delegate(&lab, "digest"),
            "completed" => auth.complete(&db, &json!({"result":"original"})).unwrap(),
            _ => {
                let mut upgrade = async_package();
                upgrade["package"]["manifest"]["version"] = json!("1.1.0");
                lab.ok(upgrade);
            }
        }
        assert!(matches!(
            auth.complete(&db, &json!({"result":"second"})),
            Err(Error::Denied)
        ));
        let result = lab.ok(show(&id));
        if action == "completed" {
            assert_eq!(result["result"]["result"], "original");
        } else {
            assert!(result["result"].is_null());
        }
    }
}

#[test]
fn delegated_event_cannot_propose_an_independent_effect() {
    let mut package = async_package();
    package["package"]["manifest"]["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"extra","kind":"tool","action":"receive","resource":"text.sha256"}));
    package["package"]["script"] = json!(package["package"]["script"].as_str().unwrap().replace(
        "const received",
        "host.jobs.enqueue('extra',{text:'unexpected'}); const received"
    ));
    let lab = lab_with(package);
    lab.ok(json!({"op":"mount","instance":"a","provider":"test","member":"me","permissions":["operate"]}));
    lab.ok(subscribe("studio.update"));
    delegate(&lab, "update");
    delegate(&lab, "extra");
    let id = propose(&lab, "update", json!({"note":"family"}));
    lab.drain_one();
    assert_eq!(lab.ok(show(&id))["status"], "failed");
    assert_eq!(lab.ok(list_jobs())["jobs"].as_array().unwrap().len(), 1);
    assert_eq!(
        lab.ok(json!({"op":"run","instance":"a","action":"latest","input":{}}))["output"]
            ["received"],
        0
    );
}
