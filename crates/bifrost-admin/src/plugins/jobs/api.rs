use super::*;
use crate::im_gateway::owner_auth::{redact_outbound_json_value, OwnerApprovalDecision};

#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
pub(in crate::plugins) enum Command {
    List {},
    Preview {
        capability: String,
        delegate_seconds: Option<i64>,
    },
    Grant {
        capability: String,
        confirm: String,
        delegate_seconds: Option<i64>,
    },
    Revoke {
        capability: String,
    },
    Show {
        job: String,
    },
    Approve {
        job: String,
        confirm: String,
    },
    Cancel {
        job: String,
    },
    Undelegate {
        job: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
pub(in crate::plugins) enum Events {
    List {},
    Subscribe { topic: String, action: String },
    Unsubscribe { topic: String },
}

pub(in crate::plugins) fn events(
    db: &Store,
    actor: &Actor,
    i: &str,
    cmd: &Events,
) -> Result<(Value, bool)> {
    actor.owner()?;
    let (m, epoch) = definition(db, i)?;
    let valid = |action: &Action| {
        action.mode == Mode::Write
            && action.input.len() == 1
            && matches!(action.input.get("event"), Some(manifest::Kind::Object))
    };
    let (verb, topic) = match cmd {
        Events::List {} => {
            let subscriptions = db.jobs()?.subscriptions(i, &epoch)?;
            let topics = m
                .capabilities
                .iter()
                .filter(|c| matches!(c.kind, Kind::Event | Kind::Schedule))
                .map(|c| c.resource.as_str())
                .chain(["job.completed"])
                .collect::<std::collections::BTreeSet<_>>();
            let actions = m
                .actions
                .iter()
                .filter(|a| valid(a))
                .map(|a| &a.id)
                .collect::<Vec<_>>();
            return Ok((
                json!({"subscriptions":subscriptions,"topics":topics,"actions":actions}),
                false,
            ));
        }
        Events::Subscribe { topic, action } => {
            ensure(
                valid(m.action(action)?)
                    && (topic == "job.completed"
                        || m.capabilities.iter().any(|c| {
                            matches!(c.kind, Kind::Event | Kind::Schedule) && c.resource == *topic
                        })),
                "invalid subscription",
            )?;
            db.jobs()?.subscribe(i, topic, action, &epoch, &fresh())?;
            ("subscribe", topic)
        }
        Events::Unsubscribe { topic } => {
            ensure(
                db.jobs()?.unsubscribe(i, topic)? == 1,
                "unknown subscription",
            )?;
            ("unsubscribe", topic)
        }
    };
    audit(db, actor, verb, &format!("{i}/{topic}"), "ok")?;
    Ok((json!({"ok":true}), true))
}

// One review per subject, bound to the exact source/target installation.
// Never send a challenge to the JS runtime, a member or a managed lease.
fn preview(db: &Store, i: &str, subject: &str) -> Result<String> {
    let nonce = fresh();
    db.jobs()?.expire_previews(now())?;
    db.jobs()?.save_preview(&nonce, i, subject, now() + 300)?;
    Ok(nonce)
}

fn confirm(db: &Store, i: &str, subject: &str, nonce: &str) -> Result<OwnerApprovalDecision> {
    if db.jobs()?.consume_preview(i, subject, nonce, now())? != 1 {
        return Err(Error::Denied);
    }
    Ok(OwnerApprovalDecision::AllowOnce)
}

fn list(db: &Store, actor: &Actor, i: &str) -> Result<Value> {
    let (m, epoch) = definition(db, i)?;
    let mut capabilities = vec![];
    for cap in m.capabilities {
        let current = grant(db, i, &epoch, &cap);
        let seconds = match &current {
            Ok((id, _)) => delegation::limit(db, id)?,
            Err(_) => None,
        };
        let granted = match current {
            Ok((_, bound)) if cap.kind == Kind::Plugin => {
                // Reinstallation or removal on the receiving side invalidates
                // an otherwise current grant, including in the owner's catalog.
                match resources::target(db, actor, i, &cap, None) {
                    Ok((_, _, _, current)) => current == bound,
                    Err(Error::Denied | Error::Invalid(_)) => false,
                    Err(e) => return Err(e),
                }
            }
            Ok(_) => true,
            Err(Error::Denied) => false,
            Err(e) => return Err(e),
        };
        capabilities
            .push(json!({"capability":cap,"granted":granted,"review_each":cap.review_each(),"delegate_seconds":seconds.filter(|_|granted)}));
    }
    let jobs = db.jobs()?.recent_jobs(i)?;
    let inbox = db.jobs()?.inbox(i)?;
    Ok(json!({"capabilities":capabilities,"jobs":jobs,"inbox":inbox}))
}

pub(in crate::plugins) fn manage(
    db: &Store,
    actor: &Actor,
    i: &str,
    cmd: &Command,
) -> Result<(Value, bool)> {
    actor.owner()?;
    let mut value = json!({"ok":true});
    let (verb, target, changed) = match cmd {
        Command::List {} => return Ok((list(db, actor, i)?, false)),
        Command::Preview {
            capability,
            delegate_seconds,
        }
        | Command::Grant {
            capability,
            delegate_seconds,
            ..
        } => {
            ensure(
                delegate_seconds.is_none_or(|s| (1..=604800).contains(&s)),
                "invalid delegation lifetime",
            )?;
            let (m, epoch) = definition(db, i)?;
            let cap = m
                .capabilities
                .iter()
                .find(|c| c.id == *capability)
                .ok_or(Error::Denied)?;
            let target_epoch = if cap.kind == Kind::Plugin {
                resources::target(db, actor, i, cap, None)?.3
            } else {
                String::new()
            };
            let subject = format!(
                "cap/{capability}/{epoch}/{target_epoch}/{}",
                delegate_seconds.unwrap_or_default()
            );
            if let Command::Grant { confirm: nonce, .. } = cmd {
                let decision = confirm(db, i, &subject, nonce)?;
                if !decision.is_allow() {
                    return Err(Error::Denied);
                }
                let grant_id = fresh();
                delegation::configure(
                    db,
                    i,
                    capability,
                    delegate_seconds.map(|s| (grant_id.as_str(), s)),
                )?;
                db.jobs()?
                    .grant_capability(i, capability, &epoch, &grant_id, &target_epoch)?;
                if let Some(seconds) = delegate_seconds {
                    audit(
                        db,
                        actor,
                        "job.delegation_limit",
                        &format!("{i}/{capability}"),
                        &seconds.to_string(),
                    )?;
                }
                ("job.grant", capability, true)
            } else {
                // A new preview replaces any earlier lifetime for this capability.
                let prefix = format!("cap/{capability}/");
                db.jobs()?.drop_previews(i, &prefix)?;
                value = json!({"instance":i,"capability":cap,"delegate_seconds":delegate_seconds,"generation":epoch,"risk":cap.risk().as_str(),"review_each":cap.review_each(),
                    "confirm":preview(db,i,&subject)?});
                ("job.preview", capability, false)
            }
        }
        Command::Revoke { capability } => {
            delegation::configure(db, i, capability, None)?;
            db.jobs()?.revoke_delegations(i, capability)?;
            db.jobs()?.revoke_capability(i, capability)?;
            db.jobs()?.clear_previews(i)?;
            db.jobs()?.cancel_grant_jobs(i, capability)?;
            ("job.revoke", capability, true)
        }
        Command::Undelegate { job } => {
            delegation::revoke(db, i, job)?;
            ("job.undelegate", job, true)
        }
        Command::Cancel { job } => {
            ensure(db.jobs()?.cancel_job(i, job)? == 1, "job is not active")?;
            ("job.cancel", job, true)
        }
        Command::Show { job } | Command::Approve { job, .. } => {
            let (ticket, status, attempts, result, error, due) =
                db.jobs()?.job_details(i, job)?.ok_or(Error::Denied)?;
            let j = Job {
                id: job.clone(),
                instance: i.into(),
                ticket: serde_json::from_str(&ticket)?,
                lease: String::new(),
                attempts,
            };
            let subject = format!("job/{job}/{}", access::hash(&ticket));
            if let Command::Approve { confirm: nonce, .. } = cmd {
                ensure(status == "pending", "job is not pending")?;
                j.authorize(db)?;
                resources::preview(&j.ticket)?;
                let decision = confirm(db, i, &subject, nonce)?;
                if decision != OwnerApprovalDecision::AllowOnce {
                    return Err(Error::Denied);
                }
                db.jobs()?.queue_job(job)?;
                ("job.approve", job, true)
            } else {
                let output = result
                    .map(|s| serde_json::from_str::<Value>(&s))
                    .transpose()?;
                value = json!({"id":job,"instance":i,"capability":j.ticket.cap,"status":status,"due":due,"attempts":attempts,
                    "error":error,"result":output,"input":j.ticket.input});
                redact_outbound_json_value(&mut value, &[]);
                value["delegation"] = delegation::inspect(db, job)?;
                if status == "pending" && j.authorize(db).is_ok() {
                    if let Ok(runs) = resources::preview(&j.ticket) {
                        value["runs_utc_ms"] = json!(runs);
                        value["confirm"] = json!(preview(db, i, &subject)?);
                    }
                }
                ("job.show", job, false)
            }
        }
    };
    audit(db, actor, verb, &format!("{i}/{target}"), "ok")?;
    Ok((value, changed))
}
