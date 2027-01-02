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

fn definition(db: &Store, instance: &str) -> Result<(Manifest, String)> {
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

fn subscription(db: &Store, instance: &str, epoch: &str, topic: &str) -> Result<Option<Route>> {
    db.jobs()?.subscription(instance, epoch, topic).map(|row| {
        row.map(|(action, subscription)| Route {
            topic: topic.into(),
            action,
            subscription,
        })
    })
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
    pub(super) fn check(self, db: &Store) -> Result<Actor> {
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

    pub(super) fn complete(self, db: &Store, output: &Value) -> Result<()> {
        if let Self::Job(j) = self {
            j.finish(db, output)?;
        }
        Ok(())
    }
}

fn grant(db: &Store, instance: &str, epoch: &str, cap: &Capability) -> Result<(String, String)> {
    db.jobs()?
        .capability_grant(instance, &cap.id, epoch)?
        .ok_or(Error::Denied)
}

impl Job {
    fn live(&self, db: &Store) -> Result<bool> {
        db.jobs()?.lease_valid(&self.id, &self.lease, now())
    }

    fn authorize(&self, db: &Store) -> Result<Actor> {
        let t = &self.ticket;
        let actor = if t.digest.is_empty() {
            Delegation::load(db, self)?.resolve(db, self)?
        } else {
            if db.jobs()?.has_delegation(&self.id)? {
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
        actor.permits_member_action(db, &self.instance, m.action(&t.cap.action)?)?;
        if let Some(route) = &t.route {
            if subscription(db, &self.instance, &epoch, &route.topic)?
                .is_none_or(|current| current.subscription != route.subscription)
            {
                return Err(Error::Denied);
            }
            actor.permits_member_action(db, &self.instance, m.action(&route.action)?)?;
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

    fn finish(&self, db: &Store, output: &Value) -> Result<()> {
        let actor = Auth::Job(self).check(db)?;
        let result = encode(output)?;
        ensure(result.len() <= 16 * 1024, "job result too large")?;
        db.jobs()?.complete_job(&result, &self.id)?;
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
    db: &Store,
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
    db.jobs()?.enqueue(database::Enqueue {
        job: &job,
        instance,
        capability: &t.cap.id,
        ticket: &ticket,
        created: now(),
        status,
        due,
    })?;
    audit(db, actor, "job.enqueue", &job, status)?;
    Ok(job)
}

pub(super) fn enqueue(
    db: &Store,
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
                actor.permits_member_action(db, instance, m.action(&route.action)?)?;
            }
        }
        let job = insert(db, instance, &actor, &ticket, status, due)?;
        if let Some(d) = delegation {
            d.bind(db, &actor, &job, instance, &ticket)?;
        }
        ids.push(job);
    }
    let within_limits: bool = db.jobs()?.check_quota(instance, now() - 60)?;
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
pub(super) fn tick_at(db: &mut Store, time: i64) -> Result<bool> {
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
        assert!(db.queue_is_empty());
    }
}
