use super::*;
use semver::VersionReq;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::plugins) struct Migration {
    from: u32,
    #[serde(default)]
    rename: BTreeMap<String, String>,
    #[serde(default)]
    add: BTreeMap<String, Value>,
}

pub(in crate::plugins) fn validate(m: &Manifest) -> Result<()> {
    ensure(
        m.dependencies.len() <= 32
            && m.dependencies
                .iter()
                .all(|(name, req)| id(name) && name != &m.id && VersionReq::parse(req).is_ok()),
        "invalid dependency",
    )?;
    let mut versions = HashSet::new();
    ensure(
        m.migrations.len() <= 32
            && m.migrations.iter().all(|s| {
                s.from > 0
                    && s.from < m.data.version
                    && versions.insert(s.from)
                    && s.rename.iter().all(|(from, to)| id(from) && id(to))
                    && s.add.keys().all(|k| id(k))
            }),
        "invalid migration plan",
    )?;
    ensure(
        encode(&m.data.initial)?.len() <= 128 * 1024,
        "initial state exceeds quota",
    )
}

// Validate the final graph, including reverse dependencies, before commit.
pub(in crate::plugins) fn dependencies(db: &Connection, installing: Option<&str>) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT manifest FROM definitions WHERE (enabled=1 OR plugin=?) AND package IS NOT NULL",
    )?;
    let mut active = BTreeMap::new();
    for text in stmt.query_map([installing], |r| r.get::<_, String>(0))? {
        let m: Manifest = serde_json::from_str(&text?)?;
        active.insert(m.id.clone(), m);
    }
    let mut ready = HashSet::new();
    while ready.len() < active.len() {
        let before = ready.len();
        for (name, m) in &active {
            if ready.contains(name) {
                continue;
            }
            for (plugin, req) in &m.dependencies {
                let dep = active
                    .get(plugin)
                    .ok_or(Error::Invalid("missing or disabled dependency"))?;
                dep.compatible()?;
                let version = dep.version()?;
                ensure(
                    VersionReq::parse(req).is_ok_and(|r| r.matches(&version)),
                    "dependency version mismatch",
                )?;
            }
            if m.dependencies.keys().all(|d| ready.contains(d)) {
                ready.insert(name);
            }
        }
        ensure(ready.len() > before, "cyclic plugin dependencies")?;
    }
    Ok(())
}

fn transform(m: &Manifest, mut version: u32, mut state: Value) -> Result<String> {
    while version < m.data.version {
        let step = m
            .migrations
            .iter()
            .find(|s| s.from == version)
            .ok_or(Error::Invalid("data migration required"))?;
        let map = state
            .as_object_mut()
            .ok_or(Error::Invalid("invalid previous state"))?;
        ensure(
            step.rename.keys().all(|key| map.contains_key(key)),
            "migration source missing",
        )?;
        let mut next = serde_json::Map::new();
        for (k, v) in std::mem::take(map) {
            let name = step.rename.get(&k).cloned().unwrap_or(k);
            ensure(next.insert(name, v).is_none(), "migration rename collision")?;
        }
        for (k, v) in &step.add {
            ensure(
                next.insert(k.clone(), v.clone()).is_none(),
                "migration would overwrite data",
            )?;
        }
        *map = next;
        version += 1;
        ensure(
            map.len() <= 64 && encode(map)?.len() <= 128 * 1024,
            "migration exceeds quota",
        )?;
    }
    check(&m.data.fields, &state)?;
    encode(&state)
}

pub(super) fn migrate(db: &Connection, old: &Manifest, new: &Manifest) -> Result<()> {
    for (name, previous) in &old.collections {
        let current = new
            .collections
            .get(name)
            .filter(|c| c.compatible(previous))
            .ok_or(Error::Invalid("existing collection schema cannot change"))?;
        if current.changes_owner(previous) {
            let populated: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM record_rows JOIN instances USING(instance)
                 WHERE plugin=? AND collection=?)",
                params![old.id, name],
                |row| row.get(0),
            )?;
            ensure(!populated, "cannot reinterpret ownership of existing rows")?;
        }
    }
    if old.data.version == new.data.version {
        return ensure(
            old.data.fields == new.data.fields,
            "data migration required",
        );
    }
    ensure(
        old.data.version < new.data.version,
        "cannot downgrade data schema",
    )?;
    transform(new, old.data.version, old.data.initial.clone())?;
    let mut stmt =
        db.prepare("SELECT instance,state FROM instances WHERE plugin=? ORDER BY instance")?;
    let mut rows = stmt.query([&new.id])?;
    while let Some(r) = rows.next()? {
        let state: Value = serde_json::from_str(&r.get::<_, String>(1)?)?;
        check(&old.data.fields, &state)?;
        let text = transform(new, old.data.version, state)?;
        db.execute(
            "UPDATE instances SET state=?,revision=revision+1 WHERE instance=?",
            params![text, r.get::<_, String>(0)?],
        )?;
    }
    Ok(())
}

pub(super) fn grants(
    db: &Connection,
    old: &Manifest,
    new: &Manifest,
    confirm: bool,
) -> Result<bool> {
    let prev = json!(old);
    let next = json!(new);
    let expanded = old.collections.iter().any(|(name, previous)| {
        new.collections
            .get(name)
            .is_some_and(|current| current.expands(previous))
    }) || new.permissions.iter().any(|p| !old.permissions.contains(p))
        || old
            .approvals
            .iter()
            .any(|rule| !new.approvals.contains(rule))
        || new.mounts.iter().any(|m| !old.can_mount(m))
        || new.actions.iter().any(|a| {
            !old.action(&a.id).is_ok_and(|o| {
                o.permission == a.permission && !(o.mode == Mode::Read && a.mode == Mode::Write)
            })
        })
        || next["capabilities"].as_array().is_some_and(|caps| {
            caps.iter().any(|c| {
                !prev["capabilities"]
                    .as_array()
                    .is_some_and(|values| values.contains(c))
            })
        });
    ensure(
        !expanded || confirm,
        "expanded permissions require explicit confirmation",
    )?;
    let mut revoked = expanded;
    if expanded {
        revoke(db, &new.id)?;
    } else {
        // Narrowed packages keep only combinations that are still declared.
        let mut stmt = db.prepare(
            "SELECT mount,permissions FROM mounts JOIN instances USING(instance) WHERE plugin=?",
        )?;
        let mut rows = stmt.query([&new.id])?;
        let mut invalid = Vec::new();
        while let Some(r) = rows.next()? {
            let grant: Vec<String> = serde_json::from_str(&r.get::<_, String>(1)?)?;
            if !new.can_mount(&grant) {
                invalid.push(r.get::<_, String>(0)?);
            }
        }
        revoked = !invalid.is_empty();
        for mount in invalid {
            db.execute("DELETE FROM mounts WHERE mount=?", [mount])?;
        }
    }
    Ok(revoked)
}
