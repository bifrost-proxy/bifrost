use super::*;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Call {
    pub(super) instance: String,
    pub(super) action: String,
    pub(super) input: Value,
    pub(super) key: Option<String>,
    pub(super) revision: Option<i64>,
    pub(super) generation: Option<String>,
}
pub(super) fn generation(db: &Store, plugin: &str) -> Result<String> {
    db.generation(plugin)
}

impl Call {
    fn authorization(&self, db: &Store, actor: &Actor, m: &Manifest) -> Result<Option<String>> {
        m.collections
            .values()
            .any(records::Collection::protected)
            .then(|| access::authorization(db, actor, &self.instance))
            .transpose()
    }
    pub(super) fn replay(
        &self,
        db: &Store,
        actor: &Actor,
        generation: &str,
        manifest: &Manifest,
    ) -> Result<Option<Value>> {
        let Some(key) = &self.key else {
            return Ok(None);
        };
        let principal = access::principal(db, actor, &self.instance)?;
        let found = db.receipt(&self.instance, &principal, key)?;
        if let Some((fingerprint, text)) = found {
            let authorization = self.authorization(db, actor, manifest)?;
            if fingerprint != self.fingerprint(generation, authorization.as_deref()) {
                return Err(Error::Conflict);
            }
            return Ok(Some(serde_json::from_str(&text)?));
        }
        Ok(None)
    }
    fn fingerprint(&self, generation: &str, authorization: Option<&str>) -> String {
        let value = json!([
            self.action,
            self.input,
            self.revision,
            generation,
            authorization
        ]);
        blake3::hash(value.to_string().as_bytes())
            .to_hex()
            .to_string()
    }
}

pub(super) fn run(db: &mut Store, token: &str, call: Call) -> Result<(Value, bool)> {
    ensure(
        id(&call.instance) && id(&call.action) && call.input.to_string().len() <= 32 * 1024,
        "invalid action request",
    )?;
    let actor = authenticate(db, token)?;
    let result = execute(db, jobs::Auth::Token(token), &call, &approval::Gate::Direct);
    if result.is_err() {
        audit(db, &actor, &call.action, &call.instance, "rejected")?;
    }
    result
}
pub(super) fn execute(
    db: &mut Store,
    auth: jobs::Auth<'_>,
    call: &Call,
    gate: &approval::Gate,
) -> Result<(Value, bool)> {
    let session = records::Session::new(db, &call.instance)?;
    let tx = session.db.read()?;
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
            matches!(auth, jobs::Auth::Job(_))
                || matches!(gate, approval::Gate::Settle { undo: true, .. })
                || call.key.as_deref().is_some_and(id)
        } else {
            call.key.is_none()
        },
        "writes require an idempotency key, reads omit it",
    )?;
    let epoch = generation(&tx, &plugin)?;
    if call.generation.as_ref().is_some_and(|g| g != &epoch) {
        return Err(Error::Conflict);
    }
    let authorization = call.authorization(&tx, &actor, m)?;
    let mut permit = match approval::begin(&tx, &actor, call, m, &epoch, revision, gate)? {
        approval::Start::Cached(v) => return Ok((v, false)),
        approval::Start::Run(p) => p,
    };
    if permit.is_none() {
        if let Some(receipt) = call.replay(&tx, &actor, &epoch, m)? {
            return Ok((receipt, false));
        }
    }
    if call.revision.is_some_and(|v| v != revision) {
        return Err(Error::Conflict);
    }
    let context = access::context(&tx, &actor, &call.instance)?;
    // WAL read snapshot and private temporary tables only. JS cannot acquire
    // a writer lock on the main database.
    let store = session.bind(&m.collections, write, &actor)?;
    let snapshot: Value = serde_json::from_str(&state)?;
    let mut script_context = context.clone();
    if let Some(p) = &permit {
        script_context["approval"] = p.context();
    }
    let request = json!({"context":script_context,"input":call.input,"event":auth.event(),"state":snapshot,"revision":revision,"write":write,"action":call.action});
    let result = bifrost_script::run_plugin_with_db(&p.script, &request, store)
        .map_err(|_| Error::Invalid("plugin execution failed or timed out"))?;
    session.finish()?;
    if let Some(p) = &mut permit {
        p.verify(&tx, &result, gate)?;
    }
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

    let tx = db.write()?;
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
    match approval::begin(&tx, &actor, call, m, &epoch, revision, gate)? {
        approval::Start::Cached(v) => return Ok((v, false)),
        approval::Start::Run(Some(current)) => {
            permit.as_ref().ok_or(Error::Denied)?.recheck(&current)?;
            if access::instance(&tx, &call.instance)?.2 != revision {
                return Err(Error::Conflict);
            }
        }
        approval::Start::Run(None) => {
            if let Some(receipt) = call.replay(&tx, &actor, &epoch, m)? {
                return Ok((receipt, false));
            }
        }
    }
    if let approval::Gate::Draft { request, .. } = gate {
        // Validate capability grants and proposals in a disposable savepoint.
        tx.approvals()?.begin_simulation()?;
        jobs::enqueue(
            &tx,
            auth,
            &call.instance,
            &epoch,
            action,
            m,
            &result["proposals"],
        )?;
        tx.approvals()?.discard_simulation()?;
        let item = permit.as_ref().ok_or(Error::Denied)?.submit(
            &tx,
            &actor,
            m,
            *request,
            &result["output"],
        )?;
        tx.commit()?;
        return Ok((item, *request));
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
        if tx.advance_instance(&next, &call.instance, revision)? != 1 {
            return Err(Error::Conflict);
        }
        session.apply(&tx)?;
        if let Some(p) = &mut permit {
            p.complete(&tx, &actor, &mut receipt)?;
        }
        tx.save_receipt(
            &call.instance,
            &access::principal(&tx, &actor, &call.instance)?,
            (call.key).as_deref(),
            &call.fingerprint(&epoch, authorization.as_deref()),
            &encode(&receipt)?,
        )?;
    }
    auth.complete(&tx, &receipt["output"])?;
    audit(&tx, &actor, &call.action, &call.instance, "ok")?;
    tx.commit()?;
    Ok((receipt, write))
}

pub(super) fn deliver(
    db: &mut Store,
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
    execute(db, jobs::Auth::Job(job), &call, &approval::Gate::Direct)?;
    Ok(())
}
