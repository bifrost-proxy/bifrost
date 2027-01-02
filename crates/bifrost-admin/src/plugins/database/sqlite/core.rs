use super::*;
impl Core for Sqlite {
    fn approval_by_key(
        &self,
        instance: &str,
        principal: &str,
        key: &str,
    ) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT doc FROM approval_requests WHERE instance=? AND principal=? AND opkey=?",
                params![instance, principal, key],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn app_session(&self, credential: &str) -> Result<Option<AppSessionRow>> {
        Ok(self.db.query_row("SELECT plugin,generation,instance,issuer,source FROM app_sessions WHERE credential=?",params![credential],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?)
    }
    fn credential_live(&self, digest: &str, now: i64) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM credentials WHERE hash=? AND expires>?)",
            params![digest, now],
            |r| r.get(0),
        )?)
    }
    fn credential(&self, digest: &str, now: i64) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT actor FROM credentials WHERE hash=? AND expires>?",
                params![digest, now],
                |r| r.get(0),
            )
            .optional()?)
    }
    fn instance(&self, id: &str) -> Result<Option<(String, String, i64)>> {
        Ok(self
            .db
            .query_row(
                "SELECT plugin,state,revision FROM instances WHERE instance=?",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }
    fn generation(&self, plugin: &str) -> Result<String> {
        Ok(self.db.query_row(
            "SELECT generation FROM definitions WHERE plugin=? AND enabled=1",
            params![plugin],
            |r| r.get(0),
        )?)
    }
    fn receipt(
        &self,
        instance: &str,
        principal: &str,
        key: &str,
    ) -> Result<Option<(String, String)>> {
        Ok(self.db.query_row("SELECT fingerprint,receipt FROM receipts WHERE instance=?1 AND actor=?2 AND key=?3",params![instance,principal,key],|r|Ok((r.get(0)?,r.get(1)?))).optional()?)
    }
    fn advance_instance(&self, state: &str, instance: &str, revision: i64) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE instances SET state=?,revision=revision+1 WHERE instance=? AND revision=?",
            params![state, instance, revision],
        )?)
    }
    fn save_receipt(
        &self,
        instance: &str,
        principal: &str,
        key: Option<&str>,
        fingerprint: &str,
        receipt: &str,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO receipts VALUES(?,?,?,?,?)",
            params![instance, principal, key, fingerprint, receipt],
        )?)
    }
    fn audit(
        &self,
        now: i64,
        actor: &str,
        verb: &str,
        target: &str,
        outcome: &str,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO audit VALUES(?,?,?,?,?)",
            params![now, actor, verb, target, outcome],
        )?)
    }
    fn package(&self, plugin: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT package FROM definitions WHERE plugin=? AND enabled=1",
                params![plugin],
                |r| r.get(0),
            )
            .optional()?)
    }
    fn member_grant(
        &self,
        provider: &str,
        member: &str,
        instance: &str,
    ) -> Result<Option<MemberGrantRow>> {
        Ok(self
            .db
            .query_row(
                &format!("{GRANTS} WHERE instance=?3"),
                params![provider, member, instance],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?)
    }
    fn member_role(&self, provider: &str, member: &str, instance: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT m.role FROM identity_bindings b
                 JOIN identity_members m USING(space,subject)
                 JOIN instances i USING(space)
                 WHERE b.provider=?1 AND b.member=?2 AND i.instance=?3",
                params![provider, member, instance],
                |r| r.get(0),
            )
            .optional()?)
    }
}
