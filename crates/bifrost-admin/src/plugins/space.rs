//! A role grants a declared permission set per plugin in one space.
//! A binding maps a verified provider identity to exactly one member there.
use super::*;

pub(super) fn schema(db: &Connection) -> Result<()> {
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

#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Command {
    List {},
    Role {
        space: String,
        role: String,
        plugin: String,
        permissions: Vec<String>,
    },
    Unrole {
        space: String,
        role: String,
        plugin: String,
    },
    Assign {
        space: String,
        subject: String,
        role: String,
    },
    Remove {
        space: String,
        subject: String,
    },
    Bind {
        space: String,
        subject: String,
        provider: String,
        member: String,
    },
    Confirm {
        challenge: String,
    },
    Unbind {
        binding: String,
    },
    /// None restores inheritance, [] denies, otherwise replace with a declared grant.
    Override {
        space: String,
        subject: String,
        instance: String,
        #[serde(deserialize_with = "Deserialize::deserialize")]
        permissions: Option<Vec<String>>,
    },
}

fn list(db: &Connection) -> Result<Value> {
    let roles = rows(
        db,
        "SELECT space,role,plugin,permissions FROM identity_roles ORDER BY 1,2,3",
        |r| {
            Ok(json!({
                "space":r.get::<_,String>(0)?, "role":r.get::<_,String>(1)?, "plugin":r.get::<_,String>(2)?,
                "permissions":serde_json::from_str::<Value>(&r.get::<_,String>(3)?).unwrap_or_default()
            }))
        },
    )?;
    let members = rows(
        db,
        "SELECT space,subject,role FROM identity_members ORDER BY 1,2",
        |r| {
            Ok(json!({
                "space":r.get::<_,String>(0)?, "subject":r.get::<_,String>(1)?, "role":r.get::<_,String>(2)?
            }))
        },
    )?;
    let bindings = rows(
        db,
        "SELECT space,subject,provider,member,binding FROM identity_bindings ORDER BY 1,2,3",
        |r| {
            Ok(json!({
                "space":r.get::<_,String>(0)?, "subject":r.get::<_,String>(1)?, "provider":r.get::<_,String>(2)?,
                "member":r.get::<_,String>(3)?, "binding":r.get::<_,String>(4)?
            }))
        },
    )?;
    let overrides = rows(
        db,
        "SELECT space,subject,instance,permissions FROM identity_overrides ORDER BY 1,2,3",
        |r| {
            Ok(json!({
                "space":r.get::<_,String>(0)?, "subject":r.get::<_,String>(1)?, "instance":r.get::<_,String>(2)?,
                "permissions":serde_json::from_str::<Value>(&r.get::<_,String>(3)?).unwrap_or_default()
            }))
        },
    )?;
    Ok(json!({"roles":roles,"members":members,"bindings":bindings,"overrides":overrides}))
}

// Fail closed on previous exceptions when assigning or editing a role.
// Neither an elevated grant nor silent removal of a denial is safe.
fn reset(db: &Connection, space: &str, role: &str, plugin: &str) -> Result<()> {
    db.execute(
        "UPDATE identity_overrides SET permissions='[]' WHERE space=?1 AND subject IN
        (SELECT subject FROM identity_members WHERE space=?1 AND role=?2)
        AND instance IN (SELECT instance FROM instances WHERE plugin=?3)",
        (space, role, plugin),
    )?;
    db.execute(
        "UPDATE identity_members SET epoch=? WHERE space=? AND role=?",
        (fresh(), space, role),
    )?;
    Ok(())
}

pub(super) fn revoke(db: &Connection, plugin: &str) -> Result<()> {
    db.execute(
        "UPDATE identity_members SET epoch=? WHERE (space,role) IN
        (SELECT space,role FROM identity_roles WHERE plugin=?)",
        (fresh(), plugin),
    )?;
    db.execute("UPDATE identity_overrides SET permissions='[]' WHERE instance IN (SELECT instance FROM instances WHERE plugin=?)",[plugin])?;
    db.execute("DELETE FROM identity_roles WHERE plugin=?", [plugin])?;
    Ok(())
}

pub(super) fn allow_mount(
    db: &Connection,
    instance: &str,
    provider: &str,
    member: &str,
) -> Result<()> {
    ensure(
        !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_bindings b JOIN instances i USING(space)
        WHERE i.instance=? AND b.provider=? AND b.member=?)",
            (instance, provider, member),
            |r| r.get::<_, bool>(0),
        )?,
        "identity already bound in this space",
    )
}

fn available(db: &Connection, space: &str, provider: &str, member: &str) -> Result<()> {
    ensure(!db.query_row("SELECT EXISTS(SELECT 1 FROM identity_bindings WHERE space=?1 AND provider=?2 AND member=?3
        UNION ALL SELECT 1 FROM mounts m JOIN instances i USING(instance) WHERE i.space=?1 AND m.provider=?2 AND m.member=?3)",
        (space,provider,member),|r| r.get::<_,bool>(0))?, "unbind or unmount this identity first")
}

fn apply(db: &Connection, actor: &Actor, command: &Command) -> Result<Value> {
    use Command::*;
    actor.owner()?;
    let mut out = json!({"ok":true});
    db.execute("DELETE FROM identity_pending WHERE expires<=?", [now()])?;
    let (verb, target) = match command {
        List {} => return list(db),
        Role {
            space,
            role,
            plugin,
            permissions,
        } => {
            ensure(
                id(space) && id(role) && package(db, plugin)?.manifest.can_mount(permissions),
                "invalid role or permissions",
            )?;
            ensure(
                db.query_row(
                    "SELECT EXISTS(SELECT 1 FROM instances WHERE space=? AND plugin=?)",
                    (space, plugin),
                    |r| r.get::<_, bool>(0),
                )?,
                "plugin not in space",
            )?;
            db.execute(
                "INSERT OR REPLACE INTO identity_roles VALUES(?,?,?,?)",
                (space, role, plugin, encode(permissions)?),
            )?;
            reset(db, space, role, plugin)?;
            ("space.role", json!([space, role, plugin, permissions]))
        }
        Unrole {
            space,
            role,
            plugin,
        } => {
            ensure(
                db.execute(
                    "DELETE FROM identity_roles WHERE space=? AND role=? AND plugin=?",
                    (space, role, plugin),
                )? == 1,
                "unknown role grant",
            )?;
            reset(db, space, role, plugin)?;
            ("space.unrole", json!([space, role, plugin]))
        }
        Assign {
            space,
            subject,
            role,
        } => {
            ensure(
                id(subject)
                    && db.query_row(
                        "SELECT EXISTS(SELECT 1 FROM identity_roles WHERE space=? AND role=?)",
                        (space, role),
                        |r| r.get::<_, bool>(0),
                    )?,
                "invalid subject or unknown role",
            )?;
            db.execute("INSERT INTO identity_members VALUES(?,?,?,?,?) ON CONFLICT(space,subject) DO UPDATE SET role=excluded.role,epoch=excluded.epoch",
                (space,subject,role,fresh(),fresh()))?;
            db.execute(
                "UPDATE identity_overrides SET permissions='[]' WHERE space=? AND subject=?",
                (space, subject),
            )?;
            ("space.assign", json!([space, subject, role]))
        }
        Remove { space, subject } => {
            ensure(
                db.execute(
                    "DELETE FROM identity_members WHERE space=? AND subject=?",
                    (space, subject),
                )? == 1,
                "unknown space member",
            )?;
            db.execute(
                "DELETE FROM identity_bindings WHERE space=? AND subject=?",
                (space, subject),
            )?;
            db.execute(
                "DELETE FROM identity_pending WHERE space=? AND subject=?",
                (space, subject),
            )?;
            db.execute(
                "DELETE FROM identity_overrides WHERE space=? AND subject=?",
                (space, subject),
            )?;
            ("space.remove", json!([space, subject]))
        }
        Bind {
            space,
            subject,
            provider,
            member,
        } => {
            ensure(
                id(provider)
                    && !member.trim().is_empty()
                    && member.trim() == member
                    && member.len() <= 160
                    && !member.chars().any(char::is_control),
                "invalid provider identity",
            )?;
            available(db, space, provider, member)?;
            let (role, epoch): (String, String) = db
                .query_row(
                    "SELECT role,epoch FROM identity_members WHERE space=? AND subject=?",
                    (space, subject),
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?
                .ok_or(Error::Denied)?;
            let challenge = fresh();
            let expires = now() + 300;
            db.execute(
                "INSERT OR REPLACE INTO identity_pending VALUES(?,?,?,?,?,?,?)",
                params![challenge, space, subject, provider, member, epoch, expires],
            )?;
            out = json!({"challenge":challenge,"expires":expires,"space":space,"subject":subject,"role":role,"provider":provider,"member":member});
            ("space.bind", json!([space, subject, provider, member]))
        }
        Confirm { challenge } => {
            let (space, subject, provider, member): (String, String, String, String) = db
                .query_row(
                    "SELECT p.space,p.subject,p.provider,p.member FROM identity_pending p
                JOIN identity_members m USING(space,subject,epoch) WHERE challenge=? AND expires>?",
                    (challenge, now()),
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                )
                .optional()?
                .ok_or(Error::Denied)?;
            available(db, &space, &provider, &member)?;
            db.execute(
                "DELETE FROM identity_pending WHERE challenge=?",
                [challenge],
            )?;
            let binding = fresh();
            db.execute(
                "INSERT INTO identity_bindings VALUES(?,?,?,?,?)",
                (&binding, &space, &subject, &provider, &member),
            )?;
            let token = access::issue(
                db,
                "space",
                &provider,
                &member,
                &binding,
                std::slice::from_ref(&binding),
                i64::MAX,
            )?;
            out = json!({"binding":binding,"token":token});
            (
                "space.confirm",
                json!([space, subject, provider, member, binding]),
            )
        }
        Unbind { binding } => {
            ensure(
                db.execute("DELETE FROM identity_bindings WHERE binding=?", [binding])? == 1,
                "unknown binding",
            )?;
            ("space.unbind", json!([binding]))
        }
        Override {
            space,
            subject,
            instance,
            permissions,
        } => {
            let plugin:String=db.query_row("SELECT i.plugin FROM instances i JOIN identity_roles r USING(space,plugin)
                JOIN identity_members m USING(space,role) WHERE i.space=? AND m.subject=? AND i.instance=?",
                (space,subject,instance),|r|r.get(0)).optional()?.ok_or(Error::Denied)?;
            if let Some(p) = permissions {
                ensure(
                    p.is_empty() || package(db, &plugin)?.manifest.can_mount(p),
                    "invalid permissions",
                )?;
                db.execute(
                    "INSERT OR REPLACE INTO identity_overrides VALUES(?,?,?,?)",
                    (space, subject, instance, encode(p)?),
                )?;
            } else {
                db.execute(
                    "DELETE FROM identity_overrides WHERE space=? AND subject=? AND instance=?",
                    (space, subject, instance),
                )?;
            }
            db.execute(
                "UPDATE identity_members SET epoch=? WHERE space=? AND subject=?",
                (fresh(), space, subject),
            )?;
            (
                "space.override",
                json!([space, subject, instance, permissions]),
            )
        }
    };
    ensure(db.query_row("SELECT (SELECT COUNT(*) FROM identity_members)<=512
        AND (SELECT COUNT(*) FROM identity_pending)<=512 AND (SELECT COUNT(*) FROM identity_bindings)<=1024
        AND (SELECT COUNT(*) FROM identity_roles)<=512 AND (SELECT COUNT(*) FROM identity_overrides)<=1024",[],|r|r.get::<_,bool>(0))?,"space catalog full")?;
    db.execute("DELETE FROM credentials WHERE json_extract(actor,'$.role')='space'
        AND NOT EXISTS(SELECT 1 FROM identity_bindings WHERE binding=json_extract(actor,'$.session'))",[])?;
    audit(db, actor, verb, &target.to_string(), "ok")?;
    Ok(out)
}

pub(super) fn dispatch(
    db: &mut Connection,
    token: &str,
    command: &Command,
) -> Result<(Value, bool)> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor = authenticate(&tx, token)?;
    match apply(&tx, &actor, command) {
        Ok(out) => {
            tx.commit()?;
            Ok((out, !matches!(command, Command::List {})))
        }
        Err(e) => {
            tx.rollback()?;
            audit(db, &actor, "space", "management", "rejected")?;
            Err(e)
        }
    }
}

// Only leases containing the exact binding, membership epoch and instance
// issued by the host may inherit role grants. New instances require a new turn.
const GRANTS: &str =
    "SELECT b.binding,m.epoch,i.instance,m.principal,COALESCE(o.permissions,r.permissions),r.permissions,d.manifest
    FROM identity_bindings b JOIN identity_members m USING(space,subject)
    JOIN identity_roles r USING(space,role) JOIN instances i USING(space,plugin)
    JOIN definitions d USING(plugin)
    LEFT JOIN identity_overrides o USING(space,subject,instance)
    WHERE d.enabled=1 AND b.provider=?1 AND b.member=?2 AND COALESCE(o.permissions,r.permissions)<>'[]'";

fn lease_id(binding: &str, epoch: &str, instance: &str) -> String {
    format!("{binding}:{epoch}:{instance}")
}
pub(super) fn leases(db: &Connection, provider: &str, member: &str) -> Result<Vec<String>> {
    let mut stmt = db.prepare(GRANTS)?;
    let ids = stmt
        .query_map((provider, member), |r| {
            Ok(lease_id(
                &r.get::<_, String>(0)?,
                &r.get::<_, String>(1)?,
                &r.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(ids)
}
pub(super) fn grant(
    db: &Connection,
    provider: &str,
    member: &str,
    instance: &str,
    ids: &[String],
) -> Result<(String, Vec<String>, String)> {
    let mut stmt = db.prepare_cached(&format!("{GRANTS} AND i.instance=?3"))?;
    let mut rows = stmt.query((provider, member, instance))?;
    let row = rows.next()?.ok_or(Error::Denied)?;
    let binding: String = row.get(0)?;
    let epoch: String = row.get(1)?;
    if !ids.contains(&binding) && !ids.contains(&lease_id(&binding, &epoch, instance)) {
        return Err(Error::Denied);
    }
    // An upgrade may narrow the available combinations while retaining
    // individual permission names. Both the role and exception must still fit.
    let permissions: Vec<String> = serde_json::from_str(&row.get::<_, String>(4)?)?;
    let role: Vec<String> = serde_json::from_str(&row.get::<_, String>(5)?)?;
    let manifest: Manifest = serde_json::from_str(&row.get::<_, String>(6)?)?;
    if !manifest.can_mount(&role) || !manifest.can_mount(&permissions) {
        return Err(Error::Denied);
    }
    Ok((
        row.get(3)?,
        permissions,
        lease_id(&binding, &epoch, instance),
    ))
}
