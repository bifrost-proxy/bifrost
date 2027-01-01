//! Owner-only lifecycle. Validate executable content before taking the write lock.
//! Every mutation, audit, snapshot, schema change and generation switch is atomic.
use super::*;

mod contracts;
pub(super) mod credentials;
pub mod distribution;
mod snapshots;
pub(super) use contracts::{dependencies, validate, Migration};
pub(super) use snapshots::backup;

pub(super) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch("
        CREATE TABLE IF NOT EXISTS lifecycle_recovery(singleton INTEGER PRIMARY KEY CHECK(singleton=1),hash TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS lifecycle_source(plugin TEXT PRIMARY KEY,digest TEXT NOT NULL,publisher TEXT,trusted TEXT);
    ")?;
    snapshots::schema(db)
}

fn digest(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

struct Current {
    manifest: Manifest,
    package: Option<String>,
    digest: String,
    publisher: Option<String>,
    trusted: Option<String>,
    enabled: bool,
    legacy_tombstone: bool,
}

fn current(db: &Connection, plugin: &str) -> Result<Option<Current>> {
    let mut stmt=db.prepare("SELECT d.manifest,d.package,d.enabled,s.digest,s.publisher,s.trusted FROM definitions d LEFT JOIN lifecycle_source s USING(plugin) WHERE plugin=?")?;
    let mut rows = stmt.query([plugin])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let manifest: String = row.get(0)?;
    let package: Option<String> = row.get(1)?;
    let pin: Option<String> = row.get(3)?;
    let legacy_tombstone = package.is_none() && pin.is_none();
    let checksum = pin.unwrap_or_else(|| digest(package.as_deref().unwrap_or(&manifest)));
    ensure(
        package.as_ref().is_none_or(|p| digest(p) == checksum),
        "installed package digest mismatch",
    )?;
    Ok(Some(Current {
        manifest: serde_json::from_str(&manifest)?,
        package,
        digest: checksum,
        publisher: row.get(4)?,
        trusted: row.get(5)?,
        enabled: row.get(2)?,
        legacy_tombstone,
    }))
}

fn pin(db: &Connection, plugin: &str, checksum: &str, publisher: Option<&str>) -> Result<()> {
    db.execute(
        "INSERT INTO lifecycle_source VALUES(?1,?2,?3,?3)
         ON CONFLICT(plugin) DO UPDATE SET digest=excluded.digest,publisher=excluded.publisher,
         trusted=coalesce(lifecycle_source.trusted,excluded.publisher)",
        params![plugin, checksum, publisher],
    )?;
    Ok(())
}

pub(super) fn uninstall(db: &Connection, plugin: &str) -> Result<()> {
    let old = current(db, plugin)?.ok_or(Error::Conflict)?;
    backup(db, plugin, "uninstall")?;
    pin(db, plugin, &old.digest, old.publisher.as_deref())
}

struct Update<'a> {
    package: &'a Package,
    publisher: Option<&'a str>,
    replace_digest: Option<&'a str>,
    confirm: bool,
    restore: Option<&'a str>,
    verb: &'static str,
}

fn authorize(old: &Current, change: &Update<'_>, text: &str) -> Result<()> {
    let m = &change.package.manifest;
    let order = m.version()?.cmp_precedence(&old.manifest.version()?);
    ensure(
        order.is_gt() || (old.package.is_none() && order.is_eq()),
        "version must increase",
    )?;
    if let Some(publisher) = &old.trusted {
        ensure(
            change.publisher == Some(publisher),
            "publisher change forbidden",
        )?;
    }
    let exact = old.digest == digest(text);
    if old.legacy_tombstone {
        // V1 removed all executable content. Require a reviewed reinstall of
        // the original manifest before accepting a separate upgrade.
        ensure(
            encode(&old.manifest)? == encode(m)?,
            "reinstall the original legacy manifest first",
        )?;
    } else if order.is_eq() {
        ensure(exact, "reinstall requires the original package")?;
    }
    if old.trusted.is_none() {
        // A local unsigned id is not proof of origin. Only a version bump of
        // identical content, or the exact original, can be implicit.
        let unchanged = if let Some(previous) = &old.package {
            let mut prior: Package = serde_json::from_str(previous)?;
            prior.manifest.version.clone_from(&m.version);
            encode(&prior)? == text
        } else {
            exact
        };
        ensure(
            (unchanged && change.publisher.is_none()) || change.replace_digest == Some(&old.digest),
            "review local origin and supply the current digest from history",
        )?;
    }
    Ok(())
}

fn install(db: &Connection, change: Update<'_>) -> Result<Value> {
    let m = &change.package.manifest;
    let text = encode(change.package)?;
    let checksum = digest(&text);
    let old = current(db, &m.id)?;
    let mut saved = None;
    let mut revoked = false;
    let mut enabled = true;
    let mut publisher = change.publisher;
    let origin: Option<String>;
    if let Some(old) = &old {
        if let Some(key) = change.restore {
            // Restore the snapshot's actual origin. A later publisher pin
            // still controls future updates, even across an unsigned rollback.
            origin = db.query_row(
                "SELECT publisher FROM lifecycle_backups WHERE backup=? AND plugin=?",
                params![key, m.id],
                |r| r.get(0),
            )?;
            publisher = origin.as_deref();
            ensure(
                publisher.is_none() || publisher == old.trusted.as_deref(),
                "untrusted backup publisher",
            )?;
            if change.verb == "rollback" {
                ensure(
                    m.version()?
                        .cmp_precedence(&old.manifest.version()?)
                        .is_lt(),
                    "rollback requires an earlier version",
                )?;
            }
        } else {
            authorize(old, &change, &text)?;
        }
        if old.package.is_some() {
            enabled = old.enabled;
            saved = Some(backup(db, &m.id, change.verb)?);
        }
        revoked = contracts::grants(db, &old.manifest, m, change.confirm)?;
        if let Some(key) = change.restore {
            snapshots::restore(db, key, m)?;
        } else {
            contracts::migrate(db, &old.manifest, m)?;
        }
    } else {
        ensure(
            change.replace_digest.is_none() && change.restore.is_none(),
            "no previous installation",
        )?;
    }
    db.execute("INSERT INTO definitions(plugin,manifest,package,generation,enabled,title) VALUES(?,?,?,?,?,?)
        ON CONFLICT(plugin) DO UPDATE SET manifest=excluded.manifest,package=excluded.package,
        generation=excluded.generation,enabled=excluded.enabled,title=excluded.title",
        params![m.id,encode(m)?,text,fresh(),enabled,m.title])?;
    pin(db, &m.id, &checksum, publisher)?;
    dependencies(db, Some(&m.id))?;
    Ok(
        json!({"ok":true,"version":m.version,"backup":saved,"digest":checksum,"grants_revoked":revoked}),
    )
}

pub(super) fn run(db: &mut Connection, token: &str, op: &Op) -> Result<(Value, bool)> {
    let actor = authenticate(db, token)?;
    actor.owner()?;
    let (verb, target) = match op {
        Op::Install { package, .. } => ("install", package.manifest.id.as_str()),
        Op::Release { .. } => ("release", "artifact"),
        Op::Rollback { plugin, .. } => ("rollback", plugin.as_str()),
        Op::Restore { plugin, .. } => ("restore", plugin.as_str()),
        Op::Backup { plugin } => ("backup", plugin.as_str()),
        Op::History { plugin } => {
            let tx = db.transaction()?;
            authenticate(&tx, token)?.owner()?;
            return Ok((snapshots::history(&tx, plugin)?, false));
        }
        _ => unreachable!(),
    };
    let result = execute(db, token, op, verb);
    if result.is_err() {
        audit(
            db,
            &actor,
            verb,
            if id(target) { target } else { "package" },
            "rejected",
        )?;
    }
    result
}

fn execute(db: &mut Connection, token: &str, op: &Op, verb: &'static str) -> Result<(Value, bool)> {
    let owned;
    let selected;
    let update = match op {
        Op::Backup { plugin } => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let actor = authenticate(&tx, token)?;
            actor.owner()?;
            let key = backup(&tx, plugin, "manual")?;
            audit(&tx, &actor, verb, plugin, "ok")?;
            tx.commit()?;
            return Ok((json!({"backup":key}), true));
        }
        Op::Install {
            package,
            confirm_permissions,
            replace_digest,
        } => Update {
            package,
            publisher: None,
            replace_digest: replace_digest.as_deref(),
            confirm: *confirm_permissions,
            restore: None,
            verb,
        },
        Op::Release {
            artifact,
            publisher,
            confirm_permissions,
            replace_digest,
        } => {
            owned = artifact.verify(publisher)?;
            Update {
                package: &owned,
                publisher: Some(publisher),
                replace_digest: replace_digest.as_deref(),
                confirm: *confirm_permissions,
                restore: None,
                verb,
            }
        }
        Op::Rollback {
            plugin,
            confirm_permissions,
            ..
        }
        | Op::Restore {
            plugin,
            confirm_permissions,
            ..
        } => {
            let (key, version) = match op {
                Op::Rollback { version, .. } => (None, Some(version.as_str())),
                Op::Restore { backup, .. } => (Some(backup.as_str()), None),
                _ => unreachable!(),
            };
            (selected, owned) = snapshots::load(db, plugin, key, version)?;
            Update {
                package: &owned,
                publisher: None,
                replace_digest: None,
                confirm: *confirm_permissions,
                restore: Some(&selected),
                verb,
            }
        }
        _ => unreachable!(),
    };
    if update.restore.is_none() {
        records::require_scopes(&update.package.manifest)?;
    }
    update.package.validate()?;
    let plugin = &update.package.manifest.id;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor = authenticate(&tx, token)?;
    actor.owner()?;
    let value = install(&tx, update)?;
    finish(tx, &actor, verb, plugin, value)
}
