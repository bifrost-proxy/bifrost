use super::*;
use std::time::Duration;
use tokio::runtime::Handle;

pub fn start_worker(push: crate::push::SharedPushManager) -> tokio::task::JoinHandle<()> {
    let dir = bifrost_storage::data_dir();
    let weak = std::sync::Arc::downgrade(&push);
    tokio::spawn(async move {
        loop {
            let path = dir.clone();
            let changed = tokio::task::spawn_blocking(move || {
                if !path.join("plugins.sqlite3").is_file() {
                    return Ok(false);
                }
                tick(&mut open(&path)?)
            })
            .await;
            let Some(manager) = weak.upgrade() else { break };
            let delay = match changed {
                Ok(Ok(true)) => {
                    manager.broadcast_plugins_changed();
                    50
                }
                Ok(Ok(false)) => 1000,
                _ => {
                    tracing::warn!("plugin job worker could not access queue");
                    3000
                }
            };
            drop(manager);
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
    })
}

pub(in crate::plugins) fn claim(db: &mut Connection) -> Result<Option<Job>> {
    // A failed process leaves a finite lease. Use an immediate transaction
    // only if there is eligible work, and recheck under the lock.
    const READY: &str = "SELECT id,instance,ticket,attempts,status FROM async_jobs
        WHERE status IN ('queued','running') AND ready<=? ORDER BY ready,rowid LIMIT 1";
    if !db.prepare(READY)?.exists([now()])? {
        return Ok(None);
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let Some((id, instance, ticket, attempts, status)) = tx
        .query_row(READY, [now()], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .optional()?
    else {
        return Ok(None);
    };
    let mut j = Job {
        id,
        instance,
        ticket: serde_json::from_str(&ticket)?,
        attempts,
        lease: fresh(),
    };
    // An external request may already have left the process. Never retry
    // such an ambiguous outcome without a fresh action and approval.
    let uncertain = status == "running" && j.external();
    if !uncertain && attempts < 3 {
        j.attempts += 1;
    }
    tx.execute(
        "UPDATE async_jobs SET status='running',ready=?,lease=?,attempts=? WHERE id=?",
        params![now() + 30, j.lease, j.attempts, j.id],
    )?;
    if uncertain || attempts >= 3 {
        let reason = if uncertain {
            "external outcome unknown"
        } else {
            "worker interrupted"
        };
        j.record_failure(&tx, reason, false)?;
    }
    tx.commit()?;
    Ok(Some(j))
}

impl Job {
    fn external(&self) -> bool {
        self.ticket.route.is_none() && matches!(self.ticket.cap.kind, Kind::Ai | Kind::Http)
    }

    fn record_failure(&self, db: &Connection, reason: &str, retry: bool) -> Result<()> {
        if !self.live(db)? {
            return Ok(());
        }
        let status = if retry && self.attempts < 3 {
            "queued"
        } else {
            "failed"
        };
        db.execute(
            "UPDATE async_jobs SET status=?,error=?,lease=NULL,ready=? WHERE id=?",
            params![status, reason, now() + self.attempts, self.id],
        )?;
        db.execute(
            "INSERT INTO audit VALUES(?,?,?,?,?)",
            params![
                now(),
                "plugin-worker",
                "job.attempt",
                self.id,
                format!("{status}: {reason}")
            ],
        )?;
        Ok(())
    }

    fn run(&self, db: &mut Connection) -> Result<()> {
        let actor = Auth::Job(self).check(db)?;
        let t = &self.ticket;
        if let Some(route) = &t.route {
            let payload = if t.cap.kind == Kind::Schedule {
                &t.input["payload"]
            } else {
                &t.input
            };
            return actions::deliver(
                db,
                self,
                self.instance.clone(),
                route.action.clone(),
                json!({"event":{"id":self.id,"topic":route.topic,"payload":payload}}),
                true,
            );
        }
        if t.cap.kind == Kind::Plugin {
            let (instance, action, write, _) =
                resources::target(db, &actor, &self.instance, &t.cap, Some(&t.input))?;
            return actions::deliver(db, self, instance, action, t.input.clone(), write);
        }
        let response = if self.external() {
            Some(Handle::current().block_on(async {
                let request=tokio::time::timeout(Duration::from_secs(10), resources::network(self,db));
                tokio::pin!(request);
                loop {
                    tokio::select! {
                        result=&mut request=>break result.map_err(|_|Error::Invalid("endpoint timed out"))?,
                        _=tokio::time::sleep(Duration::from_millis(250))=>{ Auth::Job(self).check(db)?; }
                    }
                }
            })?)
        } else {
            None
        };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Auth::Job(self).check(&tx)?;
        let result = match response {
            Some(v) => v,
            None => resources::local(&tx, self)?,
        };
        self.finish(&tx, &result)?;
        tx.commit()?;
        Ok(())
    }
}

pub(in crate::plugins) fn tick(db: &mut Connection) -> Result<bool> {
    if delegation::expire_pending(db)? {
        return Ok(true);
    }
    let Some(j) = claim(db)? else {
        return Ok(false);
    };
    if let Err(e) = j.run(db) {
        let retry = !j.external() && !matches!(e, Error::Denied);
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        j.record_failure(&tx, &e.to_string(), retry)?;
        tx.commit()?;
    }
    Ok(true)
}
