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
            ensure(
                id(space) && id(role) && package(db, plugin)?.manifest.can_mount(permissions),
                "invalid role or permissions",
            )?;
            ensure(
                db.accounts()?.space_contains(space, plugin)?,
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
pub(super) fn leases(db: &Store, provider: &str, member: &str) -> Result<Vec<String>> {
    let ids = db
        .accounts()?
        .lease_bindings(provider, member)?
        .into_iter()
        .map(|(binding, epoch, instance)| lease_id(&binding, &epoch, &instance))
        .collect();
    Ok(ids)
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
