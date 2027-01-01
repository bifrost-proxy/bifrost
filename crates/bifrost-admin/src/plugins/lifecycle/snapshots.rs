use super::*;

pub(super) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS lifecycle_backups(
            backup TEXT PRIMARY KEY, plugin TEXT NOT NULL, version TEXT NOT NULL,
            at INTEGER NOT NULL, reason TEXT NOT NULL, package TEXT NOT NULL,
            digest TEXT NOT NULL, publisher TEXT, records INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS lifecycle_by_plugin ON lifecycle_backups(plugin,version);
        CREATE TABLE IF NOT EXISTS lifecycle_states(
            backup TEXT,instance TEXT,state TEXT,revision INTEGER,PRIMARY KEY(backup,instance));
        CREATE TABLE IF NOT EXISTS lifecycle_rows(
            backup TEXT,instance TEXT,collection TEXT,id TEXT,doc TEXT,seq INTEGER,
            PRIMARY KEY(backup,seq));
        CREATE TABLE IF NOT EXISTS lifecycle_index(
            backup TEXT,instance TEXT,collection TEXT,field TEXT,value TEXT,id TEXT,
            PRIMARY KEY(backup,instance,collection,field,value,id));
    ",
    )?;
    Ok(())
}

fn has_records(db: &Connection) -> Result<bool> {
    let count:i64=db.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('record_rows','record_index')",[],|r|r.get(0))?;
    ensure(count != 1, "incomplete collection store")?;
    Ok(count == 2)
}

pub(in crate::plugins) fn backup(db: &Connection, plugin: &str, reason: &str) -> Result<String> {
    let p = current(db, plugin)?.ok_or(Error::Invalid("plugin is not installed"))?;
    ensure(p.package.is_some(), "plugin is not installed")?;
    let backup = fresh();
    let records = has_records(db)?;
    db.execute(
        "INSERT INTO lifecycle_backups VALUES(?,?,?,?,?,?,?,?,?)",
        params![
            backup,
            plugin,
            p.manifest.version,
            now(),
            reason,
            p.package,
            p.digest,
            p.publisher,
            records
        ],
    )?;
    db.execute("INSERT INTO lifecycle_states SELECT ?,instance,state,revision FROM instances WHERE plugin=?",params![backup,plugin])?;
    if records {
        db.execute("INSERT INTO lifecycle_rows SELECT ?,instance,collection,id,doc,seq FROM record_rows JOIN instances USING(instance) WHERE plugin=?",params![backup,plugin])?;
        db.execute("INSERT INTO lifecycle_index SELECT ?,instance,collection,field,value,id FROM record_index JOIN instances USING(instance) WHERE plugin=?",params![backup,plugin])?;
    }
    Ok(backup)
}

pub(in crate::plugins) fn history(db: &Connection, plugin: &str) -> Result<Value> {
    let p = current(db, plugin)?.ok_or(Error::Invalid("unknown plugin"))?;
    let mut stmt = db.prepare(
        "SELECT backup,version,at,reason,digest,publisher,
        (SELECT count(*) FROM lifecycle_states WHERE backup=b.backup)
        FROM lifecycle_backups b WHERE plugin=? ORDER BY rowid DESC",
    )?;
    let active = p.manifest.version()?;
    let backups=stmt.query_map([plugin],|r| Ok(json!({
        "backup":r.get::<_,String>(0)?,"version":r.get::<_,String>(1)?,"at":r.get::<_,i64>(2)?,
        "reason":r.get::<_,String>(3)?,"digest":r.get::<_,String>(4)?,"publisher":r.get::<_,Option<String>>(5)?,
        "instances":r.get::<_,i64>(6)?,
        "can_rollback":semver::Version::parse(&r.get::<_,String>(1)?).is_ok_and(|v|v.cmp_precedence(&active).is_lt())
    })))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(
        json!({"plugin":plugin,"installed":p.package.is_some(),"digest":p.digest,
        "publisher":p.publisher,"trusted_publisher":p.trusted,"version":p.manifest.version,"backups":backups}),
    )
}

pub(super) fn load(
    db: &Connection,
    plugin: &str,
    backup: Option<&str>,
    version: Option<&str>,
) -> Result<(String, Package)> {
    let (key, text, checksum): (String, String, String) = db
        .query_row(
            "SELECT backup,package,digest FROM lifecycle_backups
         WHERE plugin=? AND (backup=? OR version=?) ORDER BY rowid DESC LIMIT 1",
            params![plugin, backup, version],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?
        .ok_or(Error::Invalid("backup or version not found"))?;
    let package: Package = serde_json::from_str(&text)?;
    ensure(
        digest(&text) == checksum && package.manifest.id == plugin,
        "invalid backup package",
    )?;
    Ok((key, package))
}

// Never resurrect mounts, credentials, space policy, outbox entries or receipts.
// Refuse to discard instances created after the selected snapshot.
pub(super) fn restore(db: &Connection, backup: &str, m: &Manifest) -> Result<()> {
    let records: bool = db.query_row(
        "SELECT records FROM lifecycle_backups WHERE backup=? AND plugin=?",
        params![backup, m.id],
        |r| r.get(0),
    )?;
    let mismatch:bool=db.query_row(
        "SELECT EXISTS(SELECT instance FROM instances WHERE plugin=?1 EXCEPT SELECT instance FROM lifecycle_states WHERE backup=?2)
         OR EXISTS(SELECT instance FROM lifecycle_states WHERE backup=?2 EXCEPT SELECT instance FROM instances WHERE plugin=?1)",
        params![m.id,backup],|r|r.get(0))?;
    ensure(!mismatch, "instance set changed since backup")?;
    let mut stmt = db.prepare("SELECT instance,state FROM lifecycle_states WHERE backup=?")?;
    let mut rows = stmt.query([backup])?;
    while let Some(row) = rows.next()? {
        let text: String = row.get(1)?;
        check(&m.data.fields, &serde_json::from_str(&text)?)?;
        db.execute(
            "UPDATE instances SET state=?,revision=revision+1 WHERE instance=? AND plugin=?",
            params![text, row.get::<_, String>(0)?, m.id],
        )?;
    }
    if has_records(db)? {
        db.execute("DELETE FROM record_index WHERE instance IN (SELECT instance FROM instances WHERE plugin=?)",[&m.id])?;
        db.execute("DELETE FROM record_rows WHERE instance IN (SELECT instance FROM instances WHERE plugin=?)",[&m.id])?;
        db.execute(
            "INSERT INTO record_rows(instance,collection,id,doc)
            SELECT instance,collection,id,doc FROM lifecycle_rows JOIN instances USING(instance)
            WHERE backup=? AND plugin=? ORDER BY seq",
            params![backup, m.id],
        )?;
        db.execute("INSERT INTO record_index(instance,collection,field,value,id)
            SELECT instance,collection,field,value,id FROM lifecycle_index JOIN instances USING(instance)
            WHERE backup=? AND plugin=?",params![backup,m.id])?;
    } else {
        ensure(!records, "collection store unavailable")?;
    }
    Ok(())
}
