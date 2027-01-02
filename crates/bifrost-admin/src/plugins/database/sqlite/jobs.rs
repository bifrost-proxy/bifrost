use super::*;
const READY: &str = "SELECT id,instance,ticket,attempts,status FROM async_jobs
        WHERE status IN ('queued','running') AND ready<=? ORDER BY ready,rowid LIMIT 1";
fn metadata(r: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<Value> {
    let Some(root) = r.get::<_, Option<String>>(offset)? else {
        return Ok(Value::Null);
    };
    Ok(
        json!({"root":root, "role":"manager","member":r.get::<_,String>(offset+1)?,
        "expires":r.get::<_,i64>(offset+2)?, "revoked":r.get::<_,bool>(offset+3)?}),
    )
}

impl Jobs for Sqlite {
    fn subscriptions(&self, instance: &str, epoch: &str) -> Result<Vec<Value>> {
        let mut statement=self.db.prepare("SELECT topic,action FROM async_subscriptions WHERE instance=? AND epoch=? ORDER BY topic")?;
        let result = statement
            .query_map(params![instance, epoch], |r| {
                Ok(json!({"topic":r.get::<_,String>(0)?,"action":r.get::<_,String>(1)?}))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn subscribe(
        &self,
        instance: &str,
        topic: &str,
        action: &str,
        epoch: &str,
        subscription: &str,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO async_subscriptions VALUES(?,?,?,?,?)",
            params![instance, topic, action, epoch, subscription],
        )?)
    }
    fn unsubscribe(&self, instance: &str, topic: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM async_subscriptions WHERE instance=? AND topic=?",
            params![instance, topic],
        )?)
    }
    fn expire_previews(&self, now: i64) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM async_previews WHERE expires<=?", params![now])?)
    }
    fn save_preview(
        &self,
        nonce: &str,
        instance: &str,
        subject: &str,
        expires: i64,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO async_previews VALUES(?,?,?,?)",
            params![nonce, instance, subject, expires],
        )?)
    }
    fn consume_preview(
        &self,
        instance: &str,
        subject: &str,
        nonce: &str,
        now: i64,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM async_previews WHERE instance=? AND subject=? AND nonce=? AND expires>?",
            params![instance, subject, nonce, now],
        )?)
    }
    fn recent_jobs(&self, instance: &str) -> Result<Vec<Value>> {
        let mut statement=self.db.prepare("SELECT j.id,j.capability,j.status,j.created,j.due,j.attempts,j.error,d.root,d.member,d.expires,d.revoked
        FROM async_jobs j LEFT JOIN async_delegations d ON d.job=j.id WHERE j.instance=?
        ORDER BY CASE WHEN status IN ('pending','queued','running') THEN 0 ELSE 1 END,j.created DESC,j.rowid DESC LIMIT 200")?;
        let result=statement.query_map(params![instance],|r| {
            Ok(
                json!({"id":r.get::<_,String>(0)?,"capability":r.get::<_,String>(1)?,
        "status":r.get::<_,String>(2)?,"created":r.get::<_,i64>(3)?,"due":r.get::<_,i64>(4)?,
        "attempts":r.get::<_,i64>(5)?,"delegation":metadata(r,7)?,"error":r.get::<_,Option<String>>(6)?}),
            )
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn inbox(&self, instance: &str) -> Result<Vec<Value>> {
        let mut statement=self.db.prepare("SELECT id,message,created FROM async_inbox WHERE instance=? ORDER BY rowid DESC LIMIT 30")?;
        let result = statement
            .query_map(params![instance], |r| {
                Ok(json!({
                    "id": r.get::<_,String>(0)?,
                    "message": r.get::<_,String>(1)?,
                    "created": r.get::<_,i64>(2)?
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn grant_capability(
        &self,
        instance: &str,
        capability: &str,
        epoch: &str,
        grant: &str,
        target_epoch: &str,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO async_grants VALUES(?,?,?,?,?)",
            params![instance, capability, epoch, grant, target_epoch],
        )?)
    }
    fn drop_previews(&self, instance: &str, prefix: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM async_previews WHERE instance=?1 AND substr(subject,1,length(?2))=?2",
            params![instance, prefix],
        )?)
    }
    fn revoke_delegations(&self, instance: &str, capability: &str) -> Result<usize> {
        Ok(self.db.execute("UPDATE async_delegations SET revoked=1 WHERE job IN (SELECT id FROM async_jobs WHERE instance=? AND capability=? AND status IN ('pending','queued','running'))",params![instance,capability])?)
    }
    fn revoke_capability(&self, instance: &str, capability: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM async_grants WHERE instance=? AND capability=?",
            params![instance, capability],
        )?)
    }
    fn clear_previews(&self, instance: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM async_previews WHERE instance=?",
            params![instance],
        )?)
    }
    fn cancel_grant_jobs(&self, instance: &str, capability: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE async_jobs SET status='cancelled',error='grant revoked',lease=NULL
                WHERE instance=? AND capability=? AND status IN ('pending','queued','running')",
            params![instance, capability],
        )?)
    }
    fn cancel_job(&self, instance: &str, job: &str) -> Result<usize> {
        Ok(self.db.execute("UPDATE async_jobs SET status='cancelled',lease=NULL WHERE instance=? AND id=? AND status IN ('pending','queued','running')",params![instance,job])?)
    }
    fn job_details(&self, instance: &str, job: &str) -> Result<Option<JobDetailsRow>> {
        Ok(self.db.query_row("SELECT ticket,status,attempts,result,error,due FROM async_jobs WHERE instance=? AND id=?",params![instance,job],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?)
    }
    fn queue_job(&self, job: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE async_jobs SET status='queued' WHERE id=?",
            params![job],
        )?)
    }
    fn clear_limit(&self, instance: &str, capability: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM async_delegation_limits WHERE instance=? AND capability=?",
            params![instance, capability],
        )?)
    }
    fn set_limit(
        &self,
        instance: &str,
        capability: &str,
        grant: &str,
        seconds: i64,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO async_delegation_limits VALUES(?,?,?,?)",
            params![instance, capability, grant, seconds],
        )?)
    }
    fn delegation_seconds(&self, grant: &str) -> Result<Option<i64>> {
        Ok(self
            .db
            .query_row(
                "SELECT seconds FROM async_delegation_limits WHERE grant_id=?",
                params![grant],
                |r| r.get(0),
            )
            .optional()?)
    }
    fn delegate(
        &self,
        job: &str,
        root: &str,
        member: &str,
        expires: i64,
        scope: &str,
        fingerprint: &str,
    ) -> Result<usize> {
        Ok(self.db.execute("INSERT INTO async_delegations(job,root,member,expires,scope,fingerprint) VALUES(?,?,?,?,?,?)",params![job,root,member,expires,scope,fingerprint])?)
    }
    fn live_delegation(&self, job: &str, now: i64) -> Result<Option<LiveDelegationRow>> {
        Ok(self
            .db
            .query_row(
                "SELECT root,member,expires,scope,fingerprint FROM async_delegations
             WHERE job=? AND revoked=0 AND expires>?",
                params![job, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?)
    }
    fn delegation_info(&self, job: &str) -> Result<Option<Value>> {
        Ok(self
            .db
            .query_row(
                "SELECT root,member,expires,revoked FROM async_delegations WHERE job=?",
                params![job],
                |r| metadata(r, 0),
            )
            .optional()?)
    }
    fn expired_job(&self, now: i64) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT j.id FROM async_jobs j JOIN async_delegations d ON d.job=j.id
        WHERE j.status='pending' AND d.expires<=? LIMIT 1",
                params![now],
                |r| r.get(0),
            )
            .optional()?)
    }
    fn fail_expired(&self, job: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE async_jobs SET status='failed',error='delegation expired'
         WHERE id=? AND status='pending'",
            params![job],
        )?)
    }
    fn record_expiry(&self, now: i64, job: &str) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO audit VALUES(?,'plugin-worker','job.expired',?,'delegation expired')",
            params![now, job],
        )?)
    }
    fn delegation_root(&self, instance: &str, job: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT root FROM async_delegations d JOIN async_jobs j ON j.id=d.job
        WHERE j.instance=? AND d.job=? AND d.revoked=0",
                params![instance, job],
                |r| r.get(0),
            )
            .optional()?)
    }
    fn cancel_delegated(&self, root: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE async_jobs SET status='cancelled',lease=NULL,error='delegation revoked'
         WHERE id IN (SELECT job FROM async_delegations WHERE root=?)
           AND status IN ('pending','queued','running')",
            params![root],
        )?)
    }
    fn revoke_root(&self, root: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE async_delegations SET revoked=1 WHERE root=?",
            params![root],
        )?)
    }
    fn subscription(
        &self,
        instance: &str,
        epoch: &str,
        topic: &str,
    ) -> Result<Option<(String, String)>> {
        Ok(self.db.query_row("SELECT action,subscription FROM async_subscriptions WHERE instance=? AND epoch=? AND topic=?",params![instance,epoch,topic],|r|Ok((r.get(0)?,r.get(1)?))).optional()?)
    }
    fn capability_grant(
        &self,
        instance: &str,
        capability: &str,
        epoch: &str,
    ) -> Result<Option<(String, String)>> {
        Ok(self.db.query_row("SELECT grant_id,target_epoch FROM async_grants WHERE instance=? AND capability=? AND epoch=?",params![instance,capability,epoch],|r|Ok((r.get(0)?,r.get(1)?))).optional()?)
    }
    fn lease_valid(&self, id: &str, lease: &str, now: i64) -> Result<bool> {
        Ok(self.db.query_row("SELECT EXISTS(SELECT 1 FROM async_jobs WHERE id=? AND status='running' AND lease=? AND ready>?)",params![id,lease,now],|r|r.get(0))?)
    }
    fn has_delegation(&self, job: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM async_delegations WHERE job=?)",
            params![job],
            |r| r.get(0),
        )?)
    }
    fn complete_job(&self, result: &str, job: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE async_jobs SET status='succeeded',result=?,error=NULL,lease=NULL WHERE id=?",
            params![result, job],
        )?)
    }
    fn enqueue(&self, entry: Enqueue<'_>) -> Result<usize> {
        Ok(self.db.execute("INSERT INTO async_jobs(id,instance,capability,ticket,created,status,due,ready) VALUES(?,?,?,?,?,?,?7,?7)",params![entry.job,entry.instance,entry.capability,entry.ticket,entry.created,entry.status,entry.due])?)
    }
    fn check_quota(&self, instance: &str, since: i64) -> Result<bool> {
        Ok(self.db.query_row("SELECT (SELECT count(*) FROM async_jobs WHERE instance=? AND created>?)<=60
         AND (SELECT count(*) FROM async_jobs WHERE instance=?1 AND status IN ('queued','pending','running'))<=128",params![instance,since],|r|r.get(0))?)
    }
    fn same_space(&self, source: &str, target: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM instances a JOIN instances b USING(space)
        WHERE a.instance=? AND b.instance=?)",
            params![source, target],
            |r| r.get(0),
        )?)
    }
    fn notify(&self, job: &str, instance: &str, message: &str, created: i64) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO async_inbox VALUES(?,?,?,?)",
            params![job, instance, message, created],
        )?)
    }
    fn save_file(&self, instance: &str, path: &str, content: Option<&str>) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO async_files VALUES(?,?,?)",
            params![instance, path, content],
        )?)
    }
    fn delete_file(&self, instance: &str, path: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM async_files WHERE instance=? AND path=?",
            params![instance, path],
        )?)
    }
    fn file_content(&self, instance: &str, path: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT content FROM async_files WHERE instance=? AND path=?",
                params![instance, path],
                |r| r.get(0),
            )
            .optional()?)
    }
    fn work_ready(&self, now: i64) -> Result<bool> {
        Ok(self.db.prepare(READY)?.exists([now])?)
    }
    fn next_job(&self, now: i64) -> Result<Option<NextJobRow>> {
        Ok(self
            .db
            .query_row(READY, params![now], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .optional()?)
    }
    fn take_lease(&self, ready: i64, lease: &str, attempts: i64, job: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE async_jobs SET status='running',ready=?,lease=?,attempts=? WHERE id=?",
            params![ready, lease, attempts, job],
        )?)
    }
    fn finish_attempt(&self, status: &str, reason: &str, ready: i64, job: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE async_jobs SET status=?,error=?,lease=NULL,ready=? WHERE id=?",
            params![status, reason, ready, job],
        )?)
    }
}
