pub(super) mod app;
pub(crate) mod channel;
pub(super) mod reply;
use super::*;
use manifest::Component;

pub(super) fn initialize(dir: &Path) -> Result<(String, String)> {
    let mut db = open(dir)?;
    let tx = db.write()?;
    ensure(
        !tx.accounts()?.initialized()?,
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
    pub fn allowed(&self, db: &Store, instance: &str) -> Result<Vec<String>> {
        Ok(self.grant(db, instance)?.1)
    }
    pub fn space_role(&self, db: &Store, instance: &str) -> Result<Option<String>> {
        if self.role == "owner" {
            return Ok(None);
        }
        db.member_role(&self.provider, &self.member, instance)
    }
    fn grant(&self, db: &Store, instance: &str) -> Result<(String, Vec<String>, String)> {
        space::grant(db, &self.provider, &self.member, instance, &self.mounts)
    }
    pub fn provider(&self) -> &str {
        &self.provider
    }
    pub fn member(&self) -> &str {
        &self.member
    }
    pub fn session(&self) -> &str {
        &self.session
    }
    pub fn mounts(&self) -> &[String] {
        &self.mounts
    }
    pub fn has_mount(&self, key: &str) -> bool {
        self.mounts.iter().any(|m| m == key)
    }
    pub fn is_agent_lease(&self) -> bool {
        matches!(self.role.as_str(), "worker" | "assistant")
    }
    pub fn has_permission(&self, permissions: &[String], action: &manifest::Action) -> bool {
        self.role == "owner" || permissions.contains(&action.permission)
    }
    pub fn allows(
        &self,
        permissions: &[String],
        manifest: &Manifest,
        action: &manifest::Action,
    ) -> bool {
        if !self.has_permission(permissions, action) {
            return false;
        }
        if action.mode == Mode::Read {
            return true;
        }
        match manifest.effective_write_policy(action) {
            Some(manifest::WritePolicy::Auto) => true,
            Some(manifest::WritePolicy::Confirm) => !self.is_agent_lease(),
            Some(manifest::WritePolicy::Approval) | None => false,
        }
    }
    pub fn permits_with_gate(
        &self,
        db: &Store,
        instance: &str,
        manifest: &Manifest,
        action: &manifest::Action,
        gate: &approval::Gate,
    ) -> Result<()> {
        let permissions = if self.role == "owner" {
            Vec::new()
        } else {
            self.allowed(db, instance)?
        };
        let ok = match gate {
            approval::Gate::Direct => self.allows(&permissions, manifest, action),
            approval::Gate::Draft { .. } => self.has_permission(&permissions, action),
            approval::Gate::Settle { .. } => {
                !self.is_agent_lease() && self.has_permission(&permissions, action)
            }
        };
        if ok {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
    pub fn permits_member_action(
        &self,
        db: &Store,
        instance: &str,
        action: &manifest::Action,
    ) -> Result<()> {
        if self.role == "owner" {
            return Ok(());
        }
        let permissions = self.allowed(db, instance)?;
        if !self.is_agent_lease() && self.has_permission(&permissions, action) {
            Ok(())
        } else {
            Err(Error::Denied)
        }
    }
}

/// Shared by the two provider identities of the same space member.
/// This internal key never crosses the sandbox boundary.
pub(super) fn principal(db: &Store, actor: &Actor, instance: &str) -> Result<String> {
    if actor.role == "owner" {
        return Ok(actor.name());
    }
    Ok(actor.grant(db, instance)?.0)
}

/// Bind sensitive results to the authenticated subject, its effective grant,
/// and its effective Space role (used by role-scoped row policies).
/// Provider, session and permission order do not change a space member's rights.
pub(super) fn authorization(db: &Store, actor: &Actor, instance: &str) -> Result<String> {
    let owner = actor.role == "owner";
    let (subject, mut permissions, space_role) = if owner {
        (actor.name(), vec![], None)
    } else {
        let (principal, rights, _) = actor.grant(db, instance)?;
        let role = actor.space_role(db, instance)?;
        (principal, rights, role)
    };
    permissions.sort_unstable();
    Ok(hash(&encode(&(
        instance,
        subject,
        owner,
        permissions,
        space_role,
    ))?))
}

pub(super) fn context(db: &Store, actor: &Actor, instance: &str) -> Result<Value> {
    let identity = principal(db, actor, instance)?;
    Ok(json!({"member":hash(&json!([instance,identity]).to_string())}))
}

pub(super) fn issue(
    db: &Store,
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
    db.accounts()?.expire_credentials(now())?;
    db.accounts()?
        .issue_credential(&hash(&token), &encode(&actor)?, expires)?;
    Ok(token)
}
pub(super) fn authenticate(db: &Store, token: &str) -> Result<Actor> {
    authenticate_hash(db, &hash(token))
}
pub(super) fn authenticate_hash(db: &Store, digest: &str) -> Result<Actor> {
    let text: String = db.credential(digest, now())?.ok_or(Error::Denied)?;
    let actor = serde_json::from_str(&text)?;
    app::recheck(db, digest, &actor)?;
    Ok(actor)
}

pub(super) fn instance(db: &Store, name: &str) -> Result<(String, String, i64)> {
    db.instance(name)?.ok_or(Error::Denied)
}

pub(super) fn catalog(db: &Store, actor: &Actor) -> Result<Value> {
    let owner = actor.role == "owner";
    let mut instances = db.accounts()?.catalog_instances()?;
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
        catalog["plugins"] = json!(db.accounts()?.catalog_plugins()?);
        catalog["mounts"] = json!(db.accounts()?.catalog_mounts()?);
    }
    Ok(catalog)
}
pub(super) fn describe(db: &Store, actor: &Actor, instance_id: &str) -> Result<Value> {
    let permissions = if actor.role != "owner" {
        actor.allowed(db, instance_id)?
    } else {
        Vec::new()
    };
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
        m.actions.retain(|a| actor.has_permission(&permissions, a));
        let allowed = |s: &String| m.actions.iter().any(|a| &a.id == s);
        m.views.retain(|v| allowed(&v.query));
        for v in &mut m.views {
            v.actions.retain(allowed);
            v.components
                .retain(|c| !matches!(c,Component::Form{action,..} if !allowed(action)));
        }
    }
    let actions: Vec<Value> = m
        .actions
        .iter()
        .map(|a| {
            let mut item = json!(a);
            let effective = m.effective_write_policy(a);
            let mode = match (a.mode, effective) {
                (Mode::Read, _) => "read",
                (Mode::Write, Some(manifest::WritePolicy::Auto)) => "auto",
                (Mode::Write, Some(manifest::WritePolicy::Confirm)) => "confirm",
                (Mode::Write, Some(manifest::WritePolicy::Approval)) => "approval",
                (Mode::Write, None) => "confirm",
            };
            if let Some(policy) = effective {
                item["write_policy"] = json!(policy);
            }
            item["execution_mode"] = json!(mode);
            item["executable"] = json!(actor.allows(&permissions, &m, a));
            item
        })
        .collect();
    let record_access = records::describe(db, actor, instance_id, &m)?;
    let react = if m.views.iter().any(|v| v.kind == manifest::ViewKind::React)
        && !matches!(actor.role.as_str(), "worker" | "manager" | "assistant")
    {
        p.react
    } else {
        String::new()
    };
    Ok(
        json!({"id":plugin,"title":m.title,"version":m.version,"member":context(db,actor,instance_id)?["member"],"actions":actions,"approvals":approvals,"views":m.views,"react":react,"revision":revision,"record_access":record_access}),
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

    #[cfg(test)]
    pub(crate) fn lease_hash(&self) -> String {
        hash(&self.token)
    }

    pub(crate) fn skills_catalog_prompt(&self) -> Option<String> {
        skills::catalog_prompt_for_lease(&self.dir, &self.token)
    }

    pub(crate) fn materialize_skills(&self) -> Option<skills::MaterializedSkills> {
        skills::materialize_for_lease(&self.dir, &self.token)
    }

    pub(crate) fn render_proposal(
        self,
        provider: &str,
        member: &str,
        session: &str,
        proposal_id: &str,
        issue_text_code: bool,
    ) -> Option<proposal::ProposalPrompt> {
        proposal::render_for_lease(
            &self.dir,
            &self.token,
            provider,
            member,
            session,
            proposal_id,
            issue_text_code,
        )
    }

    pub(crate) fn data_dir(&self) -> &Path {
        &self.dir
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        let digest = hash(&self.token);
        if let Ok(db) = open(&self.dir) {
            let _ = db.accounts().and_then(|a| a.revoke_credential(&digest));
        }
        skills::cleanup_lease_dir(&self.dir, &digest);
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
/// Issue a read-only skill-pack assistant lease for a verified IM Owner when
/// no instance bindings exist yet, only enabled `workspace`/`global` scoped
/// plugins/skill packs. Grants zero access to business instance actions.
pub(crate) fn owner_assistant_lease(
    dir: &Path,
    provider: &str,
    member: &str,
    session: &str,
) -> Option<Lease> {
    if !database::present(dir).ok()? {
        return None;
    }
    let db = open(dir).ok()?;
    if !space::has_active_scoped_skills(&db).ok()? {
        return None;
    }
    let mounts = vec![space::OWNER_SKILLS_MOUNT.to_owned()];
    let token = issue(
        &db,
        "assistant",
        provider,
        member,
        session,
        &mounts,
        now() + 900,
    )
    .ok()?;
    Some(Lease {
        dir: dir.to_owned(),
        token,
    })
}
fn turn_lease(
    dir: &Path,
    provider: &str,
    member: &str,
    session: &str,
    role: &str,
) -> Option<Lease> {
    if !database::present(dir).ok()? {
        return None;
    }
    let db = open(dir).ok()?;
    let mounts = space::leases(&db, provider, member).ok()?;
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
    let expiry: i64 = db.accounts().ok()?.credential_expiry(&hash(parent)).ok()?;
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
pub(super) fn approval_witness(db: &Store, actor: &Actor, instance: &str) -> Result<Actor> {
    let mounts = match actor.role.as_str() {
        "owner" => vec![],
        "member" | "manager" | "space" | "assistant" | "worker" => {
            vec![actor.grant(db, instance)?.2]
        }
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

pub(super) fn freeze(db: &Store, actor: &Actor, instance: &str) -> Result<FrozenActor> {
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
    pub(super) fn resolve(&self, db: &Store, instance: &str) -> Result<Actor> {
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
