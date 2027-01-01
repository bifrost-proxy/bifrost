use super::*;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Call {
    instance: String,
    action: String,
    input: Value,
    key: Option<String>,
    revision: Option<i64>,
    generation: Option<String>,
}
pub(super) fn generation(db: &Connection, plugin: &str) -> Result<String> {
    Ok(db.query_row(
        "SELECT generation FROM definitions WHERE plugin=? AND enabled=1",
        [plugin],
        |r| r.get(0),
    )?)
}

impl Call {
    fn replay(
        &self,
        db: &Connection,
        actor: &Actor,
        generation: &str,
        authorization: Option<&str>,
    ) -> Result<Option<Value>> {
        let Some(key) = &self.key else {
            return Ok(None);
        };
        let principal = access::principal(db, actor, &self.instance)?;
        // Session-scoped v1 receipts may only be reused by the original actor
        // while using a v1 mount, never after a different binding is confirmed.
        let legacy = (principal == actor.legacy_member()).then(|| actor.name());
        let found: Option<(String, String)> = db
            .query_row(
                "SELECT fingerprint,receipt FROM receipts WHERE instance=?1 AND actor IN (?2,?3) AND key=?4 ORDER BY actor=?2 DESC LIMIT 1",
                params![self.instance, principal, legacy, key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((fingerprint, text)) = found {
            if fingerprint != self.fingerprint(generation, authorization) {
                return Err(Error::Conflict);
            }
            return Ok(Some(serde_json::from_str(&text)?));
        }
        Ok(None)
    }
    fn fingerprint(&self, generation: &str, authorization: Option<&str>) -> String {
        let mut value = json!([self.action, self.input, self.revision, generation]);
        // Keep v1/v2 fingerprints byte-identical for shared collections.
        if let (Some(grant), Some(parts)) = (authorization, value.as_array_mut()) {
            parts.push(json!(grant));
        }
        blake3::hash(value.to_string().as_bytes())
            .to_hex()
            .to_string()
    }
}

pub(super) fn run(db: &mut Connection, token: &str, call: Call) -> Result<(Value, bool)> {
    ensure(
        id(&call.instance) && id(&call.action) && call.input.to_string().len() <= 32 * 1024,
        "invalid action request",
    )?;
    let actor = authenticate(db, token)?;
    let result = execute(db, jobs::Auth::Token(token), &call);
    if result.is_err() {
        audit(db, &actor, &call.action, &call.instance, "rejected")?;
    }
    result
}
fn execute(db: &mut Connection, auth: jobs::Auth<'_>, call: &Call) -> Result<(Value, bool)> {
    let session = records::Session::new(db, &call.instance)?;
    let tx = session.db.unchecked_transaction()?;
    let actor = auth.check(&tx)?;
    if actor.role != "owner" {
        actor.allowed(&tx, &call.instance)?;
    }
    let (plugin, state, revision) = access::instance(&tx, &call.instance)?;
    let p = package(&tx, &plugin)?;
    let m = &p.manifest;
    let action = m.action(&call.action)?;
    actor.permits(&tx, &call.instance, action)?;
    let write = action.mode == Mode::Write;
    check(&action.input, &call.input)?;
    ensure(
        if write {
            matches!(auth, jobs::Auth::Job(_)) || call.key.as_deref().is_some_and(id)
        } else {
            call.key.is_none()
        },
        "writes require an idempotency key, reads omit it",
    )?;
    let epoch = generation(&tx, &plugin)?;
    if call.generation.as_ref().is_some_and(|g| g != &epoch) {
        return Err(Error::Conflict);
    }
    let authorization = m
        .collections
        .values()
        .any(records::Collection::protected)
        .then(|| access::authorization(&tx, &actor, &call.instance))
        .transpose()?;
    if let Some(receipt) = call.replay(&tx, &actor, &epoch, authorization.as_deref())? {
        return Ok((receipt, false));
    }
    if call.revision.is_some_and(|v| v != revision) {
        return Err(Error::Conflict);
    }
    let context = access::context(&tx, &actor, &call.instance)?;
    // WAL read snapshot and private temporary tables only. JS cannot acquire
    // a writer lock on the main database.
    let store = session.bind(&m.collections, write, &actor)?;
    let snapshot: Value = serde_json::from_str(&state)?;
    let request = json!({"context":context,"input":call.input,"event":auth.event(),"state":snapshot,"revision":revision,"write":write,"action":call.action});
    let result = bifrost_script::run_plugin_with_db(&p.script, &request, store)
        .map_err(|_| Error::Invalid("plugin execution failed or timed out"))?;
    session.finish()?;
    tx.commit()?;
    check(&action.output, &result["output"])?;
    check(&m.data.fields, &result["state"])?;
    let next = encode(&result["state"])?;
    ensure(
        next.len() <= 128 * 1024 && result["output"].to_string().len() <= 64 * 1024,
        "plugin quota exceeded",
    )?;
    ensure(
        write || (snapshot == result["state"] && result["proposals"] == json!([])),
        "read attempted mutation",
    )?;

    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor = auth.check(&tx)?;
    actor.permits(&tx, &call.instance, action)?;
    if access::context(&tx, &actor, &call.instance)? != context {
        return Err(Error::Denied);
    }
    if generation(&tx, &plugin)? != epoch {
        return Err(Error::Conflict);
    }
    if let Some(expected) = &authorization {
        if &access::authorization(&tx, &actor, &call.instance)? != expected {
            return Err(Error::Denied);
        }
    }
    if let Some(receipt) = call.replay(&tx, &actor, &epoch, authorization.as_deref())? {
        return Ok((receipt, false));
    }
    let mut receipt = json!({"instance":call.instance,"action":call.action,"revision":revision+i64::from(write),"output":result["output"],"key":call.key});
    if write {
        let ids = jobs::enqueue(
            &tx,
            auth,
            &call.instance,
            &epoch,
            action,
            m,
            &result["proposals"],
        )?;
        if !ids.is_empty() {
            receipt["jobs"] = json!(ids);
        }
        if tx.execute(
            "UPDATE instances SET state=?,revision=revision+1 WHERE instance=? AND revision=?",
            params![next, call.instance, revision],
        )? != 1
        {
            return Err(Error::Conflict);
        }
        session.apply(&tx)?;
        tx.execute(
            "INSERT INTO receipts VALUES(?,?,?,?,?)",
            params![
                call.instance,
                access::principal(&tx, &actor, &call.instance)?,
                call.key,
                call.fingerprint(&epoch, authorization.as_deref()),
                encode(&receipt)?
            ],
        )?;
    }
    auth.complete(&tx, &receipt["output"])?;
    audit(&tx, &actor, &call.action, &call.instance, "ok")?;
    tx.commit()?;
    Ok((receipt, write))
}

pub(super) fn deliver(
    db: &mut Connection,
    job: &jobs::Job,
    instance: String,
    action: String,
    input: Value,
    write: bool,
) -> Result<()> {
    let call = Call {
        instance,
        action,
        input,
        key: write.then(|| format!("job:{}", job.id)),
        revision: None,
        generation: None,
    };
    execute(db, jobs::Auth::Job(job), &call)?;
    Ok(())
}
