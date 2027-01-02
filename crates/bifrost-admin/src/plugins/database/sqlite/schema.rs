use super::*;
pub(super) fn migrate(db: &Connection) -> Result<()> {
    records(db)?;
    lifecycle(db)?;
    snapshots(db)?;
    jobs(db)?;
    delegation(db)?;
    space(db)?;
    approval(db)?;
    app(db)?;
    Ok(())
}
fn records(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS record_rows(
          instance TEXT NOT NULL, collection TEXT NOT NULL, id TEXT NOT NULL, doc TEXT NOT NULL,
          seq INTEGER NOT NULL, PRIMARY KEY(instance,collection,id), UNIQUE(instance,seq));
        CREATE TABLE IF NOT EXISTS record_clocks(instance TEXT PRIMARY KEY, high INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS record_index(
          instance TEXT NOT NULL, collection TEXT NOT NULL, field TEXT NOT NULL,
          value TEXT NOT NULL, id TEXT NOT NULL, PRIMARY KEY(instance,collection,field,value,id));
        CREATE INDEX IF NOT EXISTS record_page_order ON record_rows(instance,collection,seq);
        CREATE INDEX IF NOT EXISTS record_lookup ON record_index(instance,collection,id);
    ",
    )?;
    Ok(())
}
fn lifecycle(db: &Connection) -> Result<()> {
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS lifecycle_recovery(singleton INTEGER PRIMARY KEY CHECK(singleton=1),hash TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS lifecycle_source(plugin TEXT PRIMARY KEY,digest TEXT NOT NULL,publisher TEXT,trusted TEXT);
    ")?;
    Ok(())
}
fn snapshots(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS lifecycle_backups(
            backup TEXT PRIMARY KEY, plugin TEXT NOT NULL, version TEXT NOT NULL,
            at INTEGER NOT NULL, reason TEXT NOT NULL, package TEXT NOT NULL,
            digest TEXT NOT NULL, publisher TEXT);
        CREATE INDEX IF NOT EXISTS lifecycle_by_plugin ON lifecycle_backups(plugin,version);
        CREATE TABLE IF NOT EXISTS lifecycle_states(
            backup TEXT,instance TEXT,state TEXT,revision INTEGER,PRIMARY KEY(backup,instance));
        CREATE TABLE IF NOT EXISTS lifecycle_rows(
            backup TEXT,instance TEXT,collection TEXT,id TEXT,doc TEXT,seq INTEGER,
            PRIMARY KEY(backup,instance,seq));
        CREATE TABLE IF NOT EXISTS lifecycle_index(
            backup TEXT,instance TEXT,collection TEXT,field TEXT,value TEXT,id TEXT,
            PRIMARY KEY(backup,instance,collection,field,value,id));
    ",
    )?;
    Ok(())
}
fn jobs(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
      CREATE TABLE IF NOT EXISTS async_grants(
        instance TEXT, capability TEXT, epoch TEXT, grant_id TEXT, target_epoch TEXT,
        PRIMARY KEY(instance, capability));
      CREATE TABLE IF NOT EXISTS async_subscriptions(
        instance TEXT, topic TEXT, action TEXT, epoch TEXT, subscription TEXT,
        PRIMARY KEY(instance,topic));
      CREATE TABLE IF NOT EXISTS async_previews(
        nonce TEXT PRIMARY KEY, instance TEXT, subject TEXT, expires INTEGER,
        UNIQUE(instance,subject));
      CREATE TABLE IF NOT EXISTS async_jobs(
        id TEXT PRIMARY KEY, instance TEXT NOT NULL, capability TEXT, ticket TEXT NOT NULL,
        created INTEGER, status TEXT, due INTEGER, ready INTEGER, attempts INTEGER DEFAULT 0,
        lease TEXT, result TEXT, error TEXT);
      CREATE INDEX IF NOT EXISTS async_jobs_due ON async_jobs(status,ready);
      CREATE INDEX IF NOT EXISTS async_jobs_history ON async_jobs(instance,created);
      CREATE INDEX IF NOT EXISTS async_jobs_active ON async_jobs(instance,status);
      CREATE TABLE IF NOT EXISTS async_files(
        instance TEXT, path TEXT, content TEXT, PRIMARY KEY(instance,path));
      CREATE TABLE IF NOT EXISTS async_inbox(
        id TEXT PRIMARY KEY, instance TEXT, message TEXT, created INTEGER);
    ",
    )?;
    Ok(())
}
fn delegation(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS async_delegation_limits(
          instance TEXT, capability TEXT, grant_id TEXT UNIQUE, seconds INTEGER NOT NULL,
          PRIMARY KEY(instance,capability));
        CREATE TABLE IF NOT EXISTS async_delegations(
          job TEXT PRIMARY KEY, root TEXT NOT NULL, member TEXT NOT NULL,
          expires INTEGER NOT NULL, scope TEXT NOT NULL, fingerprint TEXT NOT NULL,
          revoked INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX IF NOT EXISTS async_delegation_root ON async_delegations(root);
    ",
    )?;
    Ok(())
}
fn space(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS identity_roles(
            space TEXT, role TEXT, plugin TEXT, permissions TEXT,
            PRIMARY KEY(space,role,plugin));
        CREATE TABLE IF NOT EXISTS identity_members(
            space TEXT, subject TEXT, role TEXT, principal TEXT UNIQUE, epoch TEXT,
            PRIMARY KEY(space,subject));
        CREATE TABLE IF NOT EXISTS identity_bindings(
            binding TEXT PRIMARY KEY, space TEXT, subject TEXT, provider TEXT, member TEXT,
            UNIQUE(space,provider,member));
        CREATE TABLE IF NOT EXISTS identity_pending(
            challenge TEXT PRIMARY KEY, space TEXT, subject TEXT, provider TEXT, member TEXT,
            epoch TEXT, expires INTEGER, UNIQUE(space,provider,member));
        CREATE TABLE IF NOT EXISTS identity_overrides(
            space TEXT, subject TEXT, instance TEXT, permissions TEXT,
            PRIMARY KEY(space,subject,instance));
    ",
    )?;
    Ok(())
}
fn approval(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS approval_requests(
        id TEXT PRIMARY KEY, instance TEXT, principal TEXT, opkey TEXT, doc TEXT,
        UNIQUE(instance,principal,opkey));
        CREATE TABLE IF NOT EXISTS approval_owner(singleton INTEGER PRIMARY KEY, epoch TEXT);",
    )?;
    Ok(())
}
fn app(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
      CREATE TABLE IF NOT EXISTS app_invites(
        id TEXT PRIMARY KEY, digest TEXT UNIQUE, instance TEXT, subject TEXT,
        epoch TEXT, issuer TEXT, generation TEXT, expires INTEGER, UNIQUE(instance,subject));
      CREATE TABLE IF NOT EXISTS app_sessions(
        id TEXT PRIMARY KEY, credential TEXT UNIQUE, plugin TEXT, generation TEXT,
        instance TEXT, subject TEXT, binding TEXT, issuer TEXT, source TEXT, expires INTEGER);
      CREATE TRIGGER IF NOT EXISTS app_session_cleanup AFTER DELETE ON app_sessions BEGIN
        DELETE FROM credentials WHERE hash=old.credential;
        DELETE FROM identity_bindings WHERE provider='app.local' AND binding=old.binding;
      END;
    ",
    )?;
    Ok(())
}
