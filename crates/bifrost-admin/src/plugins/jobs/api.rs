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
    db: &Connection,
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
            let mut stmt=db.prepare("SELECT topic,action FROM async_subscriptions WHERE instance=? AND epoch=? ORDER BY topic")?;
            let subscriptions = stmt
                .query_map(params![i, epoch], |r| {
                    Ok(json!({"topic":r.get::<_,String>(0)?,"action":r.get::<_,String>(1)?}))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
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
            db.execute(
                "INSERT OR REPLACE INTO async_subscriptions VALUES(?,?,?,?,?)",
                params![i, topic, action, epoch, fresh()],
            )?;
            ("subscribe", topic)
        }
        Events::Unsubscribe { topic } => {
            ensure(
                db.execute(
                    "DELETE FROM async_subscriptions WHERE instance=? AND topic=?",
                    params![i, topic],
                )? == 1,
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
fn preview(db: &Connection, i: &str, subject: &str) -> Result<String> {
    let nonce = fresh();
    db.execute("DELETE FROM async_previews WHERE expires<=?", [now()])?;
    db.execute(
        "INSERT OR REPLACE INTO async_previews VALUES(?,?,?,?)",
        params![nonce, i, subject, now() + 300],
    )?;
    Ok(nonce)
}

fn confirm(db: &Connection, i: &str, subject: &str, nonce: &str) -> Result<OwnerApprovalDecision> {
    if db.execute(
        "DELETE FROM async_previews WHERE instance=? AND subject=? AND nonce=? AND expires>?",
        params![i, subject, nonce, now()],
    )? != 1
    {
        return Err(Error::Denied);
    }
    Ok(OwnerApprovalDecision::AllowOnce)
}

fn list(db: &Connection, actor: &Actor, i: &str) -> Result<Value> {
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
    let mut stmt=db.prepare("SELECT j.id,j.capability,j.status,j.created,j.due,j.attempts,j.error,d.root,d.member,d.expires,d.revoked
        FROM async_jobs j LEFT JOIN async_delegations d ON d.job=j.id WHERE j.instance=?
        ORDER BY CASE WHEN status IN ('pending','queued','running') THEN 0 ELSE 1 END,j.created DESC,j.rowid DESC LIMIT 200")?;
    let jobs = stmt
        .query_map([i], |r| {
            Ok(
                json!({"id":r.get::<_,String>(0)?,"capability":r.get::<_,String>(1)?,
        "status":r.get::<_,String>(2)?,"created":r.get::<_,i64>(3)?,"due":r.get::<_,i64>(4)?,
        "attempts":r.get::<_,i64>(5)?,"delegation":delegation::metadata(r,7)?,"error":r.get::<_,Option<String>>(6)?}),
            )
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut stmt = db.prepare(
        "SELECT id,message,created FROM async_inbox WHERE instance=? ORDER BY rowid DESC LIMIT 30",
    )?;
    let inbox = stmt
        .query_map([i], |r| {
            Ok(json!({
                "id": r.get::<_,String>(0)?,
                "message": r.get::<_,String>(1)?,
                "created": r.get::<_,i64>(2)?
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!({"capabilities":capabilities,"jobs":jobs,"inbox":inbox}))
}

pub(in crate::plugins) fn manage(
    db: &Connection,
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
                db.execute(
                    "INSERT OR REPLACE INTO async_grants VALUES(?,?,?,?,?)",
                    params![i, capability, epoch, grant_id, target_epoch],
                )?;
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
                db.execute("DELETE FROM async_previews WHERE instance=?1 AND substr(subject,1,length(?2))=?2",params![i,prefix])?;
                value = json!({"instance":i,"capability":cap,"delegate_seconds":delegate_seconds,"generation":epoch,"risk":cap.risk().as_str(),"review_each":cap.review_each(),
                    "confirm":preview(db,i,&subject)?});
                ("job.preview", capability, false)
            }
        }
        Command::Revoke { capability } => {
            delegation::configure(db, i, capability, None)?;
            db.execute("UPDATE async_delegations SET revoked=1 WHERE job IN (SELECT id FROM async_jobs WHERE instance=? AND capability=? AND status IN ('pending','queued','running'))",params![i,capability])?;
            db.execute(
                "DELETE FROM async_grants WHERE instance=? AND capability=?",
                params![i, capability],
            )?;
            db.execute("DELETE FROM async_previews WHERE instance=?", [i])?;
            db.execute(
                "UPDATE async_jobs SET status='cancelled',error='grant revoked',lease=NULL
                WHERE instance=? AND capability=? AND status IN ('pending','queued','running')",
                params![i, capability],
            )?;
            ("job.revoke", capability, true)
        }
        Command::Undelegate { job } => {
            delegation::revoke(db, i, job)?;
            ("job.undelegate", job, true)
        }
        Command::Cancel { job } => {
            ensure(db.execute("UPDATE async_jobs SET status='cancelled',lease=NULL WHERE instance=? AND id=? AND status IN ('pending','queued','running')",
                params![i,job])?==1,"job is not active")?;
            ("job.cancel", job, true)
        }
        Command::Show { job } | Command::Approve { job, .. } => {
            let (ticket,status,attempts,result,error,due)=db.query_row(
                "SELECT ticket,status,attempts,result,error,due FROM async_jobs WHERE instance=? AND id=?",
                params![i,job],
                |r|Ok((
                    r.get::<_,String>(0)?,
                    r.get::<_,String>(1)?,
                    r.get::<_,i64>(2)?,
                    r.get::<_,Option<String>>(3)?,
                    r.get::<_,Option<String>>(4)?,
                    r.get::<_,i64>(5)?,
                )),
            ).optional()?.ok_or(Error::Denied)?;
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
                db.execute("UPDATE async_jobs SET status='queued' WHERE id=?", [job])?;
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
