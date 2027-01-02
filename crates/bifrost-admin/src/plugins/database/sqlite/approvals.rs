use super::*;
impl Approvals for Sqlite {
    fn begin_simulation(&self) -> Result<()> {
        self.db.execute_batch("SAVEPOINT simulate")?;
        Ok(())
    }
    fn discard_simulation(&self) -> Result<()> {
        self.db
            .execute_batch("ROLLBACK TO simulate; RELEASE simulate")?;
        Ok(())
    }
    fn staged_documents(&self) -> Result<Vec<(String, String, Option<String>)>> {
        let mut statement = self
            .db
            .prepare("SELECT collection,id,doc FROM changes ORDER BY seq,collection,id")?;
        let result = statement
            .query_map(params![], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn modifies_history(&self, instance: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT EXISTS(SELECT 1 FROM changes c WHERE c.doc IS NULL
                OR EXISTS(SELECT 1 FROM record_rows r WHERE r.instance=? AND r.collection=c.collection AND r.id=c.id))",params![instance],|r|r.get(0))?)
    }
    fn create_approval(
        &self,
        id: &str,
        instance: &str,
        principal: &str,
        key: &str,
        doc: &str,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO approval_requests VALUES(?,?,?,?,?)",
            params![id, instance, principal, key, doc],
        )?)
    }
    fn rotate_approver(&self, epoch: &str) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO approval_owner VALUES(1,?)",
            params![epoch],
        )?)
    }
    fn approver_epoch(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT epoch FROM approval_owner WHERE singleton=1",
                params![],
                |r| r.get(0),
            )
            .optional()?)
    }
    fn approval(&self, instance: &str, id: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .query_row(
                "SELECT doc FROM approval_requests WHERE instance=? AND id=?",
                params![instance, id],
                |r| r.get(0),
            )
            .optional()?)
    }
    fn save_approval(&self, doc: &str, id: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE approval_requests SET doc=? WHERE id=?",
            params![doc, id],
        )?)
    }
    fn approval_page(&self, instance: &str, before: Option<&str>) -> Result<Vec<(String, String)>> {
        let mut statement=self.db.prepare("SELECT id,doc FROM approval_requests WHERE instance=?1
                AND (?2 IS NULL OR rowid < (SELECT rowid FROM approval_requests WHERE instance=?1 AND id=?2))
                ORDER BY rowid DESC LIMIT 50")?;
        let result = statement
            .query_map(params![instance, before], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
}
