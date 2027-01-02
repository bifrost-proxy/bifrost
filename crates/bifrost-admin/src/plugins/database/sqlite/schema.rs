use super::*;
// A foreign or unmarked nonempty file must not be upgraded, repaired or reset.
const ID: i64 = 0x4246504C; // BFPL
const VERSION: i64 = 2;

fn schema_state(db: &Connection) -> std::result::Result<Option<i64>, EnsureError> {
    let (id, version): (i64, i64) = db.query_row(
        "SELECT application_id,user_version FROM pragma_application_id,pragma_user_version",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    match (id, version) {
        (ID, v) if (1..=VERSION).contains(&v) => Ok(Some(v)),
        (0, 0) => Ok(None),
        _ => Err(Error::from(Failure::Schema).into()),
    }
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
    )
}

pub(super) fn ensure_schema(db: &mut Connection) -> Result<()> {
    for attempt in 0..25u64 {
        match ensure_schema_once(db) {
            Ok(()) => return Ok(()),
            Err(EnsureError::Sqlite(err)) if is_sqlite_busy(&err) && attempt < 24 => {
                std::thread::sleep(std::time::Duration::from_millis(10 + attempt * 5));
            }
            Err(EnsureError::Sqlite(err)) => return Err(err.into()),
            Err(EnsureError::Domain(err)) => return Err(err),
        }
    }
    Err(Failure::Unavailable.into())
}

#[derive(Debug)]
enum EnsureError {
    Sqlite(rusqlite::Error),
    Domain(Error),
}

impl From<rusqlite::Error> for EnsureError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Sqlite(err)
    }
}

impl From<Error> for EnsureError {
    fn from(err: Error) -> Self {
        Self::Domain(err)
    }
}

fn ensure_schema_once(db: &mut Connection) -> std::result::Result<(), EnsureError> {
    let state = schema_state(db)?;
    if state != Some(VERSION) {
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        // Only the first opener creates or upgrades the schema. Check again after waiting.
        match schema_state(&tx)? {
            Some(VERSION) => {}
            Some(1) => {
                proposals(&tx)?;
                tx.pragma_update(None, "user_version", VERSION)?;
            }
            None => {
                // BEGIN IMMEDIATE already reserves page one on some SQLite builds.
                // Check the physical file while holding the write lock instead.
                let path = tx.path().ok_or(Error::from(Failure::Unavailable))?;
                if std::fs::metadata(path)
                    .map_err(|_| Error::from(Failure::Unavailable))?
                    .len()
                    != 0
                    || tx
                        .prepare("SELECT 1 FROM sqlite_schema LIMIT 1")?
                        .exists([])?
                {
                    return Err(Error::from(Failure::Schema).into());
                }
                create(&tx)?;
                tx.pragma_update(None, "application_id", ID)?;
                tx.pragma_update(None, "user_version", VERSION)?;
            }
            _ => return Err(Error::from(Failure::Schema).into()),
        }
        tx.commit()?;
    }
    let mode: String = db.pragma_query_value(None, "journal_mode", |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        db.pragma_update(None, "journal_mode", "WAL")?;
    }
    Ok(())
}

fn create(db: &Connection) -> Result<()> {
    db.execute_batch("
        CREATE TABLE definitions(plugin TEXT PRIMARY KEY,manifest TEXT,package TEXT,generation TEXT,enabled INTEGER,title TEXT);
        CREATE TABLE instances(instance TEXT PRIMARY KEY,plugin TEXT,space TEXT,state TEXT,revision INTEGER);
        CREATE TABLE mounts(mount TEXT PRIMARY KEY,instance TEXT,provider TEXT,member TEXT,permissions TEXT,UNIQUE(instance,provider,member));
        CREATE TABLE credentials(hash TEXT PRIMARY KEY,actor TEXT,expires INTEGER);
        CREATE TABLE receipts(instance TEXT,actor TEXT,key TEXT,fingerprint TEXT,receipt TEXT,PRIMARY KEY(instance,actor,key));
        CREATE TABLE audit(at INTEGER,actor TEXT,verb TEXT,target TEXT,outcome TEXT);
        CREATE TABLE channel_choices(code TEXT PRIMARY KEY, binding TEXT, instance TEXT, stamp TEXT, batch TEXT, verb TEXT, data TEXT, expires INTEGER, message TEXT);
    ")?;
    records(db)?;
    lifecycle(db)?;
    snapshots(db)?;
    jobs(db)?;
    delegation(db)?;
    space(db)?;
    approval(db)?;
    app(db)?;
    proposals(db)?;
    Ok(())
}
fn records(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE record_rows(
          instance TEXT NOT NULL, collection TEXT NOT NULL, id TEXT NOT NULL, doc TEXT NOT NULL,
          seq INTEGER NOT NULL, PRIMARY KEY(instance,collection,id), UNIQUE(instance,seq));
        CREATE TABLE record_clocks(instance TEXT PRIMARY KEY, high INTEGER NOT NULL);
        CREATE TABLE record_index(
          instance TEXT NOT NULL, collection TEXT NOT NULL, field TEXT NOT NULL,
          value TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY(instance,collection,field,value,id));
        CREATE INDEX record_page_order ON record_rows(instance,collection,seq);
        CREATE INDEX record_lookup ON record_index(instance,collection,id);
    ",
    )?;
    Ok(())
}
fn lifecycle(db: &Connection) -> Result<()> {
    db.execute_batch("
        CREATE TABLE lifecycle_recovery(singleton INTEGER PRIMARY KEY CHECK(singleton=1),hash TEXT NOT NULL);
        CREATE TABLE lifecycle_source(plugin TEXT PRIMARY KEY,digest TEXT NOT NULL,publisher TEXT,trusted TEXT);
    ")?;
    Ok(())
}
fn snapshots(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE lifecycle_backups(
            backup TEXT PRIMARY KEY, plugin TEXT NOT NULL, version TEXT NOT NULL,
            at INTEGER NOT NULL, reason TEXT NOT NULL, package TEXT NOT NULL,
            digest TEXT NOT NULL, publisher TEXT);
        CREATE INDEX lifecycle_by_plugin ON lifecycle_backups(plugin,version);
        CREATE TABLE lifecycle_states(
            backup TEXT,instance TEXT,state TEXT,revision INTEGER,PRIMARY KEY(backup,instance));
        CREATE TABLE lifecycle_rows(
            backup TEXT,instance TEXT,collection TEXT,id TEXT,doc TEXT,seq INTEGER,
            PRIMARY KEY(backup,instance,seq));
        CREATE TABLE lifecycle_index(
            backup TEXT,instance TEXT,collection TEXT,field TEXT,value TEXT,id TEXT,
            PRIMARY KEY(backup,instance,collection,field,value,id));
    ",
    )?;
    Ok(())
}
fn jobs(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
      CREATE TABLE async_grants(
        instance TEXT, capability TEXT, epoch TEXT, grant_id TEXT, target_epoch TEXT,
        PRIMARY KEY(instance, capability));
      CREATE TABLE async_subscriptions(
        instance TEXT, topic TEXT, action TEXT, epoch TEXT, subscription TEXT,
        PRIMARY KEY(instance,topic));
      CREATE TABLE async_previews(
        nonce TEXT PRIMARY KEY, instance TEXT, subject TEXT, expires INTEGER,
        UNIQUE(instance,subject));
      CREATE TABLE async_jobs(
        id TEXT PRIMARY KEY, instance TEXT NOT NULL, capability TEXT, ticket TEXT NOT NULL,
        created INTEGER, status TEXT, due INTEGER, ready INTEGER, attempts INTEGER DEFAULT 0,
        lease TEXT, result TEXT, error TEXT);
      CREATE INDEX async_jobs_due ON async_jobs(status,ready);
      CREATE INDEX async_jobs_history ON async_jobs(instance,created);
      CREATE INDEX async_jobs_active ON async_jobs(instance,status);
      CREATE TABLE async_files(
        instance TEXT, path TEXT, content TEXT, PRIMARY KEY(instance,path));
      CREATE TABLE async_inbox(
        id TEXT PRIMARY KEY, instance TEXT, message TEXT, created INTEGER);
    ",
    )?;
    Ok(())
}
fn delegation(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE async_delegation_limits(
          instance TEXT, capability TEXT, grant_id TEXT UNIQUE, seconds INTEGER NOT NULL,
          PRIMARY KEY(instance,capability));
        CREATE TABLE async_delegations(
          job TEXT PRIMARY KEY, root TEXT NOT NULL, member TEXT NOT NULL,
          expires INTEGER NOT NULL, scope TEXT NOT NULL, fingerprint TEXT NOT NULL,
          revoked INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX async_delegation_root ON async_delegations(root);
    ",
    )?;
    Ok(())
}
fn space(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE identity_roles(
            space TEXT, role TEXT, plugin TEXT, permissions TEXT,
            PRIMARY KEY(space,role,plugin));
        CREATE TABLE identity_members(
            space TEXT, subject TEXT, role TEXT, principal TEXT UNIQUE, epoch TEXT,
            PRIMARY KEY(space,subject));
        CREATE TABLE identity_bindings(
            binding TEXT PRIMARY KEY, space TEXT, subject TEXT, provider TEXT, member TEXT,
            UNIQUE(space,provider,member));
        CREATE TABLE identity_pending(
            challenge TEXT PRIMARY KEY, space TEXT, subject TEXT, provider TEXT, member TEXT,
            epoch TEXT, expires INTEGER, UNIQUE(space,provider,member));
        CREATE TABLE identity_overrides(
            space TEXT, subject TEXT, instance TEXT, permissions TEXT,
            PRIMARY KEY(space,subject,instance));
    ",
    )?;
    Ok(())
}
fn approval(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE approval_requests(
        id TEXT PRIMARY KEY, instance TEXT, principal TEXT, opkey TEXT, doc TEXT,
        UNIQUE(instance,principal,opkey));
        CREATE TABLE approval_owner(singleton INTEGER PRIMARY KEY, epoch TEXT);",
    )?;
    Ok(())
}
fn app(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
      CREATE TABLE app_invites(
        id TEXT PRIMARY KEY, digest TEXT UNIQUE, instance TEXT, subject TEXT,
        epoch TEXT, issuer TEXT, generation TEXT, expires INTEGER, UNIQUE(instance,subject));
      CREATE TABLE app_sessions(
        id TEXT PRIMARY KEY, credential TEXT UNIQUE, plugin TEXT, generation TEXT,
        instance TEXT, subject TEXT, binding TEXT, issuer TEXT, source TEXT, expires INTEGER);
      CREATE TRIGGER app_session_cleanup AFTER DELETE ON app_sessions BEGIN
        DELETE FROM credentials WHERE hash=old.credential;
        DELETE FROM identity_bindings WHERE provider='app.local' AND binding=old.binding;
      END;
    ",
    )?;
    Ok(())
}

fn proposals(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
      CREATE TABLE IF NOT EXISTS write_proposals(
        id TEXT PRIMARY KEY,
        token_hash TEXT UNIQUE NOT NULL,
        code_hash TEXT UNIQUE NOT NULL,
        instance TEXT NOT NULL,
        plugin TEXT NOT NULL,
        action TEXT NOT NULL,
        input TEXT NOT NULL,
        summary TEXT NOT NULL,
        principal TEXT NOT NULL,
        provider TEXT NOT NULL,
        member TEXT NOT NULL,
        created_by_role TEXT NOT NULL,
        auth_fingerprint TEXT NOT NULL,
        generation TEXT NOT NULL,
        pinned_revision INTEGER,
        idempotency_key TEXT NOT NULL,
        lease_hash TEXT NOT NULL,
        status TEXT NOT NULL,
        message_id TEXT,
        result TEXT,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL
      );
      CREATE INDEX IF NOT EXISTS write_proposals_principal ON write_proposals(principal, status, expires_at);
      CREATE INDEX IF NOT EXISTS write_proposals_lease ON write_proposals(lease_hash, created_at);
    ",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn concurrent_first_open_produces_one_owner_and_reusable_schema() {
        let dir = tempfile::tempdir().unwrap();
        let barrier = Barrier::new(4);
        let results = std::thread::scope(|s| {
            let handles = (0..4)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        initialize(dir.path())
                    })
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Vec<_>>()
        });
        let mut owners = vec![];
        for result in results {
            match result {
                Ok(token) => owners.push(token),
                Err(e) => assert_eq!(e, "plugin center already initialized"),
            }
        }
        assert_eq!(owners.len(), 1);
        let mut db = open(dir.path()).unwrap();
        assert_eq!(schema_state(db.fixture()).unwrap(), Some(VERSION));
        assert!(authenticate(&db, &owners[0]).is_ok());
        dispatch(
            &mut db,
            &owners[0],
            serde_json::from_value(crate::plugins::tests::install_studio()).unwrap(),
        )
        .unwrap();
        drop(db);
        let db = open(dir.path()).unwrap();
        assert!(package(&db, "studio").is_ok());
    }

    #[test]
    fn refuses_unmarked_foreign_and_newer_files_without_writing_them() {
        for (app, version) in [(0, 0), (9, VERSION), (ID, 0), (ID, VERSION + 1)] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("plugins.sqlite3");
            let db = Connection::open(&path).unwrap();
            db.execute_batch(
                "CREATE TABLE sentinel(value TEXT); INSERT INTO sentinel VALUES('untouched')",
            )
            .unwrap();
            db.pragma_update(None, "application_id", app).unwrap();
            db.pragma_update(None, "user_version", version).unwrap();
            drop(db);
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(
                initialize(dir.path()).unwrap_err(),
                "unsupported database schema"
            );
            assert_eq!(std::fs::read(path).unwrap(), bytes);
            assert_eq!(dir.path().read_dir().unwrap().count(), 1);
        }
    }
}
