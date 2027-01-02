//! Owner opt-in per capability. A delegation is local to one job and its
//! pre-bound completion callback. It cannot authenticate an API request.
use super::*;

pub(super) fn configure(db: &Store, i: &str, cap: &str, policy: Option<(&str, i64)>) -> Result<()> {
    db.jobs()?.clear_limit(i, cap)?;
    if let Some((grant, seconds)) = policy {
        db.jobs()?.set_limit(i, cap, grant, seconds)?;
    }
    Ok(())
}

pub(super) fn limit(db: &Store, grant: &str) -> Result<Option<i64>> {
    db.jobs()?.delegation_seconds(grant)
}

#[derive(Serialize, Deserialize)]
struct Scope {
    source: access::FrozenActor,
    target: Option<access::FrozenActor>,
}

pub(super) struct Delegation {
    root: String,
    member: String,
    expires: i64,
    scope: String,
}

impl Delegation {
    pub(super) fn issue(
        db: &Store,
        actor: &Actor,
        instance: &str,
        ticket: &Ticket,
        due: i64,
    ) -> Result<Option<Self>> {
        if actor.role != "manager" {
            return Ok(None);
        }
        let Some(seconds) = limit(db, &ticket.grant)? else {
            return Ok(None);
        };
        let expires = now() + seconds;
        ensure(due < expires, "job due outside delegation lifetime")?;
        let source = access::freeze(db, actor, instance)?;
        let target = if ticket.cap.kind == Kind::Plugin {
            let (target, _) = ticket.cap.resource.split_once('/').ok_or(Error::Denied)?;
            Some(access::freeze(db, actor, target)?)
        } else {
            None
        };
        let member = access::context(db, actor, instance)?["member"]
            .as_str()
            .ok_or(Error::Denied)?
            .to_owned();
        Ok(Some(Self {
            root: String::new(),
            member,
            expires,
            scope: encode(&Scope { source, target })?,
        }))
    }

    // The id, route, generation, exact input, origin and deadline are inseparable.
    // The store is host-private; the digest detects a swapped or stale ticket.
    fn fingerprint(&self, id: &str, instance: &str, t: &Ticket) -> Result<String> {
        Ok(access::hash(&encode(&(
            id,
            instance,
            t,
            &self.root,
            &self.member,
            self.expires,
            &self.scope,
        ))?))
    }

    pub(super) fn bind(
        mut self,
        db: &Store,
        actor: &Actor,
        job: &str,
        instance: &str,
        t: &Ticket,
    ) -> Result<()> {
        if self.root.is_empty() {
            self.root = job.to_owned();
        }
        let fingerprint = self.fingerprint(job, instance, t)?;
        db.jobs()?.delegate(
            job,
            &self.root,
            &self.member,
            self.expires,
            &self.scope,
            &fingerprint,
        )?;
        audit(
            db,
            actor,
            "job.delegate",
            job,
            &format!("{instance}/{} until {}", t.cap.id, self.expires),
        )
    }

    pub(super) fn load(db: &Store, j: &Job) -> Result<Self> {
        let (d, fingerprint) = db
            .jobs()?
            .live_delegation(&j.id, now())
            .map(|row| {
                row.map(|(root, member, expires, scope, fp)| {
                    (
                        Self {
                            root,
                            member,
                            expires,
                            scope,
                        },
                        fp,
                    )
                })
            })?
            .ok_or(Error::Denied)?;
        if fingerprint != d.fingerprint(&j.id, &j.instance, &j.ticket)? {
            return Err(Error::Denied);
        }
        Ok(d)
    }

    pub(super) fn resolve(&self, db: &Store, j: &Job) -> Result<Actor> {
        let scope: Scope = serde_json::from_str(&self.scope)?;
        let mut actor = scope.source.resolve(db, &j.instance)?;
        if actor.role != "manager" || limit(db, &j.ticket.grant)?.is_none() {
            return Err(Error::Denied);
        }
        if j.ticket.cap.kind == Kind::Plugin {
            let (instance, _) = j.ticket.cap.resource.split_once('/').ok_or(Error::Denied)?;
            let target = scope.target.ok_or(Error::Denied)?.resolve(db, instance)?;
            actor.include_target(target)?;
        }
        Ok(actor)
    }
}

pub(super) fn inspect(db: &Store, job: &str) -> Result<Value> {
    Ok(db.jobs()?.delegation_info(job)?.unwrap_or(Value::Null))
}

// Pending approvals are never claimed. Release their queue slots on expiry.
pub(super) fn expire_pending(db: &mut Store) -> Result<bool> {
    let job: Option<String> = db.jobs()?.expired_job(now())?;
    let Some(job) = job else { return Ok(false) };
    let tx = db.write()?;
    let changed = tx.jobs()?.fail_expired(&job)?;
    if changed == 0 {
        return Ok(false);
    }
    tx.jobs()?.record_expiry(now(), &job)?;
    tx.commit()?;
    Ok(true)
}

pub(super) fn revoke(db: &Store, instance: &str, job: &str) -> Result<()> {
    let root: String = db
        .jobs()?
        .delegation_root(instance, job)?
        .ok_or(Error::Denied)?;
    let cancelled = db.jobs()?.cancel_delegated(&root)?;
    ensure(cancelled > 0, "delegation is not active")?;
    db.jobs()?.revoke_root(&root)?;
    Ok(())
}
