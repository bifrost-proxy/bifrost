//! Owner opt-in per capability. A delegation is local to one job and its
//! pre-bound completion callback. It cannot authenticate an API request.
use super::*;

pub(super) fn schema(db: &Connection) -> Result<()> {
    db.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS async_delegation_limits(
          instance TEXT, capability TEXT, grant_id TEXT UNIQUE, seconds INTEGER NOT NULL,
          PRIMARY KEY(instance,capability));
        CREATE TABLE IF NOT EXISTS async_delegations(
          job TEXT PRIMARY KEY, root TEXT NOT NULL, member TEXT NOT NULL,
          expires INTEGER NOT NULL, scope TEXT NOT NULL, fingerprint TEXT NOT NULL,
          revoked INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX IF NOT EXISTS async_delegation_root ON async_delegations(root);
    ",
    )?;
    Ok(())
}

pub(super) fn configure(
    db: &Connection,
    i: &str,
    cap: &str,
    policy: Option<(&str, i64)>,
) -> Result<()> {
    db.execute(
        "DELETE FROM async_delegation_limits WHERE instance=? AND capability=?",
        params![i, cap],
    )?;
    if let Some((grant, seconds)) = policy {
        db.execute(
            "INSERT INTO async_delegation_limits VALUES(?,?,?,?)",
            params![i, cap, grant, seconds],
        )?;
    }
    Ok(())
}

pub(super) fn limit(db: &Connection, grant: &str) -> Result<Option<i64>> {
    Ok(db
        .query_row(
            "SELECT seconds FROM async_delegation_limits WHERE grant_id=?",
            [grant],
            |r| r.get(0),
        )
        .optional()?)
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
        db: &Connection,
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
    // The SQLite store is host-private; the digest detects a swapped or stale ticket.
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
        db: &Connection,
        actor: &Actor,
        job: &str,
        instance: &str,
        t: &Ticket,
    ) -> Result<()> {
        if self.root.is_empty() {
            self.root = job.to_owned();
        }
        let fingerprint = self.fingerprint(job, instance, t)?;
        db.execute("INSERT INTO async_delegations(job,root,member,expires,scope,fingerprint) VALUES(?,?,?,?,?,?)",
            params![job,self.root,self.member,self.expires,self.scope,fingerprint])?;
        audit(
            db,
            actor,
            "job.delegate",
            job,
            &format!("{instance}/{} until {}", t.cap.id, self.expires),
        )
    }

    pub(super) fn load(db: &Connection, j: &Job) -> Result<Self> {
        let (d, fingerprint) = db
            .query_row(
                "SELECT root,member,expires,scope,fingerprint FROM async_delegations
             WHERE job=? AND revoked=0 AND expires>?",
                params![j.id, now()],
                |r| {
                    Ok((
                        Self {
                            root: r.get(0)?,
                            member: r.get(1)?,
                            expires: r.get(2)?,
                            scope: r.get(3)?,
                        },
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?
            .ok_or(Error::Denied)?;
        if fingerprint != d.fingerprint(&j.id, &j.instance, &j.ticket)? {
            return Err(Error::Denied);
        }
        Ok(d)
    }

    pub(super) fn resolve(&self, db: &Connection, j: &Job) -> Result<Actor> {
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

pub(super) fn metadata(r: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<Value> {
    let Some(root) = r.get::<_, Option<String>>(offset)? else {
        return Ok(Value::Null);
    };
    Ok(
        json!({"root":root, "role":"manager","member":r.get::<_,String>(offset+1)?,
        "expires":r.get::<_,i64>(offset+2)?, "revoked":r.get::<_,bool>(offset+3)?}),
    )
}

pub(super) fn inspect(db: &Connection, job: &str) -> Result<Value> {
    Ok(db
        .query_row(
            "SELECT root,member,expires,revoked FROM async_delegations WHERE job=?",
            [job],
            |r| metadata(r, 0),
        )
        .optional()?
        .unwrap_or(Value::Null))
}

// Pending approvals are never claimed. Release their queue slots on expiry.
pub(super) fn expire_pending(db: &mut Connection) -> Result<bool> {
    let job: Option<String> = db
        .query_row(
            "SELECT j.id FROM async_jobs j JOIN async_delegations d ON d.job=j.id
        WHERE j.status='pending' AND d.expires<=? LIMIT 1",
            [now()],
            |r| r.get(0),
        )
        .optional()?;
    let Some(job) = job else { return Ok(false) };
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let changed = tx.execute(
        "UPDATE async_jobs SET status='failed',error='delegation expired'
         WHERE id=? AND status='pending'",
        [&job],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO audit VALUES(?,'plugin-worker','job.expired',?,'delegation expired')",
        params![now(), job],
    )?;
    tx.commit()?;
    Ok(true)
}

pub(super) fn revoke(db: &Connection, instance: &str, job: &str) -> Result<()> {
    let root: String = db
        .query_row(
            "SELECT root FROM async_delegations d JOIN async_jobs j ON j.id=d.job
        WHERE j.instance=? AND d.job=? AND d.revoked=0",
            params![instance, job],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(Error::Denied)?;
    let cancelled = db.execute(
        "UPDATE async_jobs SET status='cancelled',lease=NULL,error='delegation revoked'
         WHERE id IN (SELECT job FROM async_delegations WHERE root=?)
           AND status IN ('pending','queued','running')",
        [&root],
    )?;
    ensure(cancelled > 0, "delegation is not active")?;
    db.execute(
        "UPDATE async_delegations SET revoked=1 WHERE root=?",
        [&root],
    )?;
    Ok(())
}
