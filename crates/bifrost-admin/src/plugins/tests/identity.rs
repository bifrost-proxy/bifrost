use super::*;

fn role(permissions: Value) -> Value {
    json!({"op":"space","command":"role","space":"demo","role":"editor","plugin":"studio","permissions":permissions})
}
fn assign(subject: &str) -> Value {
    json!({"op":"space","command":"assign","space":"demo","subject":subject,"role":"editor"})
}
fn bind(subject: &str, provider: &str) -> Value {
    json!({"op":"space","command":"bind","space":"demo","subject":subject,"provider":provider,"member":"me"})
}
fn confirm(preview: &Value) -> Value {
    json!({"op":"space","command":"confirm","challenge":preview["challenge"]})
}
fn policy(instance: &str, p: Value) -> Value {
    json!({"op":"space","command":"override","space":"demo","subject":"alex","instance":instance,"permissions":p})
}
fn token(grant: &Value) -> &str {
    grant["token"].as_str().unwrap()
}
fn leased(lease: &access::Lease) -> String {
    let mut env = std::collections::BTreeMap::new();
    lease.attach(&mut env, None);
    env.remove("BIFROST_PLUGIN_AGENT_TOKEN").unwrap()
}
fn lab() -> Lab {
    let lab = Lab::new();
    lab.ok(role(json!(["browse", "paint"])));
    lab.ok(assign("alex"));
    lab
}
fn docs() -> Value {
    json!({
        "skills/SKILL.md":include_str!("../../../../../examples/plugins/studio/skills/SKILL.md"),
        "skills/references/fields.md":include_str!("../../../../../examples/plugins/studio/skills/references/fields.md"),
        "skills/painting/SKILL.md":include_str!("../../../../../examples/plugins/studio/skills/painting/SKILL.md"),
        "skills/painting/workflows/add.md":include_str!("../../../../../examples/plugins/studio/skills/painting/workflows/add.md")
    })
}
fn lab_with_docs() -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let mut package = install_studio();
    package["package"]["skills"] = docs();
    lab.ok(package);
    lab.ok(json!({"op":"create","plugin":"studio","space":"demo","instance":"a"}));
    lab.ok(role(json!(["browse", "paint"])));
    lab.ok(assign("alex"));
    lab
}
#[test]
fn binding_is_confirmed_once_and_checked_against_current_membership() {
    let lab = lab();
    let dir = lab.dir.path();
    lab.reject(role(json!(["paint"])));
    lab.reject(bind("unknown", "local"));
    lab.reject(bind("alex", "../x"));
    let old = lab.ok(bind("alex", "local"));
    assert!(access::manager_lease(dir, "local", "me", "s").is_none());
    lab.ok(role(json!(["browse"])));
    lab.reject(confirm(&old));
    let preview = lab.ok(bind("alex", "local"));
    let newer = lab.ok(bind("alex", "local"));
    lab.reject(confirm(&preview));
    let grant = lab.ok(confirm(&newer));
    lab.reject(confirm(&newer));
    lab.reject(bind("alex", "local"));
    lab.reject(mount("local"));
    let direct = lab.ok(mount("old"));
    lab.reject(bind("alex", "old"));
    assert!(call(dir, token(&direct), read("a")).is_ok());
    assert!(call(dir, token(&grant), paint("not-allowed")).is_err());
    let preview = lab.ok(bind("alex", "another"));
    lab.ok(mount("another"));
    lab.reject(confirm(&preview));
    let preview = lab.ok(bind("alex", "late"));
    open(dir)
        .unwrap()
        .fixture()
        .execute("UPDATE identity_pending SET expires=0", [])
        .unwrap();
    lab.reject(confirm(&preview));
    let list = json!({"op":"space","command":"list"});
    assert_eq!(
        lab.ok(list.clone())["bindings"].as_array().unwrap().len(),
        1
    );
    for op in [
        list,
        assign("owner"),
        role(json!(["browse", "paint"])),
        confirm(&preview),
    ] {
        assert!(matches!(call(dir, token(&grant), op), Err(Error::Denied)));
    }
    let audit = lab.ok(json!({"op":"audit"})).to_string();
    assert!(audit.contains("space.confirm") && audit.contains("rejected"));
    assert!(
        !audit.contains(token(&grant)) && !audit.contains(newer["challenge"].as_str().unwrap())
    );
}

#[test]
fn binding_revocation_never_reanimates_stale_credentials_or_leases() {
    let lab = lab();
    let dir = lab.dir.path();
    lab.ok(json!({"op":"create","plugin":"studio","instance":"outside","space":"other"}));
    let a = lab.ok(confirm(&lab.ok(bind("alex", "p"))));
    let b = lab.ok(confirm(&lab.ok(bind("alex", "q"))));
    let manager = access::manager_lease(dir, "p", "me", "s").unwrap();
    let parent = leased(&manager);
    let worker = access::worker_lease(dir, &parent, "p", "s", "worker").unwrap();
    let child = leased(&worker);
    for t in [token(&a), token(&b), &parent, &child] {
        assert_eq!(
            call(dir, t, json!({"op":"list"})).unwrap()["instances"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(call(dir, t, read("outside")).is_err());
    }
    lab.reject(policy("outside", json!(["browse"])));
    lab.reject(policy("b", json!(["paint"])));
    assert!(call(dir, &child, paint("duplicate")).is_err());
    for t in [token(&a), token(&b), &parent] {
        assert_eq!(call(dir, t, paint("duplicate")).unwrap()["revision"], 1);
    }
    assert_eq!(lab.ok(read("a"))["output"]["total"], 1);
    lab.ok(policy("a", json!(["browse"])));
    for t in [token(&a), token(&b)] {
        assert!(call(dir, t, read("a")).is_ok());
        assert!(call(dir, t, paint("duplicate")).is_err());
    }
    lab.ok(policy("a", json!([])));
    for t in [token(&a), token(&b), &parent, &child] {
        assert!(call(dir, t, read("a")).is_err());
    }
    assert!(call(dir, token(&b), read("b")).is_ok());
    lab.ok(policy("a", Value::Null));
    for t in [&parent, &child] {
        assert!(call(dir, t, read("a")).is_err());
    }
    assert!(call(dir, token(&a), paint("restored")).is_ok());
    let old = access::manager_lease(dir, "p", "me", "s").unwrap();
    lab.ok(json!({"op":"space","command":"unbind","binding":a["binding"]}));
    lab.ok(confirm(&lab.ok(bind("alex", "p"))));
    assert!(call(dir, token(&a), read("a")).is_err());
    assert!(call(dir, &leased(&old), read("a")).is_err());
    assert!(call(dir, token(&b), read("a")).is_ok());
    lab.ok(
        json!({"op":"space","command":"unrole","space":"demo","role":"editor","plugin":"studio"}),
    );
    assert!(call(dir, token(&b), read("a")).is_err());
    lab.ok(role(json!(["browse"])));
    lab.ok(json!({"op":"space","command":"remove","space":"demo","subject":"alex"}));
    assert!(call(dir, token(&b), json!({"op":"list"})).is_err());
    assert!(access::manager_lease(dir, "q", "me", "s").is_none());
}

#[test]
fn context_is_minimal_scoped_and_not_an_action_argument() {
    let lab = lab();
    let dir = lab.dir.path();
    let manifest: Value = serde_json::from_str(include_str!(
        "../../../../../examples/plugins/notebook/manifest.json"
    ))
    .unwrap();
    lab.ok(json!({"op":"install","package":{"manifest":manifest,"script":include_str!("../../../../../examples/plugins/notebook/main.js")}}));
    lab.ok(json!({"op":"create","plugin":"notebook","instance":"n","space":"demo"}));
    lab.ok(json!({"op":"space","command":"role","space":"demo","role":"editor","plugin":"notebook","permissions":["read","write"]}));
    lab.ok(assign("bea"));
    let a = lab.ok(confirm(&lab.ok(bind("alex", "p"))));
    let b = lab.ok(confirm(&lab.ok(bind("alex", "q"))));
    let c = lab.ok(confirm(&lab.ok(bind("bea", "r"))));
    let ctx = |t: &str, i: &str| {
        let db = open(dir).unwrap();
        access::context(&db, &authenticate(&db, t).unwrap(), i).unwrap()
    };
    let current = ctx(token(&a), "n");
    assert_eq!(current.as_object().unwrap().len(), 1);
    assert_eq!(current["member"].as_str().unwrap().len(), 64);
    assert_eq!(current, ctx(token(&b), "n"));
    assert_ne!(current, ctx(token(&a), "a"));
    assert_ne!(current, ctx(token(&c), "n"));
    let save =
        json!({"op":"run","instance":"n","action":"save","input":{"text":"blue"},"key":"note"});
    call(dir, token(&a), save).unwrap();
    let read = json!({"op":"run","instance":"n","action":"mine","input":{}});
    assert_eq!(
        call(dir, token(&b), read.clone()).unwrap()["output"]["text"],
        "blue"
    );
    assert_eq!(
        call(dir, token(&c), read.clone()).unwrap()["output"]["text"],
        ""
    );
    for key in ["context", "actor", "member", "input"] {
        let mut spoof = read.clone();
        spoof[key] = current.clone();
        assert!(call(dir, token(&c), spoof).is_err());
    }
    lab.ok(json!({"op":"uninstall","plugin":"notebook"}));
    assert!(call(dir, token(&a), read).is_err());
    assert_eq!(
        lab.ok(json!({"op":"space","command":"list"}))["roles"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn skill_loader_checks_every_document_against_current_action_grants() {
    let lab = lab_with_docs();
    let dir = lab.dir.path();
    let grant = lab.ok(confirm(&lab.ok(bind("alex", "p"))));
    let manager = access::manager_lease(dir, "p", "me", "s").unwrap();
    let parent = leased(&manager);
    let worker = access::worker_lease(dir, &parent, "p", "s", "worker").unwrap();
    let child = leased(&worker);
    let list = json!({"op":"skills","instance":"a"});
    let doc = |path: &str| json!({"op":"skills","instance":"a","path":path});
    let write = doc("skills/painting/workflows/add.md");
    let read = doc("skills/references/fields.md");
    for t in [&parent, &child] {
        let index = call(dir, t, list.clone()).unwrap();
        assert_eq!(index["untrusted"], true);
        assert!(!index.to_string().contains("Palette fields"));
        let response = call(dir, t, read.clone()).unwrap();
        assert_eq!(response["untrusted"], true);
        assert_eq!(response["content"], docs()["skills/references/fields.md"]);
        assert!(call(dir, t, doc("skills/../main.js")).is_err());
    }
    assert_eq!(
        call(dir, &parent, list.clone()).unwrap()["skills"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(dir, &child, list.clone()).unwrap()["skills"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(call(dir, &parent, write.clone()).is_ok());
    assert!(call(dir, &child, write.clone()).is_err());
    assert_eq!(
        call(dir, &child, json!({"op":"skills","query":"PAINT"})).unwrap()["skills"],
        json!([])
    );
    assert_eq!(
        lab.ok(json!({"op":"skills","query":"PAINT"}))["skills"][0]["name"],
        "paint-guide"
    );
    lab.ok(policy("a", json!(["browse"])));
    assert!(call(dir, token(&grant), write).is_err());
    assert!(call(dir, token(&grant), read.clone()).is_ok());
    lab.ok(json!({"op":"disable","plugin":"studio"}));
    assert!(call(dir, token(&grant), read).is_err());
    assert_eq!(lab.ok(json!({"op":"skills"}))["skills"], json!([]));
}

#[test]
fn skill_bundle_validation_rejects_unsafe_paths_and_invalid_requirements() {
    let base = install_studio();
    let valid = docs()["skills/SKILL.md"].clone();
    for files in [
        json!({"skills/SKILL.md":valid,"skills/examples/../x.md":"x"}),
        json!({"skills/SKILL.md":valid,"skills/examples/x.js":"x"}),
        json!({"skills/SKILL.md":valid,"skills/examples/a.md":"x".repeat(32769)}),
        json!({"skills/SKILL.md":valid,"skills/other/SKILL.md":valid}),
        json!({"skills/references/x.md":"x"}),
        json!({"skills/SKILL.md":"bad"}),
        json!({"skills/SKILL.md":valid.as_str().unwrap().replace("actions: palette","actions: missing")}),
        json!({"skills/SKILL.md":valid.as_str().unwrap().replace("actions: palette","actions: ")}),
    ] {
        let mut p: Package = serde_json::from_value(base["package"].clone()).unwrap();
        p.skills = serde_json::from_value(files).unwrap();
        assert!(p.validate().is_err());
    }
}

#[test]
fn changing_a_role_cannot_silently_reopen_an_exception() {
    let lab = lab();
    let key = lab.ok(confirm(&lab.ok(bind("alex", "p"))));
    let can_read = || call(lab.dir.path(), token(&key), read("a")).is_ok();
    lab.ok(policy("a", json!([])));
    lab.ok(role(json!(["browse"])));
    lab.ok(assign("alex"));
    assert!(!can_read());
    let mut missing = policy("a", Value::Null);
    missing.as_object_mut().unwrap().remove("permissions");
    lab.reject(missing);
    assert!(!can_read());
    lab.ok(policy("a", json!(["browse", "paint"])));
    assert!(call(lab.dir.path(), token(&key), paint("extra")).is_ok());
    lab.ok(assign("alex"));
    assert!(!can_read());
    lab.ok(policy("a", Value::Null));
    assert!(can_read());
    assert!(call(lab.dir.path(), token(&key), paint("extra")).is_err());
}
#[test]
fn skill_discovery_pages_only_authorized_indices() {
    let lab = lab_with_docs();
    let direct = lab.ok(mount("old"));
    for n in 0..12 {
        lab.ok(json!({"op":"create","plugin":"studio","space":"other","instance":format!("z{n}")}));
    }
    let page = lab.ok(json!({"op":"skills"}));
    assert_eq!(page["skills"].as_array().unwrap().len(), 24);
    let end = lab.ok(json!({"op":"skills","offset":page["next"]}));
    assert_eq!(end["skills"].as_array().unwrap().len(), 2);
    assert!(end["next"].is_null());
    let visible = call(lab.dir.path(), token(&direct), json!({"op":"skills"})).unwrap();
    assert_eq!(visible["skills"].as_array().unwrap().len(), 2);
    lab.reject(json!({"op":"skills","path":"skills/SKILL.md"}));
    lab.reject(json!({"op":"skills","instance":"a","path":"skills/SKILL.md","query":"palette"}));
    lab.reject(json!({"op":"skills","instance":"a","member":"p"}));
    lab.reject(json!({"op":"space","command":"list","provider":"p"}));
}

#[test]
fn same_provider_account_in_two_spaces_has_independent_credentials() {
    let lab = lab();
    let dir = lab.dir.path();
    let first = lab.ok(confirm(&lab.ok(bind("alex", "p"))));
    lab.ok(json!({"op":"create","instance":"outside","plugin":"studio","space":"other"}));
    for mut op in [role(json!(["browse"])), assign("alex")] {
        op["space"] = json!("other");
        lab.ok(op);
    }
    let mut op = bind("alex", "p");
    op["space"] = json!("other");
    let second = lab.ok(confirm(&lab.ok(op)));
    let manager = access::manager_lease(dir, "p", "me", "s").unwrap();
    let lease = leased(&manager);
    assert!(call(dir, token(&first), read("outside")).is_err());
    assert!(call(dir, token(&second), read("a")).is_err());
    assert!(call(dir, token(&second), read("outside")).is_ok());
    for i in ["a", "outside"] {
        assert!(call(dir, &lease, read(i)).is_ok());
    }
    lab.ok(json!({"op":"create","instance":"later","plugin":"studio","space":"demo"}));
    assert!(call(dir, token(&first), read("later")).is_ok());
    assert!(call(dir, &lease, read("later")).is_err());
    lab.ok(json!({"op":"space","command":"unbind","binding":first["binding"]}));
    assert!(call(dir, &lease, read("a")).is_err());
    assert!(call(dir, &lease, read("outside")).is_ok());
}

#[test]
fn direct_grants_share_one_principal_but_remount_does_not_inherit_receipts() {
    let lab = lab();
    let dir = lab.dir.path();
    let direct = lab.ok(mount("p"));
    let manager = access::manager_lease(dir, "p", "me", "s").unwrap();
    let receipt = call(dir, &leased(&manager), paint("key")).unwrap();
    assert_eq!(call(dir, token(&direct), paint("key")).unwrap(), receipt);
    lab.ok(json!({"op":"unmount","mount":direct["mount"]}));
    let next = lab.ok(mount("p"));
    assert!(call(dir, &leased(&manager), paint("key")).is_err());
    assert!(call(dir, token(&direct), paint("key")).is_err());
    assert_eq!(
        call(dir, token(&next), paint("key")).unwrap()["revision"],
        2
    );
}

#[test]
fn narrowed_manifest_rechecks_both_role_and_exception() {
    let lab = lab();
    let dir = lab.dir.path();
    let member = lab.ok(confirm(&lab.ok(bind("alex", "p"))));
    lab.ok(policy("a", json!(["browse"])));
    let db = open(dir).unwrap();
    let actor = authenticate(&db, token(&member)).unwrap();
    let mut m = package(&db, "studio").unwrap().manifest;
    for mounts in [
        vec![vec!["browse".to_string()]],
        vec![vec!["browse".to_string(), "paint".to_string()]],
    ] {
        m.mounts = mounts;
        db.fixture()
            .execute(
                "UPDATE definitions SET manifest=? WHERE plugin='studio'",
                [encode(&m).unwrap()],
            )
            .unwrap();
        assert!(matches!(actor.allowed(&db, "a"), Err(Error::Denied)));
    }
    assert!(actor.allowed(&db, "b").is_ok());
}

#[test]
fn described_member_matches_runtime_across_providers_and_is_instance_local() {
    let lab = lab();
    let dir = lab.dir.path();
    let first = lab.ok(confirm(&lab.ok(bind("alex", "p"))));
    let other = lab.ok(confirm(&lab.ok(bind("alex", "q"))));
    let describe = |grant: &Value, instance: &str| {
        call(
            dir,
            token(grant),
            json!({"op":"describe","instance":instance}),
        )
        .unwrap()
    };
    let db = open(dir).unwrap();
    let actor = authenticate(&db, token(&first)).unwrap();
    let person = access::context(&db, &actor, "a").unwrap();
    assert_eq!(person["member"].as_str().unwrap().len(), 64);
    assert_eq!(describe(&first, "a")["member"], person["member"]);
    assert_eq!(describe(&other, "a")["member"], person["member"]);
    assert_ne!(describe(&first, "b")["member"], person["member"]);
    assert_ne!(person["member"], token(&first));
}

#[test]
fn shared_ledger_receipts_follow_the_effective_grant_across_providers() {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let mut package = install_studio();
    package["package"]["manifest"]["mounts"]
        .as_array_mut()
        .unwrap()
        .push(json!(["paint"]));
    lab.ok(package);
    lab.ok(json!({"op":"create","plugin":"studio","instance":"a","space":"demo"}));
    lab.ok(role(json!(["browse", "paint"])));
    lab.ok(assign("alex"));
    let first = lab.ok(confirm(&lab.ok(bind("alex", "p"))));
    let second = lab.ok(confirm(&lab.ok(bind("alex", "q"))));
    let run = |grant: &Value, key: &str| call(lab.dir.path(), token(grant), paint(key));
    let receipt = run(&first, "initial").unwrap();
    assert_eq!(run(&second, "initial").unwrap(), receipt);
    lab.ok(role(json!(["paint"])));
    for grant in [&first, &second] {
        assert!(matches!(run(grant, "initial"), Err(Error::Conflict)));
    }
    // The action itself remains allowed. The old result must not be disclosed.
    let next = run(&second, "after").unwrap();
    assert_eq!(next["revision"], 2);
    assert_eq!(run(&first, "after").unwrap(), next);
}
