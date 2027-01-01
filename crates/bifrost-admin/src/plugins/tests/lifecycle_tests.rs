use super::*;

fn history() -> Value {
    json!({"op":"history","plugin":"studio"})
}
fn backup() -> Value {
    json!({"op":"backup","plugin":"studio"})
}
fn restore(key: &Value) -> Value {
    json!({"op":"restore","plugin":"studio","backup":key})
}
fn rollback() -> Value {
    json!({"op":"rollback","plugin":"studio","version":"1.0.0"})
}
fn update(lab: &Lab) -> Value {
    let mut p = install_studio();
    p["replace_digest"] = lab.ok(history())["digest"].clone();
    p["package"]["manifest"]["version"] = json!("2.0.0");
    p
}
fn migration(lab: &Lab) -> Value {
    let mut p = update(lab);
    let m = &mut p["package"]["manifest"];
    m["data"]["version"] = json!(3);
    m["data"]["fields"]["label"] = json!("string");
    m["data"]["initial"]["label"] = json!("fresh");
    m["migrations"] =
        json!([{"from":1,"add":{"title":"migrated"}},{"from":2,"rename":{"title":"label"}}]);
    p
}

#[test]
fn legacy_db_migrates_all_instances_and_preserves_legal_mounts() {
    let lab = Lab::new();
    let dir = lab.dir.path();
    let member = lab.ok(mount("x"));
    let token = member["token"].as_str().unwrap();
    lab.ok(paint("first"));
    let db = open(dir).unwrap();
    db.execute_batch(
        "DROP TABLE lifecycle_source;DROP TABLE lifecycle_backups;DROP TABLE lifecycle_recovery;",
    )
    .unwrap();
    let mut p = migration(&lab);
    p.as_object_mut().unwrap().remove("replace_digest");
    lab.reject(p);
    let result = lab.ok(migration(&lab));
    assert!(result["backup"].is_string());
    for name in ["a", "b"] {
        let (_, state, rev) = access::instance(&db, name).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&state).unwrap()["label"],
            "migrated"
        );
        assert_eq!(rev, if name == "a" { 2 } else { 1 });
    }
    assert_eq!(call(dir, token, read("a")).unwrap()["output"]["total"], 1);
    lab.ok(json!({"op":"unmount","mount":member["mount"]}));
    let reversed = lab.ok(rollback());
    assert_eq!(reversed["version"], "1.0.0");
    assert_eq!(lab.ok(read("a"))["revision"], 3);
    assert!(call(dir, token, read("a")).is_err());
    lab.reject(paint("first"));
    lab.ok(restore(&reversed["backup"]));
    assert_eq!(lab.ok(history())["version"], "2.0.0");
    assert!(call(dir, token, read("a")).is_err());
    lab.reject(restore(&json!("missing")));
    let audit = lab.ok(json!({"op":"audit"})).to_string();
    for action in ["restore", "rollback", "rejected"] {
        assert!(audit.contains(action));
    }
    assert!(!audit.contains(token));
}

#[test]
fn incomplete_migrations_or_interrupted_commits_leave_no_partial_state() {
    let lab = Lab::new();
    let db = open(lab.dir.path()).unwrap();
    let before = lab.ok(history());
    for steps in [
        json!([]),
        json!([{"from":1,"add":{"swatches":[]}}]),
        json!([{"from":1,"rename":{"missing":"label"}}]),
        json!([{"from":1},{"from":1}]),
        json!([{"from":1},{"from":2,"add":{"label":42}}]),
    ] {
        let mut p = migration(&lab);
        p["package"]["manifest"]["migrations"] = steps;
        lab.reject(p);
    }
    db.execute_batch(
        "CREATE TRIGGER abort_second BEFORE UPDATE ON instances WHEN NEW.instance='b'
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    lab.reject(migration(&lab));
    db.execute_batch("DROP TRIGGER abort_second;").unwrap();
    assert_eq!(lab.ok(history()), before);
    assert_eq!(lab.ok(read("a"))["revision"], 0);
    lab.ok(migration(&lab));
    let after = lab.ok(history());
    db.execute_batch(
        "CREATE TRIGGER abort_restore BEFORE UPDATE ON definitions
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    lab.reject(rollback());
    assert_eq!(lab.ok(history()), after);
    assert_eq!(lab.ok(read("a"))["revision"], 1);
    db.execute_batch("DROP TRIGGER abort_restore;").unwrap();
    lab.ok(rollback());
    let key = lab.ok(backup());
    lab.ok(json!({"op":"create","plugin":"studio","space":"demo","instance":"new"}));
    lab.reject(restore(&key["backup"]));
    assert_eq!(lab.ok(read("new"))["revision"], 0);
}

#[test]
fn snapshots_isolate_record_rows_and_indexes_and_verify_code() {
    let lab = Lab::new();
    let db = open(lab.dir.path()).unwrap();
    db.execute_batch("CREATE TABLE IF NOT EXISTS record_rows(instance TEXT,collection TEXT,id TEXT,doc TEXT,seq INTEGER PRIMARY KEY AUTOINCREMENT,UNIQUE(instance,collection,id));
        CREATE TABLE IF NOT EXISTS record_index(instance TEXT,collection TEXT,field TEXT,value TEXT,id TEXT,PRIMARY KEY(instance,collection,field,value,id));
        INSERT INTO record_rows(instance,collection,id,doc) VALUES('a','ledger','one','{}'),('a','ledger','two','{}');
        INSERT INTO record_index VALUES('a','ledger','units','1','one');").unwrap();
    let saved = lab.ok(backup());
    db.execute_batch("DELETE FROM record_rows;DELETE FROM record_index;
        INSERT INTO record_rows(instance,collection,id,doc) VALUES('a','ledger','three','{}'),('else','other','external','{}');").unwrap();
    lab.ok(restore(&saved["backup"]));
    let ordered: String = db
        .query_row(
            "SELECT group_concat(id,',') FROM (SELECT id FROM record_rows ORDER BY seq)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ordered, "external,one,two");
    let field: String = db
        .query_row(
            "SELECT field FROM record_index WHERE instance='a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(field, "units");
    db.execute("UPDATE lifecycle_backups SET package=package||' '", [])
        .unwrap();
    lab.reject(restore(&saved["backup"]));
}

#[test]
fn reject_permission_expansion_until_confirmed_and_never_restore_revoked_access() {
    let lab = Lab::new();
    let dir = lab.dir.path();
    let m = lab.ok(mount("x"));
    let token = m["token"].as_str().unwrap();
    for op in [history(), backup(), restore(&json!("missing")), rollback()] {
        assert!(matches!(call(dir, token, op), Err(Error::Denied)));
    }
    let mut increased = update(&lab);
    increased["package"]["manifest"]["permissions"]
        .as_array_mut()
        .unwrap()
        .push(json!("other"));
    lab.reject(increased.clone());
    assert!(call(dir, token, read("a")).is_ok());
    increased["confirm_permissions"] = json!(true);
    assert_eq!(lab.ok(increased)["grants_revoked"], true);
    assert!(call(dir, token, read("a")).is_err());
    lab.ok(rollback());
    assert!(call(dir, token, read("a")).is_err());
    let mut narrowed = update(&lab);
    let m = lab.ok(mount("x"));
    narrowed["package"]["manifest"]["mounts"] = json!([["browse"]]);
    assert_eq!(lab.ok(narrowed)["grants_revoked"], true);
    assert!(call(dir, m["token"].as_str().unwrap(), read("a")).is_err());
    lab.reject(rollback());
    let mut back = rollback();
    back["confirm_permissions"] = json!(true);
    lab.ok(back);
}

#[test]
fn dependency_graph_validated_in_both_directions() {
    let lab = Lab::new();
    let mut other = install_studio();
    other["package"]["manifest"]["id"] = json!("other");
    for req in [
        json!({"missing":"*"}),
        json!({"other":"*"}),
        json!({"studio":">2"}),
        json!({"studio":"bad"}),
    ] {
        other["package"]["manifest"]["dependencies"] = req;
        lab.reject(other.clone());
    }
    other["package"]["manifest"]["dependencies"] = json!({"studio":"^1"});
    lab.ok(other);
    lab.reject(json!({"op":"disable","plugin":"studio"}));
    lab.reject(json!({"op":"uninstall","plugin":"studio"}));
    lab.reject(update(&lab));
    let mut cycle = update(&lab);
    cycle["package"]["manifest"]["version"] = json!("1.1.0");
    cycle["package"]["manifest"]["dependencies"] = json!({"other":"*"});
    lab.reject(cycle);
    assert_eq!(lab.ok(history())["backups"], json!([]));
    lab.ok(json!({"op":"disable","plugin":"other"}));
    lab.ok(update(&lab));
    lab.reject(json!({"op":"enable","plugin":"other"}));
}

#[test]
fn signed_origin_pinned_through_uninstall_and_tampering_rejected() {
    use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
    let lab = Lab::new();
    let key = || Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let private = key();
    let release = |p: &Value, key: &[u8]| {
        let a = json!(distribution::Artifact::sign(p["package"].clone(), key).unwrap());
        json!({"op":"release","artifact":a,"publisher":a["publisher"],"replace_digest":p["replace_digest"]})
    };
    let mut p = update(&lab);
    let signed = release(&p, private.as_ref());
    let mut bad = signed.clone();
    bad["artifact"]["payload"] = json!("{}");
    lab.reject(bad);
    let mut bad = signed.clone();
    bad["publisher"] = json!("untrusted");
    lab.reject(bad);
    lab.ok(signed.clone());
    let key_pin = lab.ok(history())["publisher"].clone();
    let snapshot = lab.ok(rollback());
    let before = lab.ok(history());
    assert!(before["publisher"].is_null());
    assert_eq!(before["trusted_publisher"], key_pin);
    lab.reject(update(&lab));
    lab.ok(restore(&snapshot["backup"]));
    assert_eq!(lab.ok(history())["publisher"], key_pin);
    lab.ok(json!({"op":"uninstall","plugin":"studio"}));
    p["replace_digest"] = lab.ok(history())["digest"].clone();
    lab.reject(p.clone());
    lab.reject(release(&p, key().as_ref()));
    lab.ok(signed);
    p["package"]["manifest"]["version"] = json!("3.0.0");
    lab.reject(release(&p, key().as_ref()));
    lab.ok(release(&p, private.as_ref()));
    assert_eq!(lab.ok(history())["version"], "3.0.0");
}

#[test]
fn owner_and_recovery_are_distinct_rotating_single_use_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let secrets = bootstrap(path).unwrap();
    let owner = secrets["token"].as_str().unwrap();
    let recovery = secrets["recovery"].as_str().unwrap();
    let list = json!({"op":"list"});
    assert!(call(path, recovery, list.clone()).is_err());
    assert!(rekey(path, owner, true).is_err());
    assert!(rekey(path, recovery, false).is_err());
    let next = rekey(path, owner, false).unwrap();
    assert!(rekey(path, recovery, true).is_err());
    assert!(call(path, owner, list.clone()).is_err());
    let reset = next["recovery"].as_str().unwrap();
    let replaced = rekey(path, reset, true).unwrap();
    assert!(rekey(path, reset, true).is_err());
    assert!(call(path, next["token"].as_str().unwrap(), list.clone()).is_err());
    let owner2 = replaced["token"].as_str().unwrap();
    assert!(call(path, owner2, list).is_ok());
    let audit = call(path, owner2, json!({"op":"audit"}))
        .unwrap()
        .to_string();
    assert!(audit.contains("rotate") && audit.contains("recover"));
    for s in [owner, owner2, recovery, reset] {
        assert!(!audit.contains(s));
    }
}

#[test]
fn unsigned_reinstalls_require_original_content_and_legacy_review() {
    let lab = Lab::new();
    lab.ok(paint("before"));
    lab.ok(json!({"op":"uninstall","plugin":"studio"}));
    let mut other = install_studio();
    other["package"]["script"] =
        json!(format!("{} ", other["package"]["script"].as_str().unwrap()));
    other["replace_digest"] = lab.ok(history())["digest"].clone();
    lab.reject(other);
    let db = open(lab.dir.path()).unwrap();
    db.execute_batch("DELETE FROM lifecycle_source; DELETE FROM lifecycle_backups;")
        .unwrap();
    lab.reject(install_studio());
    lab.reject(update(&lab));
    let mut trusted = install_studio();
    trusted["replace_digest"] = lab.ok(history())["digest"].clone();
    lab.ok(trusted);
    assert_eq!(lab.ok(read("a"))["output"]["total"], 1);
}

#[test]
fn recovery_is_atomic_under_failure_and_concurrent_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let secrets = bootstrap(path).unwrap();
    let owner = secrets["token"].as_str().unwrap();
    let code = secrets["recovery"].as_str().unwrap();
    let db = open(path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER abort_key BEFORE INSERT ON credentials
        BEGIN SELECT RAISE(ABORT,'interrupted'); END;",
    )
    .unwrap();
    assert!(rekey(path, code, true).is_err());
    assert!(call(path, owner, json!({"op":"list"})).is_ok());
    db.execute_batch("DROP TRIGGER abort_key;").unwrap();
    std::thread::scope(|s| {
        let a = s.spawn(|| rekey(path, code, true).is_ok());
        let b = s.spawn(|| rekey(path, code, true).is_ok());
        assert_ne!(a.join().unwrap(), b.join().unwrap());
    });
    assert!(call(path, owner, json!({"op":"list"})).is_err());
}
