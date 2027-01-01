pub(super) mod app;
pub(crate) mod channel;
pub(super) mod reply;
use super::*;
use manifest::Component;

pub(super) fn initialize(dir: &Path) -> Result<(String, String)> {
    let mut db = open(dir)?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch("
        CREATE TABLE IF NOT EXISTS definitions(plugin TEXT PRIMARY KEY,manifest TEXT,package TEXT,generation TEXT,enabled INTEGER,title TEXT);
        CREATE TABLE IF NOT EXISTS instances(instance TEXT PRIMARY KEY,plugin TEXT,space TEXT,state TEXT,revision INTEGER);
        CREATE TABLE IF NOT EXISTS mounts(mount TEXT PRIMARY KEY,instance TEXT,provider TEXT,member TEXT,permissions TEXT,UNIQUE(instance,provider,member));
        CREATE TABLE IF NOT EXISTS credentials(hash TEXT PRIMARY KEY,actor TEXT,expires INTEGER);
        CREATE TABLE IF NOT EXISTS receipts(instance TEXT,actor TEXT,key TEXT,fingerprint TEXT,receipt TEXT,PRIMARY KEY(instance,actor,key));
        CREATE TABLE IF NOT EXISTS audit(at INTEGER,actor TEXT,verb TEXT,target TEXT,outcome TEXT);
    ")?;
    ensure(
        !tx.query_row("SELECT EXISTS(SELECT 1 FROM credentials)", [], |r| {
            r.get::<_, bool>(0)
        })?,
        "plugin center already initialized",
    )?;
    let key = issue(&tx, "owner", "", "", "", &[], i64::MAX)?;
    let recovery = lifecycle::credentials::issue_recovery(&tx)?;
    tx.commit()?;
    Ok((key, recovery))
}

pub(crate) fn credential<T>(req: &Request<T>) -> Option<String> {
    req.headers()
        .get("x-bifrost-plugin")?
        .to_str()
        .ok()
        .filter(|s| s.len() == 64)
        .map(str::to_owned)
}
pub(super) fn hash(token: &str) -> String {
    blake3::hash(token.as_bytes()).to_hex().to_string()
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Actor {
    pub role: String,
    provider: String,
    member: String,
    session: String,
    mounts: Vec<String>,
}
impl Actor {
    pub fn name(&self) -> String {
        json!([
            self.role,
            self.provider,
            self.member,
            if matches!(self.role.as_str(), "manager" | "assistant") {
                hash(&self.session)
            } else {
                self.session.clone()
            }
        ])
        .to_string()
    }
    pub fn owner(&self) -> Result<()> {
        if self.role == "owner" {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
    pub fn allowed(&self, db: &Connection, instance: &str) -> Result<Vec<String>> {
        Ok(self.grant(db, instance)?.1)
    }
    fn grant(&self, db: &Connection, instance: &str) -> Result<(String, Vec<String>, String)> {
        let grant: Option<(String, String)> = db
            .query_row(
                "SELECT mount,permissions FROM mounts WHERE instance=? AND provider=? AND member=?",
                params![instance, self.provider, self.member],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((mount, names)) = grant.filter(|(m, _)| self.mounts.contains(m)) {
            // Retain v1 member receipt keys, even for another channel (Manager/Worker).
            return Ok((self.legacy_member(), serde_json::from_str(&names)?, mount));
        }
        space::grant(db, &self.provider, &self.member, instance, &self.mounts)
    }
    pub fn legacy_member(&self) -> String {
        json!(["member", self.provider, self.member, ""]).to_string()
    }
    pub fn read_only(&self) -> bool {
        matches!(self.role.as_str(), "worker" | "assistant")
    }
    pub fn allows(&self, permissions: &[String], action: &manifest::Action) -> bool {
        self.role == "owner"
            || ((!self.read_only() || action.mode == Mode::Read)
                && permissions.contains(&action.permission))
    }
    pub fn permits(
        &self,
        db: &Connection,
        instance: &str,
        action: &manifest::Action,
    ) -> Result<()> {
        if self.role == "owner" || self.allows(&self.allowed(db, instance)?, action) {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
}

/// Shared by the two provider identities of the same space member.
/// This internal key never crosses the sandbox boundary.
pub(super) fn principal(db: &Connection, actor: &Actor, instance: &str) -> Result<String> {
    if actor.role == "owner" {
        return Ok(actor.name());
    }
    Ok(actor.grant(db, instance)?.0)
}

/// Bind sensitive results to the authenticated subject and its effective grant.
/// Provider, session and permission order do not change a space member's rights.
pub(super) fn authorization(db: &Connection, actor: &Actor, instance: &str) -> Result<String> {
    let owner = actor.role == "owner";
    let (subject, mut permissions) = if owner {
        (actor.name(), vec![])
    } else {
        let (principal, rights, _) = actor.grant(db, instance)?;
        (principal, rights)
    };
    permissions.sort_unstable();
    Ok(hash(&encode(&(instance, subject, owner, permissions))?))
}

pub(super) fn context(db: &Connection, actor: &Actor, instance: &str) -> Result<Value> {
    let identity = principal(db, actor, instance)?;
    Ok(json!({"member":hash(&json!([instance,identity]).to_string())}))
}

pub(super) fn issue(
    db: &Connection,
    role: &str,
    provider: &str,
    member: &str,
    session: &str,
    mounts: &[String],
    expires: i64,
) -> Result<String> {
    let token = format!("{}{}", fresh(), fresh());
    let actor = Actor {
        role: role.into(),
        provider: provider.into(),
        member: member.into(),
        session: session.into(),
        mounts: mounts.into(),
    };
    db.execute("DELETE FROM credentials WHERE expires<=?", [now()])?;
    db.execute(
        "INSERT INTO credentials VALUES(?,?,?)",
        params![hash(&token), encode(&actor)?, expires],
    )?;
    Ok(token)
}
pub(super) fn authenticate(db: &Connection, token: &str) -> Result<Actor> {
    authenticate_hash(db, &hash(token))
}
pub(super) fn authenticate_hash(db: &Connection, digest: &str) -> Result<Actor> {
    let text: String = db
        .query_row(
            "SELECT actor FROM credentials WHERE hash=? AND expires>?",
            params![digest, now()],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(Error::Denied)?;
    let actor = serde_json::from_str(&text)?;
    app::recheck(db, digest, &actor)?;
    Ok(actor)
}

pub(super) fn instance(db: &Connection, name: &str) -> Result<(String, String, i64)> {
    db.query_row(
        "SELECT plugin,state,revision FROM instances WHERE instance=?",
        [name],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()?
    .ok_or(Error::Denied)
}

pub(super) fn catalog(db: &Connection, actor: &Actor) -> Result<Value> {
    let owner = actor.role == "owner";
    let mut instances = rows(
        db,
        "SELECT instance,space,i.plugin,revision,title,enabled,generation
        FROM instances i JOIN definitions d ON i.plugin=d.plugin
        WHERE package IS NOT NULL ORDER BY instance",
        |r| {
            Ok(json!({
                "id":r.get::<_,String>(0)?,"space":r.get::<_,String>(1)?,
                "plugin":r.get::<_,String>(2)?,"revision":r.get::<_,i64>(3)?,
                "title":r.get::<_,String>(4)?,"enabled":r.get::<_,bool>(5)?,
                "generation":r.get::<_,String>(6)?
            }))
        },
    )?;
    if !owner {
        instances.retain_mut(|i| {
            if i["enabled"] != true {
                return false;
            }
            let Some(permissions) = i["id"].as_str().and_then(|id| actor.allowed(db, id).ok())
            else {
                return false;
            };
            // Invalidate the open view (including loaded skill text) on a downgrade.
            i["accessVersion"] = json!(hash(&json!(permissions).to_string()));
            true
        });
    }
    let mut catalog = json!({"role":actor.role,"instances":instances});
    if owner {
        catalog["plugins"] = json!(rows(
            db,
            "SELECT plugin,title,manifest,enabled FROM definitions
             WHERE package IS NOT NULL ORDER BY plugin",
            |r| {
                let text: String = r.get(2)?;
                let m: Value = serde_json::from_str(&text).unwrap_or_default();
                Ok(json!({
                    "id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,
                    "version":m["version"],"permissions":m["permissions"],
                    "mounts":m["mounts"],"enabled":r.get::<_,bool>(3)?
                }))
            }
        )?);
        catalog["mounts"] = json!(rows(
            db,
            "SELECT mount,instance,provider,member,permissions FROM mounts ORDER BY instance",
            |r| Ok(json!({
                "id":r.get::<_,String>(0)?,"instance":r.get::<_,String>(1)?,
                "provider":r.get::<_,String>(2)?,"member":r.get::<_,String>(3)?,
                "permissions":serde_json::from_str::<Value>(&r.get::<_,String>(4)?).unwrap_or_default()
            }))
        )?);
    }
    Ok(catalog)
}
pub(super) fn describe(db: &Connection, actor: &Actor, instance_id: &str) -> Result<Value> {
    if actor.role != "owner" {
        actor.allowed(db, instance_id)?;
    }
    let (plugin, _, revision) = instance(db, instance_id)?;
    let p = package(db, &plugin)?;
    let mut m = p.manifest;
    let approvals = approval::describe(db, actor, instance_id, &m)?;
    m.actions.retain(|a| {
        !m.approvals
            .iter()
            .any(|r| r.compensate.as_deref() == Some(&a.id))
    });
    if actor.role != "owner" {
        m.actions
            .retain(|a| actor.permits(db, instance_id, a).is_ok());
        let allowed = |s: &String| m.actions.iter().any(|a| &a.id == s);
        m.views.retain(|v| allowed(&v.query));
        for v in &mut m.views {
            v.actions.retain(allowed);
            v.components
                .retain(|c| !matches!(c,Component::Form{action,..} if !allowed(action)));
        }
    }
    let record_access = records::describe(db, actor, instance_id, &m)?;
    let react = if m.views.iter().any(|v| v.kind == manifest::ViewKind::React)
        && !matches!(actor.role.as_str(), "worker" | "manager" | "assistant")
    {
        p.react
    } else {
        String::new()
    };
    Ok(
        json!({"id":plugin,"title":m.title,"version":m.version,"member":context(db,actor,instance_id)?["member"],"actions":m.actions,"approvals":approvals,"views":m.views,"react":react,"revision":revision,"record_access":record_access}),
    )
}

// The only automatic grants originate in a verified inbound private turn.
// Never persist an unredacted secret on ManagerTask or in a prompt.
pub(crate) struct Lease {
    dir: std::path::PathBuf,
    token: String,
}
impl Lease {
    pub(crate) fn attach(
        &self,
        env: &mut std::collections::BTreeMap<String, String>,
        port: Option<u16>,
    ) {
        env.insert("BIFROST_PLUGIN_AGENT_TOKEN".into(), self.token.clone());
        if let Some(port) = port {
            env.insert("BIFROST_PLUGIN_PORT".into(), port.to_string());
        }
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        if let Ok(db) = open(&self.dir) {
            let _ = db.execute("DELETE FROM credentials WHERE hash=?", [hash(&self.token)]);
        }
    }
}
pub(crate) fn manager_lease(
    dir: &Path,
    provider: &str,
    member: &str,
    session: &str,
) -> Option<Lease> {
    turn_lease(dir, provider, member, session, "manager")
}
pub(crate) fn assistant_lease(
    dir: &Path,
    provider: &str,
    member: &str,
    session: &str,
) -> Option<Lease> {
    turn_lease(dir, provider, member, session, "assistant")
}
fn turn_lease(
    dir: &Path,
    provider: &str,
    member: &str,
    session: &str,
    role: &str,
) -> Option<Lease> {
    if !dir.join("plugins.sqlite3").is_file() {
        return None;
    }
    let db = open(dir).ok()?;
    let mut stmt = db
        .prepare("SELECT mount FROM mounts WHERE provider=? AND member=?")
        .ok()?;
    let mut mounts = stmt
        .query_map([provider, member], |r| r.get::<_, String>(0))
        .ok()?
        .collect::<rusqlite::Result<Vec<_>>>()
        .ok()?;
    mounts.extend(space::leases(&db, provider, member).ok()?);
    if mounts.is_empty() {
        return None;
    }
    let token = issue(&db, role, provider, member, session, &mounts, now() + 900).ok()?;
    Some(Lease {
        dir: dir.to_owned(),
        token,
    })
}
pub(crate) fn worker_lease(
    dir: &Path,
    parent: &str,
    provider: &str,
    session: &str,
    task: &str,
) -> Option<Lease> {
    let db = open(dir).ok()?;
    let actor = authenticate(&db, parent).ok()?;
    if !matches!(actor.role.as_str(), "manager" | "assistant")
        || actor.provider != provider
        || actor.session != session
    {
        return None;
    }
    let expiry: i64 = db
        .query_row(
            "SELECT expires FROM credentials WHERE hash=?",
            [hash(parent)],
            |r| r.get(0),
        )
        .ok()?;
    let token = issue(
        &db,
        "worker",
        provider,
        &actor.member,
        task,
        &actor.mounts,
        expiry,
    )
    .ok()?;
    Some(Lease {
        dir: dir.to_owned(),
        token,
    })
}

// Pin the exact provider binding when recording an applicant or reviewer.
// Session identifiers and tokens are never needed to recheck a decision.
pub(super) fn approval_witness(db: &Connection, actor: &Actor, instance: &str) -> Result<Actor> {
    let mounts = match actor.role.as_str() {
        "owner" => vec![],
        "member" | "manager" | "space" => vec![actor.grant(db, instance)?.2],
        _ => return Err(Error::Denied),
    };
    Ok(Actor {
        role: actor.role.clone(),
        provider: actor.provider.clone(),
        member: actor.member.clone(),
        session: String::new(),
        mounts,
    })
}

// A frozen identity is an internal authorization precondition, never an API
// credential. Retain only the exact installation's lease, even when the
// original Manager could access many instances, and no private session key.
#[derive(Serialize, Deserialize)]
pub(super) struct FrozenActor {
    actor: Actor,
    instance: String,
    principal: String,
    permissions: Vec<String>,
}

pub(super) fn freeze(db: &Connection, actor: &Actor, instance: &str) -> Result<FrozenActor> {
    if !matches!(actor.role.as_str(), "manager" | "member" | "space") {
        return Err(Error::Denied);
    }
    let (principal, permissions, lease) = actor.grant(db, instance)?;
    let actor = Actor {
        role: actor.role.clone(),
        provider: actor.provider.clone(),
        member: actor.member.clone(),
        session: hash(&actor.session),
        mounts: vec![lease],
    };
    Ok(FrozenActor {
        actor,
        instance: instance.to_owned(),
        principal,
        permissions,
    })
}

impl FrozenActor {
    pub(super) fn resolve(&self, db: &Connection, instance: &str) -> Result<Actor> {
        if self.instance != instance
            || !matches!(self.actor.role.as_str(), "manager" | "member" | "space")
        {
            return Err(Error::Denied);
        }
        let (principal, permissions, lease) = self.actor.grant(db, instance)?;
        if principal != self.principal
            || permissions != self.permissions
            || self.actor.mounts != [lease]
        {
            return Err(Error::Denied);
        }
        Ok(self.actor.clone())
    }
}

impl Actor {
    pub(super) fn include_target(&mut self, target: Self) -> Result<()> {
        if self.name() != target.name() || self.role != "manager" {
            return Err(Error::Denied);
        }
        self.mounts.extend(target.mounts);
        Ok(())
    }
}
