//! A purposefully limited, non-SQL adapter for the studio credit contract.
//! Unsupported domains fail closed rather than falling back to the host.
use super::*;
use crate::plugins::tests::{install_studio, mount};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Default)]
struct State {
    revision: i64,
    receipts: BTreeMap<(String, String), (String, String)>,
    credits: BTreeMap<String, (i64, String)>,
}
#[derive(Clone, Default)]
struct Memory {
    committed: Arc<Mutex<State>>,
    fail: Arc<AtomicBool>,
}
struct Session {
    source: Memory,
    transaction: RefCell<Option<(bool, i64, State)>>,
    changes: RefCell<Vec<(String, String)>>,
}
impl Factory for Memory {
    type Session = Store;
    fn exists(&self) -> bool {
        true
    }
    fn connect(&self) -> std::result::Result<Store, Failure> {
        Ok(Store(Box::new(Session {
            source: self.clone(),
            transaction: RefCell::default(),
            changes: RefCell::default(),
        })))
    }
}
impl Session {
    fn current(&self) -> State {
        self.transaction
            .borrow()
            .as_ref()
            .map(|(_, _, s)| s.clone())
            .unwrap_or_else(|| self.source.committed.lock().unwrap().clone())
    }
    fn update<T>(&self, mutate: impl FnOnce(&mut State) -> T) -> Result<T> {
        let mut tx = self.transaction.borrow_mut();
        let Some((true, _, s)) = tx.as_mut() else {
            return Err(Error::Denied);
        };
        Ok(mutate(s))
    }
}
impl Backend for Session {
    fn accounts(&self) -> Result<&dyn Accounts> {
        Err(Failure::Unsupported.into())
    }
    fn catalog(&self) -> Result<&dyn Catalog> {
        Err(Failure::Unsupported.into())
    }
    fn jobs(&self) -> Result<&dyn Jobs> {
        Err(Failure::Unsupported.into())
    }
    fn approvals(&self) -> Result<&dyn Approvals> {
        Err(Failure::Unsupported.into())
    }
    fn proposals(&self) -> Result<&dyn Proposals> {
        Err(Failure::Unsupported.into())
    }
    fn ledger(&self) -> Result<&dyn Ledger> {
        Ok(self)
    }
    fn snapshot(&self, _: Deadline) -> Result<Store> {
        connect(&self.source)
    }
    fn begin(&self, write: bool) -> Result<()> {
        let mut tx = self.transaction.borrow_mut();
        assert!(tx.is_none());
        let state = self.source.committed.lock().unwrap().clone();
        *tx = Some((write, state.revision, state));
        Ok(())
    }
    fn commit(&self) -> Result<()> {
        let mut tx = self.transaction.borrow_mut();
        if let Some((true, revision, state)) = tx.as_ref() {
            let mut committed = self.source.committed.lock().unwrap();
            if *revision != committed.revision {
                return Err(Error::Conflict);
            }
            *committed = state.clone();
        }
        tx.take();
        Ok(())
    }
    fn rollback(&self) -> Result<()> {
        self.transaction.borrow_mut().take();
        Ok(())
    }
}
impl Core for Session {
    fn credential(&self, key: &str, _: i64) -> Result<Option<String>> {
        Ok((key==access::hash("token")).then(||json!({"role":"member","provider":"p","member":"me","session":"","mounts":["grant"]}).to_string()))
    }
    fn credential_live(&self, key: &str, t: i64) -> Result<bool> {
        Ok(self.credential(key, t)?.is_some())
    }
    fn app_session(&self, _: &str) -> Result<Option<AppSessionRow>> {
        Ok(None)
    }
    fn approval_by_key(&self, _: &str, _: &str, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
    fn member_grant(&self, p: &str, m: &str, i: &str) -> Result<Option<MemberGrantRow>> {
        Ok(((p, m, i) == ("p", "me", "a")).then(|| {
            let rights = json!(["browse", "paint"]).to_string();
            (
                "grant".into(),
                "epoch".into(),
                i.into(),
                "subject".into(),
                rights.clone(),
                rights,
                install_studio()["package"]["manifest"].to_string(),
            )
        }))
    }
    fn member_role(&self, _: &str, _: &str, _: &str) -> Result<Option<String>> {
        Ok(None)
    }
    fn generation(&self, plugin: &str) -> Result<String> {
        assert_eq!(plugin, "studio");
        Ok("one".into())
    }
    fn package(&self, plugin: &str) -> Result<Option<String>> {
        Ok((plugin == "studio").then(|| install_studio()["package"].to_string()))
    }
    fn instance(&self, i: &str) -> Result<Option<(String, String, i64)>> {
        Ok((i == "a").then(|| {
            (
                "studio".into(),
                install_studio()["package"]["manifest"]["data"]["initial"].to_string(),
                self.current().revision,
            )
        }))
    }
    fn advance_instance(&self, state: &str, i: &str, rev: i64) -> Result<usize> {
        assert_eq!(
            state,
            install_studio()["package"]["manifest"]["data"]["initial"].to_string()
        );
        self.update(|s| {
            if i != "a" || s.revision != rev {
                0
            } else {
                s.revision += 1;
                1
            }
        })
    }
    fn receipt(&self, i: &str, actor: &str, key: &str) -> Result<Option<(String, String)>> {
        assert_eq!(i, "a");
        let s = self.current();
        Ok(s.receipts.get(&(actor.into(), key.into())).cloned())
    }
    fn save_receipt(
        &self,
        i: &str,
        actor: &str,
        key: Option<&str>,
        fp: &str,
        doc: &str,
    ) -> Result<usize> {
        assert_eq!(i, "a");
        self.update(|s| {
            assert!(s
                .receipts
                .insert((actor.into(), key.unwrap().into()), (fp.into(), doc.into()))
                .is_none());
            1
        })
    }
    fn audit(&self, _: i64, _: &str, _: &str, _: &str, outcome: &str) -> Result<usize> {
        if outcome == "ok" && self.source.fail.load(Ordering::Acquire) {
            return Err(Failure::Unavailable.into());
        }
        Ok(1)
    }
}
impl Ledger for Session {
    fn get(&self, i: &str, c: &str, key: &str) -> Result<Option<(i64, String)>> {
        assert_eq!((i, c), ("a", "ledger"));
        Ok(self.current().credits.get(key).cloned().or_else(|| {
            self.changes
                .borrow()
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, doc)| (0, doc.clone()))
        }))
    }
    fn page(&self, _: Filter<'_>, _: Window) -> Result<Vec<(i64, String, String)>> {
        Err(Failure::Unsupported.into())
    }
    fn stage(
        &self,
        i: &str,
        c: &str,
        key: &str,
        doc: Option<&str>,
        seq: Option<i64>,
        _: &[(String, String)],
    ) -> Result<()> {
        assert_eq!((i, c, seq), ("a", "ledger", None));
        self.changes
            .borrow_mut()
            .push((key.into(), doc.unwrap().into()));
        Ok(())
    }
    fn aggregate(&self, f: Filter<'_>, op: Aggregate<'_>) -> Result<String> {
        assert_eq!((f.instance, f.collection), ("a", "ledger"));
        assert!(
            matches!(f.scope, RowFilter::None)
                && f.conditions.is_empty()
                && matches!(op, Aggregate::Sum("units"))
        );
        let state = self.current();
        let staged = self.changes.borrow();
        let sum = state
            .credits
            .values()
            .map(|(_, d)| d)
            .chain(staged.iter().map(|(_, d)| d))
            .map(|d| {
                serde_json::from_str::<Value>(d).unwrap()["units"]
                    .as_i64()
                    .unwrap()
            })
            .sum::<i64>();
        Ok(sum.to_string())
    }
    fn changes(&self) -> Result<ChangeSet> {
        Ok(ChangeSet {
            documents: self
                .changes
                .borrow()
                .iter()
                .map(|(k, d)| ("ledger".into(), k.clone(), Some(d.clone()), 0))
                .collect(),
            indexes: vec![],
        })
    }
    fn apply(&self, i: &str, set: ChangeSet) -> Result<()> {
        assert_eq!(i, "a");
        self.update(|s| {
            for (c, key, doc, _) in set.documents {
                assert_eq!(c, "ledger");
                assert!(s
                    .credits
                    .insert(key, (s.credits.len() as i64 + 1, doc.unwrap()))
                    .is_none());
            }
        })
    }
}

fn credit_contract(source: &dyn Factory<Session = Store>, token: &str, fail_audit: impl Fn(bool)) {
    let call = |key: &str, request: Value| {
        dispatch(&mut connect(source)?, key, serde_json::from_value(request)?)
    };
    let supply = json!({"op":"run","instance":"a","action":"supply","input":{"count":3,"note":"test"},"key":"seed"});
    let debit = |key: &str, n: i64| json!({"op":"run","instance":"a","action":"redeem","input":{"units":n},"key":key});
    assert!(matches!(call("wrong", supply.clone()), Err(Error::Denied)));
    assert_eq!(call(token, supply).unwrap().0["output"]["balance"], 3);
    fail_audit(true);
    assert!(matches!(
        call(token, debit("purchase", 2)),
        Err(Error::Store(_))
    ));
    fail_audit(false);
    assert_eq!(
        connect(source).unwrap().instance("a").unwrap().unwrap().2,
        1
    );
    let (receipt, changed) = call(token, debit("purchase", 2)).unwrap();
    assert!(changed);
    assert_eq!(receipt["revision"], 2);
    assert_eq!(receipt["output"]["balance"], 1);
    assert_eq!(call(token, debit("purchase", 2)).unwrap(), (receipt, false));
    assert!(matches!(
        call(token, debit("purchase", 1)),
        Err(Error::Conflict)
    ));
    assert!(call(token, debit("overdraft", 2)).is_err());
    assert_eq!(
        call(token, debit("last", 1)).unwrap().0["output"]["balance"],
        0
    );
}
#[test]
fn credit_contract_in_memory() {
    let source = Memory::default();
    credit_contract(&source, "token", |enabled| {
        source.fail.store(enabled, Ordering::Release)
    });
}
#[test]
fn credit_contract_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let owner = initialize(dir.path()).unwrap();
    let source = factory(dir.path()).unwrap();
    let mut db = connect(source.as_ref()).unwrap();
    let setup = |db: &mut Store, op: Value| {
        dispatch(db, &owner, serde_json::from_value(op).unwrap())
            .unwrap()
            .0
    };
    setup(&mut db, install_studio());
    setup(
        &mut db,
        json!({"op":"create","plugin":"studio","space":"demo","instance":"a"}),
    );
    let member = setup(&mut db, mount("p"));
    credit_contract(
        source.as_ref(),
        member["token"].as_str().unwrap(),
        |enabled| {
            db.fixture().execute_batch(if enabled {
            "CREATE TRIGGER fail_write BEFORE INSERT ON audit WHEN NEW.outcome='ok' BEGIN SELECT RAISE(ABORT,'audit'); END"
        } else { "DROP TRIGGER fail_write" }).unwrap();
        },
    );
}
#[test]
fn unknown_backend_fails_closed_without_creating_or_disclosing_data() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("database.backend");
    std::fs::write(&marker, "postgres://secret@example").unwrap();
    assert_eq!(
        initialize(dir.path()).unwrap_err(),
        "unsupported database backend"
    );
    assert!(present(dir.path()).is_err());
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    std::fs::write(&marker, "sqlite\n").unwrap();
    initialize(dir.path()).unwrap();
    assert!(present(dir.path()).unwrap());
}

#[test]
fn plugin_business_and_contracts_have_no_driver_or_sql_escape_hatch() {
    fn inspect(path: &Path) {
        for file in std::fs::read_dir(path).unwrap() {
            let path = file.unwrap().path();
            if path.is_dir() {
                if !path.ends_with("tests") && !path.ends_with("database/sqlite") {
                    inspect(&path);
                }
            } else if path.extension().is_some_and(|e| e == "rs")
                && !path.ends_with("tests.rs")
                && !path.ends_with("database/registry.rs")
            {
                let text = std::fs::read_to_string(&path).unwrap();
                for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
                    let upper = line.to_ascii_uppercase();
                    for forbidden in [
                        "RUSQLITE",
                        "SQLX::",
                        "DIESEL::",
                        "SQLITE::",
                        ".SQLITE3",
                        "SELECT ",
                        "INSERT INTO ",
                        "DELETE FROM ",
                        "CREATE TABLE ",
                        "PRAGMA ",
                        ".PREPARE(",
                        ".EXECUTE_BATCH(",
                        ".QUERY_ROW(",
                        ".EXECUTE(",
                    ] {
                        assert!(
                            !upper.contains(forbidden),
                            "{} leaked {forbidden}",
                            path.display()
                        );
                    }
                }
            }
        }
    }
    inspect(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src/plugins"));
}
