use super::*;

// Recovery secrets never enter credentials. They cannot be used for HTTP,
// delegation or member access and are replaced atomically with the owner key.
pub(in crate::plugins) fn issue_recovery(db: &Store) -> Result<String> {
    let recovery = format!("{}{}", fresh(), fresh());
    db.catalog()?.set_recovery(&digest(&recovery))?;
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
    let tx = db.write()?;
    let verb = if recover {
        if tx.catalog()?.consume_recovery(&digest(secret))? != 1 {
            return Err(Error::Denied);
        }
        "recover"
    } else {
        authenticate(&tx, secret)?.owner()?;
        "rotate"
    };
    ensure(
        tx.catalog()?.revoke_owners()? > 0,
        "plugin center has no owner",
    )?;
    approval::rotate_owner(&tx)?;
    let token = access::issue(&tx, "owner", "", "", "", &[], i64::MAX)?;
    let recovery = issue_recovery(&tx)?;
    audit(&tx, &authenticate(&tx, &token)?, verb, "owner", "ok")?;
    tx.commit()?;
    Ok(json!({"token":token,"recovery":recovery}))
}
