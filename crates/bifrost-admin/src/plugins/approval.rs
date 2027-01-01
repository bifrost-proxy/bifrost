//! Business approvals are separate from approvals for individual external jobs.
//! A decision never confers authority to execute the applicant's action.
use super::*;
use actions::Call;

mod execution;
pub(super) use execution::{begin, Gate, Start};

#[derive(Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Rule {
    action: String,
    permission: String,
    ttl: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) compensate: Option<String>,
}

pub(super) fn validate(m: &Manifest) -> Result<()> {
    let mut seen = std::collections::HashSet::new();
    for r in &m.approvals {
        let a = m.action(&r.action)?;
        ensure(
            a.mode == Mode::Write
                && seen.insert(&r.action)
                && m.permissions.contains(&r.permission)
                && (1..=86400).contains(&r.ttl),
            "invalid approval rule",
        )?;
        if let Some(name) = &r.compensate {
            let c = m.action(name)?;
            ensure(
                seen.insert(name)
                    && c.mode == Mode::Write
                    && c.input == a.input
                    && !m.views.iter().any(|v| v.actions.contains(name))
                    && !m.capabilities.iter().any(|cap| cap.action == *name),
                "compensation must be a distinct, internal write with matching input",
            )?;
        }
    }
    Ok(())
}

pub(super) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS approval_requests(
        id TEXT PRIMARY KEY, instance TEXT, principal TEXT, opkey TEXT, doc TEXT,
        UNIQUE(instance,principal,opkey));
        CREATE TABLE IF NOT EXISTS approval_owner(singleton INTEGER PRIMARY KEY, epoch TEXT);",
    )?;
    Ok(())
}

pub(super) fn rotate_owner(db: &Connection) -> Result<()> {
    db.execute(
        "INSERT OR REPLACE INTO approval_owner VALUES(1,?)",
        [fresh()],
    )?;
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "lowercase", deny_unknown_fields)]
pub(super) enum Command {
    Preview(Draft),
    Request(Draft),
    List {
        instance: String,
        before: Option<String>,
    },
    Approve(Selection),
    Reject(Selection),
    Cancel(Selection),
    Execute(Selection),
    Undo(Selection),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Draft {
    instance: String,
    action: String,
    input: Value,
    key: String,
    revision: Option<i64>,
    generation: Option<String>,
    digest: Option<String>,
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Selection {
    instance: String,
    id: String,
}

#[derive(Serialize, Deserialize, PartialEq, Copy, Clone)]
#[serde(rename_all = "lowercase")]
enum Status {
    Pending,
    Approved,
    Rejected,
    Cancelled,
    Expired,
    Stale,
    Executed,
    Compensated,
}
use Status::*;

#[derive(Serialize, Deserialize)]
struct Witness {
    actor: Actor,
    auth: String,
}

fn authorization(db: &Connection, actor: &Actor, instance: &str) -> Result<String> {
    let mut permissions = if actor.role == "owner" {
        vec![db
            .query_row(
                "SELECT epoch FROM approval_owner WHERE singleton=1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .unwrap_or_default()]
    } else {
        actor.allowed(db, instance)?
    };
    permissions.sort();
    Ok(access::hash(&encode(&json!([
        access::principal(db, actor, instance)?,
        permissions
    ]))?))
}
impl Witness {
    fn new(db: &Connection, actor: &Actor, instance: &str) -> Result<Self> {
        Ok(Self {
            actor: access::approval_witness(db, actor, instance)?,
            auth: authorization(db, actor, instance)?,
        })
    }
    fn valid(&self, db: &Connection, instance: &str) -> bool {
        authorization(db, &self.actor, instance).is_ok_and(|h| h == self.auth)
    }
}

#[derive(Serialize, Deserialize)]
struct Ticket {
    id: String,
    instance: String,
    action: String,
    input: Value,
    key: String,
    member: String,
    applicant: Witness,
    reviewer: Option<Witness>,
    compensator: Option<Witness>,
    generation: String,
    revision: i64,
    expires: i64,
    digest: String,
    status: Status,
    external: bool,
}

fn rule<'a>(m: &'a Manifest, action: &str) -> Result<&'a Rule> {
    m.approvals
        .iter()
        .find(|r| r.action == action)
        .ok_or(Error::Denied)
}
fn review(db: &Connection, actor: &Actor, instance: &str, r: &Rule) -> bool {
    actor.role == "owner"
        || (actor.role != "worker"
            && actor
                .allowed(db, instance)
                .is_ok_and(|p| p.contains(&r.permission)))
}
fn permitted(db: &Connection, actor: &Actor, instance: &str, m: &Manifest, name: &str) -> bool {
    m.action(name)
        .and_then(|a| actor.permits(db, instance, a))
        .is_ok()
}

pub(super) fn describe(
    db: &Connection,
    actor: &Actor,
    instance: &str,
    m: &Manifest,
) -> Result<Vec<Value>> {
    let mut visible = vec![];
    for r in &m.approvals {
        let request = permitted(db, actor, instance, m, &r.action);
        let decide = review(db, actor, instance, r);
        let undo = r
            .compensate
            .as_ref()
            .is_some_and(|c| permitted(db, actor, instance, m, c));
        if request || decide || undo {
            visible.push(json!({"action":r.action,"ttl":r.ttl,"permission":r.permission,
                "compensate":r.compensate,"can_request":request,"can_review":decide,"can_undo":undo}));
        }
    }
    Ok(visible)
}

impl Ticket {
    fn load(db: &Connection, sel: &Selection) -> Result<Self> {
        let doc: String = db
            .query_row(
                "SELECT doc FROM approval_requests WHERE instance=? AND id=?",
                params![sel.instance, sel.id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::Denied)?;
        Ok(serde_json::from_str(&doc)?)
    }
    fn save(&self, db: &Connection, actor: &Actor) -> Result<()> {
        db.execute(
            "UPDATE approval_requests SET doc=? WHERE id=?",
            params![encode(self)?, self.id],
        )?;
        audit(
            db,
            actor,
            "approval",
            &self.id,
            json!(self.status).as_str().unwrap_or("invalid"),
        )
    }
    fn current(&self, db: &Connection, epoch: &str, revision: i64) -> Status {
        if !matches!(self.status, Pending | Approved) {
            return self.status;
        }
        if now() >= self.expires {
            return Expired;
        }
        if self.generation != epoch
            || self.revision != revision
            || !self.applicant.valid(db, &self.instance)
            || self
                .reviewer
                .as_ref()
                .is_some_and(|w| !w.valid(db, &self.instance))
        {
            return Stale;
        }
        self.status
    }
    fn mine(&self, db: &Connection, actor: &Actor) -> Result<bool> {
        Ok(access::context(db, actor, &self.instance)?["member"] == self.member)
    }
    // Never expose actor records, sessions or script output to a reviewer.
    fn view(&self, db: &Connection, actor: &Actor, m: &Manifest, epoch: &str) -> Result<Value> {
        let r = rule(m, &self.action)?;
        let mine = self.mine(db, actor)?;
        let own = mine && permitted(db, actor, &self.instance, m, &self.action);
        let can_review = !mine && review(db, actor, &self.instance, r);
        let can_undo = self.status == Executed
            && !self.external
            && self.generation == epoch
            && r.compensate
                .as_ref()
                .is_some_and(|c| permitted(db, actor, &self.instance, m, c));
        if !(own || can_review || can_undo) {
            return Err(Error::Denied);
        }
        let mut v = json!({"id":self.id,"instance":self.instance,"action":self.action,
            "status":self.status,"revision":self.revision,"generation":self.generation,"expires":self.expires,
            "external":self.external,"can_review":can_review && self.status==Pending,
            "can_cancel":own && matches!(self.status,Pending|Approved),"can_execute":own && self.status==Approved,
            "can_undo":can_undo});
        if self.generation == epoch && (own || can_undo || can_review && self.status == Pending) {
            v["input"] = self.input.clone();
            v["member"] = json!(self.member);
        }
        Ok(v)
    }
}

pub(super) fn dispatch(db: &mut Connection, token: &str, cmd: Command) -> Result<(Value, bool)> {
    let actor = authenticate(db, token)?;
    let result = if actor.role == "worker" {
        Err(Error::Denied)
    } else {
        handle(db, token, cmd)
    };
    if result.is_err() {
        audit(db, &actor, "approval", "request", "denied")?;
    }
    result
}

fn handle(db: &mut Connection, token: &str, cmd: Command) -> Result<(Value, bool)> {
    use Command::*;
    let request = matches!(cmd, Request(_));
    let undo = matches!(cmd, Undo(_));
    match cmd {
        Preview(d) | Request(d) => {
            ensure(
                id(&d.action)
                    && id(&d.instance)
                    && id(&d.key)
                    && encode(&d.input)?.len() <= 32 * 1024,
                "invalid approval request",
            )?;
            let call = Call {
                instance: d.instance,
                action: d.action,
                input: d.input,
                key: Some(d.key),
                revision: d.revision,
                generation: d.generation,
            };
            actions::execute(
                db,
                jobs::Auth::Token(token),
                &call,
                &Gate::Draft {
                    request,
                    digest: d.digest,
                },
            )
        }
        Execute(s) | Undo(s) => {
            let t = Ticket::load(db, &s)?;
            let action = if undo {
                let (plugin, _, _) = access::instance(db, &s.instance)?;
                rule(&package(db, &plugin)?.manifest, &t.action)?
                    .compensate
                    .clone()
                    .ok_or(Error::Denied)?
            } else {
                t.action
            };
            let call = Call {
                instance: t.instance,
                action,
                input: t.input,
                key: Some(if undo {
                    format!("undo:{}", t.id)
                } else {
                    t.key
                }),
                generation: Some(t.generation),
                revision: (!undo).then_some(t.revision),
            };
            actions::execute(
                db,
                jobs::Auth::Token(token),
                &call,
                &Gate::Settle { selection: s, undo },
            )
        }
        _ => management(db, token, cmd),
    }
}

fn management(db: &mut Connection, token: &str, cmd: Command) -> Result<(Value, bool)> {
    use Command::*;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor = authenticate(&tx, token)?;
    let instance = match &cmd {
        List { instance, .. } => instance,
        Approve(s) | Reject(s) | Cancel(s) => &s.instance,
        _ => unreachable!(),
    };
    access::principal(&tx, &actor, instance)?;
    let (plugin, _, revision) = access::instance(&tx, instance)?;
    let m = package(&tx, &plugin)?.manifest;
    let epoch = actions::generation(&tx, &plugin)?;
    let mut changed = false;
    let result = match &cmd {
        List { before, .. } => {
            let mut stmt=tx.prepare("SELECT doc FROM approval_requests WHERE instance=?1
                AND (?2 IS NULL OR rowid < (SELECT rowid FROM approval_requests WHERE instance=?1 AND id=?2))
                ORDER BY rowid DESC")?;
            let mut rows = stmt.query(params![instance, before])?;
            let mut items = vec![];
            while let Some(row) = rows.next()? {
                let mut t: Ticket = serde_json::from_str(&row.get::<_, String>(0)?)?;
                let old = t.status;
                t.status = t.current(&tx, &epoch, revision);
                match t.view(&tx, &actor, &m, &epoch) {
                    Ok(item) => {
                        if t.status != old {
                            t.save(&tx, &actor)?;
                            changed = true;
                        }
                        items.push(item);
                        if items.len() == 50 {
                            break;
                        }
                    }
                    Err(Error::Denied) => continue,
                    Err(e) => return Err(e),
                }
            }
            json!(items)
        }
        Approve(s) | Reject(s) | Cancel(s) => {
            let mut t = Ticket::load(&tx, s)?;
            let r = rule(&m, &t.action)?;
            let mine = t.mine(&tx, &actor)?;
            let current = t.current(&tx, &epoch, revision);
            if matches!(cmd, Cancel(_)) {
                if !mine || !matches!(current, Pending | Approved) {
                    return Err(Error::Denied);
                }
                actor.permits(&tx, instance, m.action(&t.action)?)?;
                t.status = Cancelled;
            } else {
                if mine || current != Pending || !review(&tx, &actor, instance, r) {
                    return Err(Error::Denied);
                }
                t.reviewer = Some(Witness::new(&tx, &actor, instance)?);
                t.status = if matches!(cmd, Approve(_)) {
                    Approved
                } else {
                    Rejected
                };
            }
            t.save(&tx, &actor)?;
            changed = true;
            t.view(&tx, &actor, &m, &epoch)?
        }
        _ => unreachable!(),
    };
    tx.commit()?;
    Ok((result, changed))
}
