use super::*;

fn history(instance: &str, after: i64, limit: i64) -> Value {
    json!({"op":"run","instance":instance,"action":"history","input":{"after":after,"limit":limit}})
}

#[test]
fn records_large_ledger_is_paged_indexed_and_isolated() {
    let lab = Lab::new();
    let schema = lab.ok(json!({"op":"records","instance":"a"}));
    assert_eq!(schema["ledger"]["indexes"], json!(["kind", "color"]));
    let grant = lab.ok(mount("remote"));
    assert!(matches!(
        call(
            lab.dir.path(),
            grant["token"].as_str().unwrap(),
            json!({"op":"records","instance":"a"})
        ),
        Err(Error::Denied)
    ));
    let note = "x".repeat(1000);
    for i in 0..4 {
        let v = json!({"op":"run","action":"supply","instance":"a","key":format!("part{i}"),
            "input":{"count":48,"note":note}});
        let receipt = lab.ok(v.clone());
        assert_eq!(receipt["output"]["balance"], (i + 1) * 48);
        assert_eq!(lab.ok(v), receipt);
    }
    let db = open(lab.dir.path()).unwrap();
    let bytes: i64 = db
        .query_row("SELECT sum(length(doc)) FROM record_rows", [], |r| r.get(0))
        .unwrap();
    assert!(bytes > 128 * 1024);
    let mut cursor = 0;
    let mut all = std::collections::HashSet::new();
    loop {
        let p = lab.ok(history("a", cursor, 100));
        let page = p["output"]["rows"].as_array().unwrap();
        assert!(!page.is_empty() && page.len() < 100);
        for row in page {
            assert!(all.insert(row["id"].as_str().unwrap().to_owned()));
            assert_eq!(row["data"]["name"], note);
        }
        cursor = p["output"]["next"].as_i64().unwrap();
        if cursor == 0 {
            break;
        }
    }
    assert_eq!(all.len(), 192);
    assert_eq!(lab.ok(history("b", 0, 10))["output"]["rows"], json!([]));
    lab.reject(history("a", 0, 101));
    assert_eq!(lab.ok(paint("add"))["output"]["total"], 1);
    let palette = lab.ok(read("a"));
    assert_eq!(palette["output"]["balance"], 193);
    assert_eq!(palette["output"]["swatches"][0]["name"], "Iris");
}

#[test]
fn records_concurrent_redemption_never_overdraws() {
    let lab = Lab::new();
    lab.ok(paint("add"));
    let attempt = |i| {
        json!({"op":"run","action":"redeem","instance":"a",
                              "input":{"units":1},"key":format!("try{i}")})
    };
    let dir = lab.dir.path();
    let key = &lab.key;
    let results = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..6)
            .map(|i| scope.spawn(move || call(dir, key, attempt(i))))
            .collect();
        threads
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let idx = results.iter().position(|r| r.is_ok()).unwrap();
    assert_eq!(&lab.ok(attempt(idx)), results[idx].as_ref().unwrap());
    let read = lab.ok(read("a"));
    assert_eq!(read["revision"], 2);
    assert_eq!(read["output"]["balance"], 0);
    assert_eq!(
        lab.ok(history("a", 0, 50))["output"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

fn probe(body: &str, read_only: bool) -> Lab {
    let dir = tempfile::tempdir().unwrap();
    let key = initialize(dir.path()).unwrap();
    let lab = Lab { dir, key };
    let mut package = install_studio();
    let name = if read_only {
        "palette(_, host) {"
    } else {
        "paint({ name, color }, host) {"
    };
    let script = package["package"]["script"].as_str().unwrap();
    assert!(script.contains(name));
    package["package"]["script"] =
        json!(script.replace(name, &format!("{name} const db=host.db; {body}")));
    lab.ok(package);
    lab.ok(json!({"op":"create","plugin":"studio","space":"lab","instance":"a"}));
    lab
}

#[test]
fn records_crud_and_aggregates_include_staged_changes_and_preserve_order() {
    let lab = probe(
        r#"
        const key="ledger", a={kind:"a",color:"red",units:2,name:"a"};
        if (!db.get(key,"a")) {
            db.insert(key,"a",a);
            db.insert(key,"b",{...a,units:6});
        } else {
            db.remove(key,"a");
            db.insert(key,"a",a);
            if(db.query(key,{limit:1}).rows[0].id!=="a")throw Error();
            db.update(key,"a",{...a,color:"blue",units:4});
            if(db.get(key,"a").units!==4) throw Error();
            if(db.query(key,{where:{color:"red",kind:"a"}}).rows.length!==1) throw Error();
            for(const [op,expected] of [["max",6],["min",4],["avg",5],["sum",10]]) {
              if(db.aggregate(key,{op,field:"units"})!==expected)throw Error();
            }
            db.remove(key,"b");
            if(db.get(key,"b")!==null)throw Error();
        }
        return {total:db.aggregate(key,{where:{kind:"a"}})};
    "#,
        false,
    );
    assert_eq!(lab.ok(paint("create"))["output"]["total"], 2);
    assert_eq!(lab.ok(paint("change"))["output"]["total"], 1);
    let rows = lab.ok(history("a", 0, 100));
    assert_eq!(
        rows["output"]["rows"],
        json!([{"id":"a","data":{"kind":"a","color":"blue","units":4,"name":"a"}}])
    );
    let db = open(lab.dir.path()).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM record_index", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        2
    );
}

#[test]
fn records_rejections_poison_the_whole_action_even_when_caught() {
    for invalid in [
        "db.remove('ledger','missing')", "db.update('ledger','b',data)",
        "db.insert('ledger','a',data)", "db.insert('ledger','b',{})",
        "db.insert('ledger','b',{...data,name:'x'.repeat(8193)})",
        "db.insert('ledger','b',{...data,kind:'x'.repeat(513)})",
        "db.batch([{op:'insert',collection:'ledger',id:'x',data},{op:'remove',collection:'bad',id:'y'}])",
        "db.batch([])", "db.get('other','x')", "db.query('ledger',{where:{name:'a'}})",
        "db.query('ledger',{sql:'SELECT 1'})", "db.aggregate('ledger',{op:'sum',field:'color'})",
        "db.aggregate('ledger',{op:'not-an-aggregate'})",
        "for(let i=0;i<129;i++) db.get('ledger','a')",
    ]{
        let lab=probe(&format!(r#"const data={{kind:"a",color:"red",units:2,name:"a"}};
            db.insert("ledger","a",data); host.set({{swatches:[{{name:"x",color:"red"}}]}});
            try {{ {invalid} }} catch (_) {{}} return {{total:1}};"#),false);
        lab.reject(paint("attempt"));
        assert_eq!(lab.ok(read("a"))["revision"],0);
        let db=open(lab.dir.path()).unwrap();
        for table in ["record_rows","record_index","receipts"] {
            assert_eq!(db.query_row(&format!("SELECT count(*) FROM {table}"),[],|r|r.get::<_,i64>(0)).unwrap(),0,"{invalid}");
        }
    }
    let lab = probe("try {db.remove('ledger','a')} catch (_) {}", true);
    lab.reject(read("a"));
    for (field, value) in [
        ("indexes", json!(["missing"])),
        ("indexes", json!(["kind", "kind"])),
        ("fields", json!({})),
    ] {
        let mut bad = install_studio();
        bad["package"]["manifest"]["collections"]["ledger"][field] = value;
        let p: Package = serde_json::from_value(bad["package"].clone()).unwrap();
        assert!(p.validate().is_err());
    }
}

#[test]
fn records_late_transaction_failure_rolls_back_the_entire_action() {
    let lab = Lab::new();
    let db = open(lab.dir.path()).unwrap();
    db.execute_batch("CREATE TRIGGER reject_success BEFORE INSERT ON audit
        WHEN NEW.outcome='ok' AND NEW.verb='paint' BEGIN SELECT RAISE(ABORT,'simulated disk error'); END;").unwrap();
    lab.reject(paint("once"));
    assert_eq!(lab.ok(read("a"))["revision"], 0);
    assert_eq!(lab.ok(read("a"))["output"]["balance"], 0);
    db.execute_batch("DROP TRIGGER reject_success").unwrap();
    assert_eq!(lab.ok(paint("once"))["revision"], 1);
    assert_eq!(lab.ok(paint("once"))["revision"], 1);
    assert_eq!(lab.ok(read("a"))["output"]["balance"], 1);
}

#[test]
fn expired_callback_discards_staged_records_and_action_timeout_rolls_back() {
    let lab = probe(
        r#"
        db.insert("ledger","late",{kind:"paint",color:"red",units:1,name:"late"});
        host.set({swatches:[{name:"late",color:"red"}]});
        host.events.emit("swatch.added", {name, color});
        for (;;) {}
        "#,
        false,
    );
    let db = open(lab.dir.path()).unwrap();
    let plugin = package(&db, "studio").unwrap();
    {
        let session = crate::plugins::records::Session::new(&db, "a").unwrap();
        let tx = session.db.unchecked_transaction().unwrap();
        let actor = authenticate(&tx, &lab.key).unwrap();
        let perform = session
            .bind(&plugin.manifest.collections, true, &actor)
            .unwrap();
        let request = json!({"action":"write","write":true,"state":{"swatches":[]}});
        let result = bifrost_script::run_plugin_with_db(
            r#"{write(_, h){h.db.insert("ledger","late",{kind:"paint",color:"red",units:1,name:"late"});return {total:1}}}"#,
            &request,
            move |op| {
                let value = perform(op);
                std::thread::sleep(std::time::Duration::from_millis(300));
                value
            },
        );
        assert!(matches!(
            result,
            Err(bifrost_script::ScriptError::Timeout(250))
        ));
        // The host callback completed successfully in TEMP. Nothing from a
        // timed out evaluation is eligible for the final write transaction.
        session.finish().unwrap();
        assert!(tx
            .prepare("SELECT 1 FROM changes WHERE id='late'")
            .unwrap()
            .exists([])
            .unwrap());
    }
    lab.reject(paint("timeout"));
    let fresh = lab.ok(read("a"));
    assert_eq!(fresh["revision"], 0);
    assert_eq!(fresh["output"]["total"], 0);
    for table in ["record_rows", "record_index", "receipts", "async_jobs"] {
        assert!(!db
            .prepare(&format!("SELECT 1 FROM {table}"))
            .unwrap()
            .exists([])
            .unwrap());
    }
}

#[test]
fn write_page_survives_deleted_high_water_and_staged_changes() {
    let lab = probe(
        r#"
        const row={kind:"paint",name,color,units:1};
        if(db.get("ledger","first")){
            db.insert("ledger","fourth",row);
            return {total:db.aggregate("ledger")};
        }
        db.batch(["first","discard","second","third"].map(id=>({
            op:"insert",collection:"ledger",id,data:row
        })));
        db.remove("ledger","discard");
        db.update("ledger","second",{...row,units:2});
        const first=db.query("ledger",{where:{kind:"paint"},limit:1});
        if(first.rows[0].id!=="first")throw Error();
        return {total:first.next};
        "#,
        false,
    );
    let db = open(lab.dir.path()).unwrap();
    db.execute_batch(
        "INSERT INTO record_rows(instance,collection,id,doc,seq)
        VALUES('a','ledger','deleted','{}',100);
        DELETE FROM record_rows WHERE id='deleted';",
    )
    .unwrap();
    let receipt = lab.ok(paint("page"));
    assert_eq!(lab.ok(paint("page")), receipt);
    let cursor = receipt["output"]["total"].as_i64().unwrap();
    let second = lab.ok(history("a", cursor, 1));
    assert_eq!(second["output"]["rows"][0]["id"], "second");
    assert_eq!(second["output"]["rows"][0]["data"]["units"], 2);
    let cursor = second["output"]["next"].as_i64().unwrap();
    let third = lab.ok(history("a", cursor, 1));
    assert_eq!(third["output"]["rows"][0]["id"], "third");
    assert_eq!(third["output"]["next"], 0);
    // A removed staged insert leaves the logical sequence ahead of SQLite.
    assert_eq!(lab.ok(paint("later"))["output"]["total"], 4);
    let rest = lab.ok(history("a", cursor, 10));
    let rows = rest["output"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "third");
    assert_eq!(rows[1]["id"], "fourth");
}

#[test]
fn staged_cursor_is_independent_of_an_interleaved_instance_commit() {
    let lab = Lab::new();
    let mut db = open(lab.dir.path()).unwrap();
    let actor = authenticate(&db, &lab.key).unwrap();
    let session = crate::plugins::records::Session::new(&db, "a").unwrap();
    let tx = session.db.unchecked_transaction().unwrap();
    let p = package(&tx, "studio").unwrap();
    let store = session.bind(&p.manifest.collections, true, &actor).unwrap();
    let proposal = bifrost_script::run_plugin_with_db(
        r#"{write(_,h){
          for (const id of ["a","b","c"]) h.db.insert("ledger",id,{kind:"paint",name:id,color:"blue",units:1});
          return h.db.query("ledger",{limit:1,descending:true});
        }}"#,
        &json!({"action":"write","write":true,"state":{"swatches":[]}}),
        store,
    ).unwrap();
    session.finish().unwrap();
    tx.commit().unwrap();
    assert_eq!(proposal["output"]["rows"][0]["id"], "c");
    let next = proposal["output"]["next"].as_i64().unwrap();
    let mut other = paint("interleave");
    other["instance"] = json!("b");
    lab.ok(other);
    let commit = db.transaction().unwrap();
    session.apply(&commit).unwrap();
    commit.commit().unwrap();
    let reader = crate::plugins::records::Session::new(&db, "a").unwrap();
    let store = reader.bind(&p.manifest.collections, false, &actor).unwrap();
    let rest = bifrost_script::run_plugin_with_db(
        r#"{read({after},h){return h.db.query("ledger",{after,descending:true});}}"#,
        &json!({"action":"read","input":{"after":next},"write":false,"state":{"swatches":[]}}),
        store,
    )
    .unwrap();
    reader.finish().unwrap();
    let ids: Vec<_> = rest["output"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["b", "a"]);
}

#[test]
fn upgrading_legacy_rows_keeps_committed_cursors() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE record_rows(instance TEXT, collection TEXT, id TEXT, doc TEXT,
          seq INTEGER PRIMARY KEY AUTOINCREMENT, UNIQUE(instance,collection,id));
         INSERT INTO record_rows VALUES('a','ledger','old','{}',90);",
    )
    .unwrap();
    for _ in 0..2 {
        crate::plugins::records::schema(&db).unwrap();
        let cursor: i64 = db
            .query_row("SELECT COALESCE(page_seq,seq) FROM record_rows", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(cursor, 90);
    }
}

#[test]
fn require_explicit_scope_for_external_packages_but_read_legacy_rows() {
    let lab = Lab::new();
    let mut pkg = install_studio()["package"].take();
    pkg["manifest"]["collections"]["ledger"]
        .as_object_mut()
        .unwrap()
        .remove("shared");
    let mut check = vec![pkg.clone()];
    for flag in [json!(null), json!(false), json!("all")] {
        let mut bad = pkg.clone();
        bad["manifest"]["collections"]["ledger"]["shared"] = flag;
        check.push(bad);
    }
    let mut both = super::install_studio()["package"].take();
    both["manifest"]["collections"]["ledger"]["policy"] = json!({"owner":"name","rules":[]});
    check.push(both);
    for invalid in check {
        assert!(verify_package(invalid.clone(), None, 0).is_err());
        let mut install = json!({"op":"install","package":invalid});
        install["package"]["manifest"]["id"] = json!("fresh");
        lab.reject(install);
    }
    lab.ok(paint("initial"));
    let db = open(lab.dir.path()).unwrap();
    db.execute(
        "UPDATE definitions SET package=?,manifest=? WHERE plugin='studio'",
        params![encode(&pkg).unwrap(), encode(&pkg["manifest"]).unwrap()],
    )
    .unwrap();
    assert_eq!(lab.ok(read("a"))["output"]["balance"], 1);
}
