use super::*;

// Recovery secrets never enter credentials. They cannot be used for HTTP,
// delegation or member access and are replaced atomically with the owner key.
pub(in crate::plugins) fn issue_recovery(db: &Connection) -> Result<String> {
    let recovery = format!("{}{}", fresh(), fresh());
    db.execute(
        "INSERT OR REPLACE INTO lifecycle_recovery VALUES(1,?)",
        [digest(&recovery)],
    )?;
    Ok(recovery)
}

pub fn bootstrap(dir: &Path) -> std::result::Result<Value, String> {
    access::initialize(dir)
        .map(|(token, recovery)| json!({"token":token,"recovery":recovery}))
        .map_err(|e| e.to_string())
}

pub fn rekey(dir: &Path, secret: &str, recover: bool) -> std::result::Result<Value, String> {
    replace(dir, secret, recover).map_err(|e| e.to_string())
}

fn replace(dir: &Path, secret: &str, recover: bool) -> Result<Value> {
    let mut db = open(dir)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let verb = if recover {
        if tx.execute(
            "DELETE FROM lifecycle_recovery WHERE hash=?",
            [digest(secret)],
        )? != 1
        {
            return Err(Error::Denied);
        }
        "recover"
    } else {
        authenticate(&tx, secret)?.owner()?;
        "rotate"
    };
    ensure(
        tx.execute(
            "DELETE FROM credentials WHERE json_extract(actor,'$.role')='owner'",
            [],
        )? > 0,
        "plugin center has no owner",
    )?;
    approval::rotate_owner(&tx)?;
    let token = access::issue(&tx, "owner", "", "", "", &[], i64::MAX)?;
    let recovery = issue_recovery(&tx)?;
    audit(&tx, &authenticate(&tx, &token)?, verb, "owner", "ok")?;
    tx.commit()?;
    Ok(json!({"token":token,"recovery":recovery}))
}
