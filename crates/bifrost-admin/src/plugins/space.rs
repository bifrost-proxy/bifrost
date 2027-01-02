//! A role grants a declared permission set per plugin in one space.
//! A binding maps a verified provider identity to exactly one member there.
use super::*;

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

fn list(db: &Store) -> Result<Value> {
    let roles = db.accounts()?.list_roles()?;
    let members = db.accounts()?.list_members()?;
    let bindings = db.accounts()?.list_bindings()?;
    let overrides = db.accounts()?.list_overrides()?;
    Ok(json!({"roles":roles,"members":members,"bindings":bindings,"overrides":overrides}))
}

// Fail closed on previous exceptions when assigning or editing a role.
// Neither an elevated grant nor silent removal of a denial is safe.
fn reset(db: &Store, space: &str, role: &str, plugin: &str) -> Result<()> {
    db.accounts()?.deny_role_overrides(space, role, plugin)?;
    db.accounts()?.invalidate_role(&fresh(), space, role)?;
    Ok(())
}

pub(super) fn revoke(db: &Store, plugin: &str) -> Result<()> {
    db.accounts()?.invalidate_plugin(&fresh(), plugin)?;
    db.accounts()?.deny_plugin_overrides(plugin)?;
    db.accounts()?.drop_roles(plugin)?;
    Ok(())
}

pub(super) fn allow_mount(db: &Store, instance: &str, provider: &str, member: &str) -> Result<()> {
    ensure(
        !db.accounts()?
            .binding_conflicts(instance, provider, member)?,
        "identity already bound in this space",
    )
}

fn available(db: &Store, space: &str, provider: &str, member: &str) -> Result<()> {
    ensure(
        !db.accounts()?.identity_taken(space, provider, member)?,
        "unbind or unmount this identity first",
    )
}

fn apply(db: &Store, actor: &Actor, command: &Command) -> Result<Value> {
    use Command::*;
    actor.owner()?;
    let mut out = json!({"ok":true});
    db.accounts()?.expire_challenges(now())?;
    let (verb, target) = match command {
        List {} => return list(db),
        Role {
            space,
            role,
            plugin,
            permissions,
        } => {
            let m = package(db, plugin)?.manifest;
            let perms_valid = (m.kind == manifest::PluginKind::SkillPack
                && m.mounts.is_empty()
                && permissions.is_empty())
                || m.can_mount(permissions);
            ensure(
                id(space) && id(role) && perms_valid,
                "invalid role or permissions",
            )?;
            let scoped_allowed = m.effective_scope() != manifest::SkillScope::Instance
                && (m.spaces.is_empty() || m.spaces.iter().any(|s| s == space));
            ensure(
                scoped_allowed || db.accounts()?.space_contains(space, plugin)?,
                "plugin not in space",
            )?;
            db.accounts()?
                .set_role(space, role, plugin, &encode(permissions)?)?;
            reset(db, space, role, plugin)?;
            ("space.role", json!([space, role, plugin, permissions]))
        }
        Unrole {
            space,
            role,
            plugin,
        } => {
            ensure(
                db.accounts()?.drop_role(space, role, plugin)? == 1,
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
                id(subject) && db.accounts()?.has_role(space, role)?,
                "invalid subject or unknown role",
            )?;
            db.accounts()?
                .assign_role(space, subject, role, &fresh(), &fresh())?;
            db.accounts()?.deny_overrides(space, subject)?;
            ("space.assign", json!([space, subject, role]))
        }
        Remove { space, subject } => {
            ensure(
                db.accounts()?.remove_member(space, subject)? == 1,
                "unknown space member",
            )?;
            db.accounts()?.remove_bindings(space, subject)?;
            db.accounts()?.remove_challenges(space, subject)?;
            db.accounts()?.remove_overrides(space, subject)?;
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
                .accounts()?
                .membership(space, subject)?
                .ok_or(Error::Denied)?;
            let challenge = fresh();
            let expires = now() + 300;
            db.accounts()?.challenge(database::Challenge {
                id: &challenge,
                space,
                subject,
                provider,
                member,
                epoch: &epoch,
                expires,
            })?;
            out = json!({"challenge":challenge,"expires":expires,"space":space,"subject":subject,"role":role,"provider":provider,"member":member});
            ("space.bind", json!([space, subject, provider, member]))
        }
        Confirm { challenge } => {
            let (space, subject, provider, member): (String, String, String, String) = db
                .accounts()?
                .pending_binding(challenge, now())?
                .ok_or(Error::Denied)?;
            available(db, &space, &provider, &member)?;
            db.accounts()?.consume_challenge(challenge)?;
            let binding = fresh();
            db.accounts()?
                .bind_member(&binding, &space, &subject, &provider, &member)?;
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
            ensure(db.accounts()?.unbind(binding)? == 1, "unknown binding")?;
            ("space.unbind", json!([binding]))
        }
        Override {
            space,
            subject,
            instance,
            permissions,
        } => {
            let plugin: String = db
                .accounts()?
                .subject_plugin(space, subject, instance)?
                .ok_or(Error::Denied)?;
            if let Some(p) = permissions {
                ensure(
                    p.is_empty() || package(db, &plugin)?.manifest.can_mount(p),
                    "invalid permissions",
                )?;
                db.accounts()?
                    .set_override(space, subject, instance, &encode(p)?)?;
            } else {
                db.accounts()?.clear_override(space, subject, instance)?;
            }
            db.accounts()?.invalidate_member(&fresh(), space, subject)?;
            (
                "space.override",
                json!([space, subject, instance, permissions]),
            )
        }
    };
    ensure(db.accounts()?.space_capacity()?, "space catalog full")?;
    db.accounts()?.purge_space_credentials()?;
    audit(db, actor, verb, &target.to_string(), "ok")?;
    Ok(out)
}

pub(super) fn dispatch(db: &mut Store, token: &str, command: &Command) -> Result<(Value, bool)> {
    let tx = db.write()?;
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
fn lease_id(binding: &str, epoch: &str, instance: &str) -> String {
    format!("{binding}:{epoch}:{instance}")
}
fn space_lease_id(binding: &str, epoch: &str, space: &str) -> String {
    format!("space:{binding}:{epoch}:{space}")
}
pub(super) const OWNER_SKILLS_MOUNT: &str = "__owner_skills__";

fn role_grant_matches_manifest(m: &Manifest, permissions: &[String]) -> bool {
    if m.kind == manifest::PluginKind::SkillPack && m.mounts.is_empty() && permissions.is_empty() {
        return true;
    }
    m.can_mount(permissions)
}

fn binding_covered_by_actor(actor: &Actor, binding: &str, epoch: &str, space: &str) -> bool {
    if actor.role == "space" {
        return actor.has_mount(binding);
    }
    let scope_token = space_lease_id(binding, epoch, space);
    let inst_prefix = format!("{binding}:{epoch}:");
    actor
        .mounts()
        .iter()
        .any(|m| m == &scope_token || m.starts_with(&inst_prefix))
}

pub(super) fn has_active_scoped_skills(db: &Store) -> Result<bool> {
    for (_, manifest_json, _) in db.catalog()?.scoped_skill_plugins(None)? {
        let Ok(m) = serde_json::from_str::<Manifest>(&manifest_json) else {
            continue;
        };
        if m.compatible().is_ok() && m.effective_scope() != manifest::SkillScope::Instance {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn leases(db: &Store, provider: &str, member: &str) -> Result<Vec<String>> {
    let mut ids: Vec<String> = db
        .accounts()?
        .lease_bindings(provider, member)?
        .into_iter()
        .map(|(binding, epoch, instance)| lease_id(&binding, &epoch, &instance))
        .collect();

    // Also include space-scoped lease markers when at least one enabled
    // workspace/global plugin is accessible to this member's Space binding.
    let scoped = db.catalog()?.scoped_skill_plugins(None)?;
    let active_manifests: Vec<Manifest> = scoped
        .into_iter()
        .filter_map(|(_, manifest_json, _)| serde_json::from_str::<Manifest>(&manifest_json).ok())
        .filter(|m| m.compatible().is_ok() && m.effective_scope() != manifest::SkillScope::Instance)
        .collect();
    if !active_manifests.is_empty() {
        let bindings = db.accounts()?.actor_space_bindings(provider, member)?;
        for (binding, epoch, space, _) in bindings {
            let mut accessible = false;
            for m in &active_manifests {
                match m.effective_scope() {
                    manifest::SkillScope::Instance => {}
                    manifest::SkillScope::Global => {
                        if m.permissions.is_empty() {
                            accessible = true;
                            break;
                        }
                        if db
                            .accounts()?
                            .actor_plugin_role_grants(provider, member, &m.id)?
                            .iter()
                            .any(|(b, e, s, perms_json)| {
                                b == &binding
                                    && e == &epoch
                                    && s == &space
                                    && serde_json::from_str::<Vec<String>>(perms_json)
                                        .is_ok_and(|p| role_grant_matches_manifest(m, &p))
                            })
                        {
                            accessible = true;
                            break;
                        }
                    }
                    manifest::SkillScope::Workspace => {
                        let space_allowed =
                            m.spaces.is_empty() || m.spaces.iter().any(|s| s == &space);
                        if !space_allowed {
                            continue;
                        }
                        if m.permissions.is_empty() && !m.spaces.is_empty() {
                            accessible = true;
                            break;
                        }
                        if db
                            .accounts()?
                            .actor_plugin_role_grants(provider, member, &m.id)?
                            .iter()
                            .any(|(b, e, s, perms_json)| {
                                b == &binding
                                    && e == &epoch
                                    && s == &space
                                    && serde_json::from_str::<Vec<String>>(perms_json)
                                        .is_ok_and(|p| role_grant_matches_manifest(m, &p))
                            })
                        {
                            accessible = true;
                            break;
                        }
                    }
                }
            }
            if accessible {
                let marker = space_lease_id(&binding, &epoch, &space);
                if !ids.contains(&marker) {
                    ids.push(marker);
                }
            }
        }
    }
    Ok(ids)
}

/// Returns `Ok(Some(permissions))` if `actor` is authorized to discover and load
/// skills from a `workspace` or `global` scoped plugin without a business instance.
pub(super) fn scoped_plugin_permissions(
    db: &Store,
    actor: &Actor,
    m: &Manifest,
) -> Result<Option<Vec<String>>> {
    let scope = m.effective_scope();
    if scope == manifest::SkillScope::Instance {
        return Ok(None);
    }
    if actor.role == "owner" || actor.has_mount(OWNER_SKILLS_MOUNT) {
        return Ok(Some(m.permissions.clone()));
    }
    let provider = actor.provider();
    let member = actor.member();
    match scope {
        manifest::SkillScope::Instance => Ok(None),
        manifest::SkillScope::Global => {
            if m.permissions.is_empty() {
                let has_live_space = db
                    .accounts()?
                    .actor_space_bindings(provider, member)?
                    .into_iter()
                    .any(|(binding, epoch, space, _)| {
                        binding_covered_by_actor(actor, &binding, &epoch, &space)
                    });
                let has_live_mount = db
                    .accounts()?
                    .actor_direct_mounts(provider, member)?
                    .into_iter()
                    .any(|mount| {
                        actor.has_mount(&mount)
                            || actor
                                .mounts()
                                .iter()
                                .any(|id| id.starts_with(&format!("{mount}:{mount}:")))
                    });
                return Ok((has_live_space || has_live_mount).then(Vec::new));
            }
            let grants = db
                .accounts()?
                .actor_plugin_role_grants(provider, member, &m.id)?;
            for (binding, epoch, space, perms_json) in grants {
                if !binding_covered_by_actor(actor, &binding, &epoch, &space) {
                    continue;
                }
                let Ok(perms) = serde_json::from_str::<Vec<String>>(&perms_json) else {
                    continue;
                };
                if role_grant_matches_manifest(m, &perms) {
                    return Ok(Some(perms));
                }
            }
            Ok(None)
        }
        manifest::SkillScope::Workspace => {
            if m.permissions.is_empty() && !m.spaces.is_empty() {
                let in_allowed_space = db
                    .accounts()?
                    .actor_space_bindings(provider, member)?
                    .into_iter()
                    .any(|(binding, epoch, space, _)| {
                        m.spaces.iter().any(|s| s == &space)
                            && binding_covered_by_actor(actor, &binding, &epoch, &space)
                    });
                if in_allowed_space {
                    return Ok(Some(Vec::new()));
                }
            }
            let grants = db
                .accounts()?
                .actor_plugin_role_grants(provider, member, &m.id)?;
            for (binding, epoch, space, perms_json) in grants {
                if !m.spaces.is_empty() && !m.spaces.iter().any(|s| s == &space) {
                    continue;
                }
                if !binding_covered_by_actor(actor, &binding, &epoch, &space) {
                    continue;
                }
                let Ok(perms) = serde_json::from_str::<Vec<String>>(&perms_json) else {
                    continue;
                };
                if role_grant_matches_manifest(m, &perms) {
                    return Ok(Some(perms));
                }
            }
            Ok(None)
        }
    }
}
pub(super) fn grant(
    db: &Store,
    provider: &str,
    member: &str,
    instance: &str,
    ids: &[String],
) -> Result<(String, Vec<String>, String)> {
    let (binding, epoch, _, principal, grant, role_grant, manifest) = db
        .member_grant(provider, member, instance)?
        .ok_or(Error::Denied)?;
    if !ids.contains(&binding) && !ids.contains(&lease_id(&binding, &epoch, instance)) {
        return Err(Error::Denied);
    }
    // An upgrade may narrow the available combinations while retaining
    // individual permission names. Both the role and exception must still fit.
    let permissions: Vec<String> = serde_json::from_str(&grant)?;
    let role: Vec<String> = serde_json::from_str(&role_grant)?;
    let manifest: Manifest = serde_json::from_str(&manifest)?;
    if !manifest.can_mount(&role) || !manifest.can_mount(&permissions) {
        return Err(Error::Denied);
    }
    Ok((principal, permissions, lease_id(&binding, &epoch, instance)))
}
