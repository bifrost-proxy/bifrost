use super::*;

// This type is never deserialized. Direct covers both synchronous and job calls.
pub(in crate::plugins) enum Gate {
    Direct,
    Draft {
        request: bool,
        digest: Option<String>,
    },
    Settle {
        selection: Selection,
        undo: bool,
    },
}

pub(in crate::plugins) enum Start {
    Cached(Value),
    Run(Option<Box<Permit>>),
}

pub(in crate::plugins) struct Permit {
    ticket: Ticket,
    auth: String,
    undo: bool,
}

fn existing(db: &Connection, instance: &str, principal: &str, key: &str) -> Result<Option<Ticket>> {
    let doc: Option<String> = db
        .query_row(
            "SELECT doc FROM approval_requests WHERE instance=? AND principal=? AND opkey=?",
            params![instance, principal, key],
            |r| r.get(0),
        )
        .optional()?;
    Ok(doc.map(|text| serde_json::from_str(&text)).transpose()?)
}

// Check the same gate before JavaScript and under the final write lock. In
// particular a queued job or a cached receipt cannot skip a new protection.
pub(in crate::plugins) fn begin(
    db: &Connection,
    actor: &Actor,
    call: &Call,
    m: &Manifest,
    epoch: &str,
    revision: i64,
    gate: &Gate,
) -> Result<Start> {
    let instance = &call.instance;
    let key = call.key.as_deref().unwrap_or_default();
    if matches!(gate, Gate::Direct) {
        if m.approvals
            .iter()
            .any(|r| r.action == call.action || r.compensate.as_ref() == Some(&call.action))
        {
            return Err(Error::Denied);
        }
        if !key.is_empty()
            && existing(db, instance, &access::principal(db, actor, instance)?, key)?.is_some()
        {
            return Err(Error::Conflict);
        }
        return Ok(Start::Run(None));
    }
    let principal = access::principal(db, actor, instance)?;
    let auth = authorization(db, actor, instance)?;
    let undo = matches!(gate, Gate::Settle { undo: true, .. });
    let ticket = match gate {
        Gate::Direct => unreachable!(),
        Gate::Draft { digest, .. } => {
            let r = rule(m, &call.action)?;
            if let Some(mut t) = existing(db, instance, &principal, key)? {
                if t.action != call.action
                    || t.input != call.input
                    || t.generation != epoch
                    || call.revision.is_some_and(|v| v != t.revision)
                    || digest.as_ref().is_some_and(|v| v != &t.digest)
                {
                    return Err(Error::Conflict);
                }
                t.status = t.current(db, epoch, revision);
                return Ok(Start::Cached(t.view(db, actor, m, epoch)?));
            }
            if call.replay(db, actor, epoch, m)?.is_some() {
                return Err(Error::Conflict);
            }
            Ticket {
                id: access::hash(&encode(&json!([instance, principal, key, epoch]))?),
                instance: instance.clone(),
                action: call.action.clone(),
                input: call.input.clone(),
                key: key.to_owned(),
                member: access::context(db, actor, instance)?["member"]
                    .as_str()
                    .ok_or(Error::Denied)?
                    .to_owned(),
                applicant: Witness::new(db, actor, instance)?,
                reviewer: None,
                compensator: None,
                generation: epoch.to_owned(),
                revision,
                expires: now() + r.ttl,
                digest: String::new(),
                status: Pending,
                external: false,
            }
        }
        Gate::Settle { selection, .. } => {
            let t = Ticket::load(db, selection)?;
            let r = rule(m, &t.action)?;
            if t.generation != epoch || t.input != call.input {
                return Err(Error::Conflict);
            }
            if undo {
                if t.status == Compensated
                    && !t
                        .compensator
                        .as_ref()
                        .is_some_and(|w| w.auth == auth && w.valid(db, instance))
                {
                    return Err(Error::Denied);
                }
                if t.external
                    || !matches!(t.status, Executed | Compensated)
                    || r.compensate.as_ref() != Some(&call.action)
                {
                    return Err(Error::Denied);
                }
            } else if !t.mine(db, actor)?
                || t.action != call.action
                || t.key != key
                || t.applicant.auth != auth
                || !t.applicant.valid(db, instance)
                || !matches!(t.current(db, epoch, revision), Approved | Executed)
            {
                return Err(Error::Denied);
            }
            if let Some(receipt) = call.replay(db, actor, epoch, m)? {
                if receipt["id"] == t.id {
                    return Ok(Start::Cached(receipt));
                }
                return Err(Error::Conflict);
            }
            if undo && t.status != Executed || !undo && t.status != Approved {
                return Err(Error::Conflict);
            }
            t
        }
    };
    Ok(Start::Run(Some(Box::new(Permit { ticket, auth, undo }))))
}

impl Permit {
    pub(in crate::plugins) fn context(&self) -> Value {
        json!({"id":self.ticket.id,"member":self.ticket.member,"undo":self.undo})
    }
    // Bind the entire simulated result, including hidden staged mutations and
    // job proposals. Global sequence numbers may change in other instances.
    pub(in crate::plugins) fn verify(
        &mut self,
        db: &Connection,
        result: &Value,
        gate: &Gate,
    ) -> Result<()> {
        let t = &mut self.ticket;
        let mut stmt =
            db.prepare("SELECT collection,id,doc FROM changes ORDER BY seq,collection,id")?;
        let changes = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if self.undo {
            let overwrites:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM changes c WHERE c.doc IS NULL
                OR EXISTS(SELECT 1 FROM record_rows r WHERE r.instance=? AND r.collection=c.collection AND r.id=c.id))",
                [&t.instance],|r|r.get(0))?;
            return ensure(
                !changes.is_empty() && !overwrites && result["proposals"] == json!([]),
                "compensation must append records without enqueuing jobs",
            );
        }
        let digest = access::hash(&encode(&json!([
            t.id,
            t.generation,
            t.revision,
            t.action,
            t.input,
            self.auth,
            result,
            changes
        ]))?);
        match gate {
            Gate::Draft {
                digest: expected, ..
            } => {
                if expected.as_ref().is_some_and(|v| v != &digest) {
                    return Err(Error::Conflict);
                }
                t.digest = digest;
                t.external = result["proposals"] != json!([]);
            }
            _ if digest != t.digest => return Err(Error::Conflict),
            _ => {}
        }
        Ok(())
    }
    pub(in crate::plugins) fn recheck(&self, other: &Permit) -> Result<()> {
        if self.auth != other.auth
            || self.ticket.id != other.ticket.id
            || self.ticket.revision != other.ticket.revision
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }
    pub(in crate::plugins) fn submit(
        &self,
        db: &Connection,
        actor: &Actor,
        m: &Manifest,
        request: bool,
        output: &Value,
    ) -> Result<Value> {
        let t = &self.ticket;
        let mut item = t.view(db, actor, m, &t.generation)?;
        if request {
            if t.expires <= now() || !t.applicant.valid(db, &t.instance) {
                return Err(Error::Conflict);
            }
            db.execute(
                "INSERT INTO approval_requests VALUES(?,?,?,?,?)",
                params![
                    t.id,
                    t.instance,
                    access::principal(db, actor, &t.instance)?,
                    t.key,
                    encode(t)?
                ],
            )?;
            audit(db, actor, "approval", &t.id, "pending")?;
        } else {
            item["status"] = json!("preview");
            item["can_cancel"] = json!(false);
        }
        item["digest"] = json!(t.digest);
        item["output"] = output.clone();
        Ok(item)
    }
    pub(in crate::plugins) fn complete(
        &mut self,
        db: &Connection,
        actor: &Actor,
        receipt: &mut Value,
    ) -> Result<()> {
        let t = &mut self.ticket;
        if !self.undo && t.expires <= now() {
            return Err(Error::Conflict);
        }
        if self.undo {
            t.compensator = Some(Witness::new(db, actor, &t.instance)?);
            t.status = Compensated;
        } else {
            t.status = Executed;
        }
        t.save(db, actor)?;
        receipt["id"] = json!(t.id);
        receipt["status"] = json!(t.status);
        Ok(())
    }
}
