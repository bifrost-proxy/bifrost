//! A Manager can select a view for its own current private reply. No outbox,
//! body, credentials or channel address are stored in the selection.
use super::*;

#[derive(Deserialize, Serialize)]
struct Selection {
    reference: String,
    instance: String,
    view: String,
    authorization: String,
    digest: String,
}

pub(in crate::plugins) fn select(
    db: &mut Connection,
    token: &str,
    report: &Value,
) -> Result<Value> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor = authenticate(&tx, token)?;
    ensure(
        matches!(actor.role.as_str(), "manager" | "assistant"),
        "requires a private Manager turn",
    )?;
    let instance = report["instance"].as_str().ok_or(Error::Denied)?;
    let selection = Selection {
        reference: format!("[[bifrost-view:{}]]", fresh()),
        instance: instance.into(),
        view: report["view"].as_str().ok_or(Error::Denied)?.into(),
        authorization: authorization(&tx, &actor, instance)?,
        digest: hash(&encode(report)?),
    };
    // One slot per lease. A newer explicit selection invalidates the older one.
    tx.execute(
        "UPDATE credentials SET actor=json_set(actor,'$.selection',json(?)) WHERE hash=?",
        params![encode(&selection)?, hash(token)],
    )?;
    tx.commit()?;
    Ok(json!({"reply_ref":selection.reference}))
}

impl Lease {
    // Consume the actual lease. A guessed marker, another turn or a worker
    // cannot redeem it. Drop revokes the credential even on a failed render.
    pub(crate) fn render_reply<T>(
        self,
        provider: &str,
        member: &str,
        session: &str,
        reference: &str,
        render: impl FnOnce(Value) -> Option<T>,
    ) -> Option<T> {
        let mut db = open(&self.dir).ok()?;
        let token = &self.token;
        let actor = authenticate(&db, token).ok()?;
        if !matches!(actor.role.as_str(), "manager" | "assistant")
            || actor.provider != provider
            || actor.member != member
            || actor.session != session
        {
            return None;
        }
        let data: String = db
            .query_row(
                "SELECT json_extract(actor,'$.selection') FROM credentials WHERE hash=?",
                [hash(token)],
                |r| r.get(0),
            )
            .ok()?;
        let s: Selection = serde_json::from_str(&data).ok()?;
        if reference != s.reference {
            return None;
        }
        let mut report = query_view(&mut db, token, &s.instance, &s.view, None).ok()?;
        if hash(&encode(&report).ok()?) != s.digest {
            return None;
        }
        let output = render(report["output"]["tree"].take())?;
        // No database lock during layout. Close the race with revocation,
        // reinstall, permission or data changes while rendering.
        let tx = db.transaction().ok()?;
        let actor = authenticate(&tx, token).ok()?;
        let current: String = tx
            .query_row(
                "SELECT json_extract(actor,'$.selection.reference') FROM credentials WHERE hash=?",
                [hash(token)],
                |r| r.get(0),
            )
            .ok()?;
        let (plugin, _, revision) = instance(&tx, &s.instance).ok()?;
        if current != reference
            || authorization(&tx, &actor, &s.instance).ok()? != s.authorization
            || report["revision"] != revision
            || report["generation"] != actions::generation(&tx, &plugin).ok()?
        {
            return None;
        }
        Some(output)
    }
}
