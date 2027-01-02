use super::*;

pub(in crate::plugins) fn backup(db: &Store, plugin: &str, reason: &str) -> Result<String> {
    let p = current(db, plugin)?.ok_or(Error::Invalid("plugin is not installed"))?;
    ensure(p.package.is_some(), "plugin is not installed")?;
    let backup = fresh();
    db.catalog()?.create_backup(database::CreateBackup {
        id: &backup,
        plugin,
        version: &p.manifest.version,
        now: now(),
        reason,
        package: (p.package).as_deref(),
        digest: &p.digest,
        publisher: (p.publisher).as_deref(),
    })?;
    db.catalog()?.backup_instances(&backup, plugin)?;
    db.catalog()?.backup_records(&backup, plugin)?;
    db.catalog()?.backup_indexes(&backup, plugin)?;
    Ok(backup)
}

pub(in crate::plugins) fn history(db: &Store, plugin: &str) -> Result<Value> {
    let p = current(db, plugin)?.ok_or(Error::Invalid("unknown plugin"))?;
    let active = p.manifest.version()?;
    let backups=db.catalog()?.backup_history(plugin)?.into_iter().map(|(id,version,at,reason,digest,publisher,instances)|json!({"backup":id,"version":version,"at":at,"reason":reason,"digest":digest,"publisher":publisher,"instances":instances,"can_rollback":semver::Version::parse(&version).is_ok_and(|v|v.cmp_precedence(&active).is_lt())})).collect::<Vec<_>>();
    Ok(
        json!({"plugin":plugin,"installed":p.package.is_some(),"digest":p.digest,
        "publisher":p.publisher,"trusted_publisher":p.trusted,"version":p.manifest.version,"backups":backups}),
    )
}

pub(super) fn load(
    db: &Store,
    plugin: &str,
    backup: Option<&str>,
    version: Option<&str>,
) -> Result<(String, Package)> {
    let (key, text, checksum): (String, String, String) = db
        .catalog()?
        .load_backup(plugin, backup, version)?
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
pub(super) fn restore(db: &Store, backup: &str, m: &Manifest) -> Result<()> {
    let mismatch: bool = db.catalog()?.different_instances(&m.id, backup)?;
    ensure(!mismatch, "instance set changed since backup")?;
    for (instance, text) in db.catalog()?.backup_states(backup)? {
        check(&m.data.fields, &serde_json::from_str(&text)?)?;
        db.catalog()?.restore_state(&text, &instance, &m.id)?;
    }
    db.catalog()?.clear_indexes(&m.id)?;
    db.catalog()?.clear_records(&m.id)?;
    db.catalog()?.restore_records(backup, &m.id)?;
    db.catalog()?.restore_indexes(backup, &m.id)?;
    Ok(())
}
