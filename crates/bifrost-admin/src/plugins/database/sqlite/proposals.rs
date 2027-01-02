use super::*;

const SELECT_COLUMNS: &str =
    "id, instance, plugin, action, input, summary, principal, provider, member, \
     created_by_role, auth_fingerprint, generation, pinned_revision, idempotency_key, \
     lease_hash, status, message_id, result, created_at, expires_at";

fn decode_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProposalRow> {
    Ok(ProposalRow {
        id: r.get(0)?,
        instance: r.get(1)?,
        plugin: r.get(2)?,
        action: r.get(3)?,
        input: r.get(4)?,
        summary: r.get(5)?,
        principal: r.get(6)?,
        provider: r.get(7)?,
        member: r.get(8)?,
        created_by_role: r.get(9)?,
        auth_fingerprint: r.get(10)?,
        generation: r.get(11)?,
        pinned_revision: r.get(12)?,
        idempotency_key: r.get(13)?,
        lease_hash: r.get(14)?,
        status: r.get(15)?,
        message_id: r.get(16)?,
        result: r.get(17)?,
        created_at: r.get(18)?,
        expires_at: r.get(19)?,
    })
}

impl Proposals for Sqlite {
    fn create_proposal(&self, entry: CreateProposal<'_>) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO write_proposals (
                id, token_hash, code_hash, instance, plugin, action, input, summary,
                principal, provider, member, created_by_role, auth_fingerprint,
                generation, pinned_revision, idempotency_key, lease_hash,
                status, message_id, result, created_at, expires_at
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12, ?13,
                ?14, ?15, ?16, ?17,
                'pending', NULL, NULL, ?18, ?19
            )",
            params![
                entry.id,
                entry.token_hash,
                entry.code_hash,
                entry.instance,
                entry.plugin,
                entry.action,
                entry.input,
                entry.summary,
                entry.principal,
                entry.provider,
                entry.member,
                entry.created_by_role,
                entry.auth_fingerprint,
                entry.generation,
                entry.pinned_revision,
                entry.idempotency_key,
                entry.lease_hash,
                entry.created_at,
                entry.expires_at,
            ],
        )?)
    }

    fn proposal_by_id(&self, id: &str) -> Result<Option<ProposalRow>> {
        let sql = format!("SELECT {SELECT_COLUMNS} FROM write_proposals WHERE id=?1");
        Ok(self
            .db
            .query_row(&sql, params![id], decode_row)
            .optional()?)
    }

    fn proposal_by_token_hash(&self, token_hash: &str) -> Result<Option<ProposalRow>> {
        let sql = format!("SELECT {SELECT_COLUMNS} FROM write_proposals WHERE token_hash=?1");
        Ok(self
            .db
            .query_row(&sql, params![token_hash], decode_row)
            .optional()?)
    }

    fn proposal_by_code_hash(&self, code_hash: &str) -> Result<Option<ProposalRow>> {
        let sql = format!("SELECT {SELECT_COLUMNS} FROM write_proposals WHERE code_hash=?1");
        Ok(self
            .db
            .query_row(&sql, params![code_hash], decode_row)
            .optional()?)
    }

    fn list_proposals(&self, principal: &str, instance: Option<&str>) -> Result<Vec<ProposalRow>> {
        let sql = format!(
            "SELECT {SELECT_COLUMNS} FROM write_proposals \
             WHERE principal=?1 AND (?2 IS NULL OR instance=?2) \
             ORDER BY created_at DESC, id DESC LIMIT 50"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt
            .query_map(params![principal, instance], decode_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn pending_proposal_count(&self, principal: &str, now: i64) -> Result<usize> {
        let count: i64 = self.db.query_row(
            "SELECT COUNT(*) FROM write_proposals WHERE principal=?1 AND status='pending' AND expires_at>?2",
            params![principal, now],
            |r| r.get(0),
        )?;
        Ok(count.max(0) as usize)
    }

    fn rotate_proposal_code(&self, id: &str, code_hash: &str, now: i64) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE write_proposals SET code_hash=?2 WHERE id=?1 AND status='pending' AND expires_at>?3",
            params![id, code_hash, now],
        )?)
    }

    fn mark_proposal_delivered(&self, id: &str, message_id: &str, now: i64) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE write_proposals SET message_id=?2 WHERE id=?1 AND status='pending' AND message_id IS NULL AND expires_at>?3",
            params![id, message_id, now],
        )?)
    }

    fn begin_proposal_execution(&self, id: &str, now: i64) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE write_proposals SET status='executing' WHERE id=?1 AND status='pending' AND expires_at>?2",
            params![id, now],
        )?)
    }

    fn finish_proposal(&self, id: &str, status: &str, result: Option<&str>) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE write_proposals SET status=?2, result=?3 WHERE id=?1 AND status='executing'",
            params![id, status, result],
        )?)
    }

    fn cancel_proposal(&self, id: &str, now: i64) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE write_proposals SET status='cancelled' WHERE id=?1 AND status='pending' AND expires_at>?2",
            params![id, now],
        )?)
    }

    fn expire_proposals(&self, now: i64) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE write_proposals SET status='expired' WHERE status='pending' AND expires_at<=?1",
            params![now],
        )?)
    }
}
