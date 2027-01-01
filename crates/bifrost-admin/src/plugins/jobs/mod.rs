//! An action can propose work, but only the host can authorize, schedule or deliver it.
use super::*;
use crate::im_gateway::owner_auth::RiskTier;
use manifest::Action;
use std::collections::HashSet;

mod api;
mod delegation;
use delegation::Delegation;
mod resources;
mod worker;
pub(super) use api::{events, manage, Command, Events};
pub use worker::start_worker;

// Only the flattened command consumes additional fields. The per-command
// deny_unknown_fields check rejects stray actor, role and approval fields.
#[derive(Debug, Deserialize)]
pub(super) struct Management<T> {
    pub instance: String,
    #[serde(flatten)]
    pub command: T,
}

pub(super) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
      CREATE TABLE IF NOT EXISTS async_grants(
        instance TEXT, capability TEXT, epoch TEXT, grant_id TEXT, target_epoch TEXT,
        PRIMARY KEY(instance, capability));
      CREATE TABLE IF NOT EXISTS async_subscriptions(
        instance TEXT, topic TEXT, action TEXT, epoch TEXT, subscription TEXT,
        PRIMARY KEY(instance,topic));
      CREATE TABLE IF NOT EXISTS async_previews(
        nonce TEXT PRIMARY KEY, instance TEXT, subject TEXT, expires INTEGER,
        UNIQUE(instance,subject));
      CREATE TABLE IF NOT EXISTS async_jobs(
        id TEXT PRIMARY KEY, instance TEXT NOT NULL, capability TEXT, ticket TEXT NOT NULL,
        created INTEGER, status TEXT, due INTEGER, ready INTEGER, attempts INTEGER DEFAULT 0,
        lease TEXT, result TEXT, error TEXT);
      CREATE INDEX IF NOT EXISTS async_jobs_due ON async_jobs(status,ready);
      CREATE INDEX IF NOT EXISTS async_jobs_history ON async_jobs(instance,created);
      CREATE INDEX IF NOT EXISTS async_jobs_active ON async_jobs(instance,status);
      CREATE TABLE IF NOT EXISTS async_files(
        instance TEXT, path TEXT, content TEXT, PRIMARY KEY(instance,path));
      CREATE TABLE IF NOT EXISTS async_inbox(
        id TEXT PRIMARY KEY, instance TEXT, message TEXT, created INTEGER);
    ",
    )?;
    delegation::schema(db)
}

#[derive(Debug, Deserialize, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Event,
    Http,
    Storage,
    Ai,
    Tool,
    Schedule,
    Notify,
    Plugin,
}

#[derive(Debug, Deserialize, Serialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Capability {
    id: String,
    kind: Kind,
    pub(super) action: String,
    resource: String,
}
impl Capability {
    fn risk(&self) -> RiskTier {
        match self.kind {
            Kind::Http | Kind::Ai | Kind::Plugin | Kind::Schedule | Kind::Notify => {
                RiskTier::CriticalSensitive
            }
            Kind::Tool => RiskTier::PublicRead,
            _ => RiskTier::Write,
        }
    }
    fn review_each(&self) -> bool {
        self.risk().requires_approval() && !self.risk().allows_persistent_grant()
    }
}

pub(super) fn validate(m: &Manifest) -> Result<()> {
    let mut names = HashSet::new();
    let mut topics = HashSet::new();
    ensure(m.capabilities.len() <= 32, "too many capabilities")?;
    for cap in &m.capabilities {
        ensure(
            id(&cap.id)
                && names.insert(&cap.id)
                && m.action(&cap.action)?.mode == Mode::Write
                && (cap.kind != Kind::Event || topics.insert((&cap.action, &cap.resource))),
            "invalid capability declaration",
        )?;
        resources::validate(cap)?;
    }
    Ok(())
}

fn definition(db: &Connection, instance: &str) -> Result<(Manifest, String)> {
    let (plugin, _, _) = access::instance(db, instance)?;
    Ok((
        package(db, &plugin)?.manifest,
        actions::generation(db, &plugin)?,
    ))
}

#[derive(Serialize, Deserialize, Clone)]
struct Route {
    topic: String,
    action: String,
    subscription: String,
}

fn subscription(
    db: &Connection,
    instance: &str,
    epoch: &str,
    topic: &str,
) -> Result<Option<Route>> {
    Ok(db.query_row("SELECT action,subscription FROM async_subscriptions WHERE instance=? AND epoch=? AND topic=?",
        params![instance,epoch,topic],|r|Ok(Route{topic:topic.into(),action:r.get(0)?,subscription:r.get(1)?})).optional()?)
}

#[derive(Serialize, Deserialize, Clone)]
struct Ticket {
    digest: String,
    epoch: String,
    grant: String,
    target_epoch: String,
    cap: Capability,
    input: Value,
    route: Option<Route>,
    completed: Option<Route>,
    trace: Vec<(String, String)>,
}

pub(super) struct Job {
    pub(super) id: String,
    instance: String,
    ticket: Ticket,
    lease: String,
    attempts: i64,
}

#[derive(Clone, Copy)]
pub(super) enum Auth<'a> {
    Token(&'a str),
    Job(&'a Job),
}

impl Auth<'_> {
    pub(super) fn check(self, db: &Connection) -> Result<Actor> {
        match self {
            Self::Token(t) => authenticate(db, t),
            Self::Job(j) => {
                if !j.live(db)? {
                    return Err(Error::Denied);
                }
                j.authorize(db)
            }
        }
    }

    pub(super) fn event(self) -> Option<Value> {
        match self {
            Self::Job(j) => j
                .ticket
                .route
                .as_ref()
                .map(|route| json!({"topic":route.topic,"id":j.id,"instance":j.instance})),
            _ => None,
        }
    }

    pub(super) fn complete(self, db: &Connection, output: &Value) -> Result<()> {
        if let Self::Job(j) = self {
            j.finish(db, output)?;
        }
        Ok(())
    }
}

fn grant(
    db: &Connection,
    instance: &str,
    epoch: &str,
    cap: &Capability,
) -> Result<(String, String)> {
    db.query_row("SELECT grant_id,target_epoch FROM async_grants WHERE instance=? AND capability=? AND epoch=?",
        params![instance,cap.id,epoch], |r|Ok((r.get(0)?,r.get(1)?))).optional()?.ok_or(Error::Denied)
}

impl Job {
    fn live(&self, db: &Connection) -> Result<bool> {
        Ok(db.query_row(
            "SELECT EXISTS(SELECT 1 FROM async_jobs WHERE id=? AND status='running' AND lease=? AND ready>?)",
            params![self.id, self.lease, now()],
            |r| r.get(0),
        )?)
    }

    fn authorize(&self, db: &Connection) -> Result<Actor> {
        let t = &self.ticket;
        let actor = if t.digest.is_empty() {
            Delegation::load(db, self)?.resolve(db, self)?
        } else {
            if db
                .prepare_cached("SELECT 1 FROM async_delegations WHERE job=?")?
                .exists([&self.id])?
            {
                return Err(Error::Denied);
            }
            access::authenticate_hash(db, &t.digest)?
        };
        let (m, epoch) = definition(db, &self.instance)?;
        if epoch != t.epoch
            || !m.capabilities.contains(&t.cap)
            || grant(db, &self.instance, &epoch, &t.cap)?.0 != t.grant
        {
            return Err(Error::Denied);
        }
        actor.permits(db, &self.instance, m.action(&t.cap.action)?)?;
        if let Some(route) = &t.route {
            if subscription(db, &self.instance, &epoch, &route.topic)?
                .is_none_or(|current| current.subscription != route.subscription)
            {
                return Err(Error::Denied);
            }
            actor.permits(db, &self.instance, m.action(&route.action)?)?;
        }
        if t.cap.kind == Kind::Plugin {
            let (_, _, _, target_epoch) = resources::target(
                db,
                &actor,
                &self.instance,
                &t.cap,
                t.route.is_none().then_some(&t.input),
            )?;
            if t.target_epoch != target_epoch {
                return Err(Error::Denied);
            }
        }
        Ok(actor)
    }

    fn finish(&self, db: &Connection, output: &Value) -> Result<()> {
        let actor = Auth::Job(self).check(db)?;
        let result = encode(output)?;
        ensure(result.len() <= 16 * 1024, "job result too large")?;
        db.execute(
            "UPDATE async_jobs SET status='succeeded',result=?,error=NULL,lease=NULL WHERE id=?",
            params![result, self.id],
        )?;
        audit(db, &actor, "job.succeeded", &self.id, "ok")?;
        // Publish the result in the same transaction as the effect. Never deliver
        // a historical result to a later subscriber or a replacement subscription.
        if let Some(route) = &self.ticket.completed {
            if subscription(db, &self.instance, &self.ticket.epoch, &route.topic)?
                .is_some_and(|current| current.subscription == route.subscription)
            {
                let mut t = self.ticket.clone();
                t.completed = None;
                t.route = Some(route.clone());
                t.input = json!({"job":self.id,"capability":t.cap.id,"result":output});
                let child = insert(db, &self.instance, &actor, &t, "queued", now())?;
                if t.digest.is_empty() {
                    // Rebind the exact result and route, keeping the original
                    // deadline, authorization and shared revocation root.
                    Delegation::load(db, self)?.bind(db, &actor, &child, &self.instance, &t)?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    capability: Option<String>,
    topic: Option<String>,
    input: Value,
}

fn insert(
    db: &Connection,
    instance: &str,
    actor: &Actor,
    t: &Ticket,
    status: &str,
    due: i64,
) -> Result<String> {
    let job = fresh();
    let ticket = encode(t)?;
    // A completion event wraps a plugin result in another JSON object.
    // Reject over-nested data here, before it can block the head of the queue.
    serde_json::from_str::<Ticket>(&ticket)?;
    db.execute(
        "INSERT INTO async_jobs(id,instance,capability,ticket,created,status,due,ready) VALUES(?,?,?,?,?,?,?,?)",
        params![job,instance,t.cap.id,ticket,now(),status,due,due],
    )?;
    audit(db, actor, "job.enqueue", &job, status)?;
    Ok(job)
}

pub(super) fn enqueue(
    db: &Connection,
    auth: Auth<'_>,
    instance: &str,
    epoch: &str,
    action: &Action,
    m: &Manifest,
    proposals: &Value,
) -> Result<Vec<String>> {
    let proposals = proposals
        .as_array()
        .ok_or(Error::Invalid("invalid proposals"))?;
    if proposals.is_empty() {
        return Ok(vec![]);
    }
    ensure(proposals.len() <= 8, "too many proposals")?;
    let actor = auth.check(db)?;
    let (digest, trace) = match auth {
        Auth::Token(t) => (access::hash(t), vec![]),
        // Delegated callbacks are not a general identity for new proposals.
        Auth::Job(j) if j.ticket.digest.is_empty() => return Err(Error::Denied),
        Auth::Job(j) => (j.ticket.digest.clone(), j.ticket.trace.clone()),
    };
    let mut ids = vec![];
    for proposal in proposals {
        let proposal: Proposal = serde_json::from_value(proposal.clone())?;
        let cap = m
            .capabilities
            .iter()
            .find(|cap| {
                cap.action == action.id
                    && match (&proposal.capability, &proposal.topic) {
                        (Some(name), None) => name == &cap.id,
                        (None, Some(topic)) => cap.kind == Kind::Event && topic == &cap.resource,
                        _ => false,
                    }
            })
            .ok_or(Error::Denied)?;
        let (grant, target_epoch) = grant(db, instance, epoch, cap)?;
        let input = proposal.input;
        let due = resources::validate_input(cap, &input)?;
        if cap.kind == Kind::Plugin
            && target_epoch != resources::target(db, &actor, instance, cap, Some(&input))?.3
        {
            return Err(Error::Denied);
        }
        let edge = (instance.to_string(), cap.id.clone());
        ensure(
            trace.len() < 6 && !trace.contains(&edge),
            "recursive job chain",
        )?;
        let mut chain = trace.clone();
        chain.push(edge);
        let topic = matches!(cap.kind, Kind::Event | Kind::Schedule);
        let route = if topic {
            subscription(db, instance, epoch, &cap.resource)?
        } else {
            None
        };
        ensure(
            cap.kind != Kind::Schedule || route.is_some(),
            "schedule requires a subscription",
        )?;
        let completed = if topic {
            None
        } else {
            subscription(db, instance, epoch, "job.completed")?
        };
        let mut ticket = Ticket {
            digest: digest.clone(),
            epoch: epoch.to_owned(),
            grant,
            target_epoch,
            cap: cap.clone(),
            input,
            route,
            completed,
            trace: chain,
        };
        let status = if cap.review_each() {
            "pending"
        } else {
            "queued"
        };
        let delegation = match auth {
            Auth::Token(_) => Delegation::issue(db, &actor, instance, &ticket, due)?,
            Auth::Job(_) => None,
        };
        if delegation.is_some() {
            ticket.digest.clear();
            for route in ticket.route.iter().chain(ticket.completed.iter()) {
                actor.permits(db, instance, m.action(&route.action)?)?;
            }
        }
        let job = insert(db, instance, &actor, &ticket, status, due)?;
        if let Some(d) = delegation {
            d.bind(db, &actor, &job, instance, &ticket)?;
        }
        ids.push(job);
    }
    let within_limits:bool=db.query_row(
        "SELECT (SELECT count(*) FROM async_jobs WHERE instance=? AND created>?)<=60
         AND (SELECT count(*) FROM async_jobs WHERE instance=? AND status IN ('queued','pending','running'))<=128",
        params![instance,now()-60,instance],|r|r.get(0))?;
    ensure(within_limits, "job rate limit exceeded")?;
    Ok(ids)
}

#[cfg(test)]
pub(super) use worker::{claim, tick};

// The test worker can move past a real 900-second lease without sleeping
// or changing the host clock. Production always reads the UTC clock.
#[cfg(test)]
thread_local! { static TEST_TIME: std::cell::Cell<Option<i64>> = const { std::cell::Cell::new(None) }; }
#[cfg(test)]
fn now() -> i64 {
    TEST_TIME.get().unwrap_or_else(super::now)
}
#[cfg(test)]
pub(super) fn tick_at(db: &mut Connection, time: i64) -> Result<bool> {
    let old = TEST_TIME.replace(Some(time));
    let result = tick(db);
    TEST_TIME.set(old);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excessively_nested_ticket_never_blocks_the_queue() {
        let dir = tempfile::tempdir().unwrap();
        let token = initialize(dir.path()).unwrap();
        let db = open(dir.path()).unwrap();
        let actor = authenticate(&db, &token).unwrap();
        let mut ticket = Ticket {
            digest: access::hash(&token),
            epoch: fresh(),
            grant: fresh(),
            target_epoch: String::new(),
            cap: Capability {
                id: "test".into(),
                kind: Kind::Event,
                action: "send".into(),
                resource: "note".into(),
            },
            input: Value::Null,
            route: None,
            completed: None,
            trace: vec![],
        };
        for _ in 0..130 {
            ticket.input = Value::Array(vec![ticket.input]);
        }
        assert!(matches!(
            insert(&db, "source", &actor, &ticket, "queued", now()),
            Err(Error::Json(_))
        ));
        assert!(!db
            .prepare("SELECT id FROM async_jobs")
            .unwrap()
            .exists([])
            .unwrap());
    }
}
