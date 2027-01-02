use super::*;
pub(super) const GRANTS: &str =
    "SELECT * FROM (SELECT b.binding,m.epoch,i.instance,m.principal,COALESCE(o.permissions,r.permissions),r.permissions,d.manifest
    FROM identity_bindings b JOIN identity_members m USING(space,subject)
    JOIN identity_roles r USING(space,role) JOIN instances i USING(space,plugin)
    JOIN definitions d USING(plugin)
    LEFT JOIN identity_overrides o USING(space,subject,instance)
    WHERE d.enabled=1 AND b.provider=?1 AND b.member=?2 AND COALESCE(o.permissions,r.permissions)<>'[]'
    UNION ALL
    SELECT mount,mount,i.instance,mount,a.permissions,a.permissions,d.manifest
    FROM mounts a JOIN instances i USING(instance) JOIN definitions d USING(plugin)
    WHERE d.enabled=1 AND a.provider=?1 AND a.member=?2)";

impl Accounts for Sqlite {
    fn eligible_members(&self, instance: &str) -> Result<Vec<(String, String, String)>> {
        let mut statement = self.db.prepare(
            "SELECT m.subject,m.epoch,COALESCE(o.permissions,r.permissions)
        FROM instances i JOIN identity_roles r USING(space,plugin)
        JOIN identity_members m USING(space,role)
        LEFT JOIN identity_overrides o USING(space,subject,instance)
        WHERE i.instance=? AND NOT EXISTS(SELECT 1 FROM identity_bindings b
            WHERE b.space=m.space AND b.subject=m.subject) ORDER BY m.subject",
        )?;
        let result = statement
            .query_map(params![instance], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn offer_invite(&self, entry: OfferInvite<'_>) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO app_invites VALUES(?,?,?,?,?,?,?,?)",
            params![
                entry.id,
                entry.digest,
                entry.instance,
                entry.subject,
                entry.epoch,
                entry.witness,
                entry.generation,
                entry.expires
            ],
        )?)
    }
    fn consume_invite(&self, digest: &str, now: i64) -> Result<Option<ConsumeInviteRow>> {
        Ok(self.db.query_row("DELETE FROM app_invites WHERE digest=? AND expires>? RETURNING instance,subject,epoch,issuer,generation",params![digest,now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?)
    }
    fn bind_app(
        &self,
        binding: &str,
        subject: &str,
        member: &str,
        instance: &str,
    ) -> Result<usize> {
        Ok(self.db.execute("INSERT INTO identity_bindings SELECT ?,space,?,'app.local',? FROM instances WHERE instance=?",params![binding,subject,member,instance])?)
    }
    fn plugin_instances(&self, plugin: &str) -> Result<Vec<String>> {
        let mut statement = self
            .db
            .prepare("SELECT instance FROM instances WHERE plugin=?")?;
        let result = statement
            .query_map(params![plugin], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn devices(&self, instance: &str) -> Result<Vec<DevicesRow>> {
        let mut statement=self.db.prepare("SELECT a.id,a.subject,a.expires,c.actor,a.binding FROM app_sessions a JOIN credentials c ON c.hash=a.credential WHERE a.instance=? ORDER BY a.expires DESC")?;
        let result = statement
            .query_map(params![instance], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn invitations(&self, instance: &str) -> Result<Vec<(String, String, i64)>> {
        let mut statement = self
            .db
            .prepare("SELECT id,subject,expires FROM app_invites WHERE instance=?")?;
        let result = statement
            .query_map(params![instance], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn revoke_session(&self, credential: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM app_sessions WHERE credential=?",
            params![credential],
        )?)
    }
    fn session_counts(&self, plugin: &str, instance: &str) -> Result<(usize, usize, usize, usize)> {
        Ok(self.db.query_row(
            "SELECT count(*),
                count(*) FILTER (WHERE plugin=?1),
                count(*) FILTER (WHERE instance IN (
                    SELECT i2.instance FROM instances i1
                    JOIN instances i2 ON i2.space=i1.space
                    WHERE i1.instance=?2
                )),
                count(*) FILTER (WHERE instance=?2)
             FROM app_sessions",
            params![plugin, instance],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?)
    }
    fn issue_credential(&self, digest: &str, actor: &str, expiry: i64) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO credentials VALUES(?,?,?)",
            params![digest, actor, expiry],
        )?)
    }
    fn register_session(&self, entry: RegisterSession<'_>) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO app_sessions VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![
                entry.id,
                entry.credential,
                entry.plugin,
                entry.generation,
                entry.instance,
                entry.subject,
                entry.binding,
                entry.issuer,
                entry.source,
                entry.expires
            ],
        )?)
    }
    fn resume_session(&self, credential: &str, plugin: &str) -> Result<Option<Value>> {
        Ok(self
            .db
            .query_row(
                "SELECT id,expires FROM app_sessions WHERE credential=? AND plugin=?",
                params![credential, plugin],
                |r| Ok(json!({"id":r.get::<_,String>(0)?,"expires":r.get::<_,i64>(1)?})),
            )
            .optional()?)
    }
    fn session_matches(&self, session: &str, credential: &str, plugin: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM app_sessions WHERE id=? AND credential=? AND plugin=?)",
            params![session, credential, plugin],
            |r| r.get(0),
        )?)
    }
    fn close_session(&self, id: &str) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM app_sessions WHERE id=?", params![id])?)
    }
    fn revoke_device(&self, instance: &str, id: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM app_sessions WHERE instance=? AND id=?",
            params![instance, id],
        )?)
    }
    fn cancel_invite(&self, instance: &str, id: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM app_invites WHERE instance=? AND id=?",
            params![instance, id],
        )?)
    }
    fn expire_invites(&self, now: i64) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM app_invites WHERE expires<=?", params![now])?)
    }
    fn expire_sessions(&self, now: i64) -> Result<usize> {
        Ok(self.db.execute("DELETE FROM app_sessions WHERE expires<=? OR NOT EXISTS (SELECT 1 FROM credentials WHERE hash=app_sessions.credential)",params![now])?)
    }
    fn mark_delivered(&self, message: &str, batch: &str, now: i64) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE channel_choices SET message=? WHERE batch=? AND message IS NULL AND expires>?",
            params![message, batch, now],
        )?)
    }
    fn prune_choices(&self, binding: &str, now: i64) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM channel_choices WHERE binding=? OR expires<=?",
            params![binding, now],
        )?)
    }
    fn offer_choice(&self, entry: OfferChoice<'_>) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO channel_choices VALUES(?,?,?,?,?,?,?,?,NULL)",
            params![
                entry.code,
                entry.binding,
                entry.instance,
                entry.stamp,
                entry.batch,
                entry.verb,
                entry.data,
                entry.expires
            ],
        )?)
    }
    fn channel_choice(
        &self,
        code: &str,
        binding: &str,
        now: i64,
        card: Option<&str>,
        verb: &str,
    ) -> Result<(String, String, String, String)> {
        Ok(self.db.query_row("SELECT batch,instance,stamp,data FROM channel_choices WHERE code=? AND binding=? AND expires>? AND message IS NOT NULL AND (?4 IS NULL OR message=?4) AND (?5='' OR verb=?5)",params![code,binding,now,card,verb],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?)
    }
    fn consume_choices(&self, batch: &str) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM channel_choices WHERE batch=?", params![batch])?)
    }
    fn select_reply(&self, selection: &str, digest: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE credentials SET actor=json_set(actor,'$.selection',json(?)) WHERE hash=?",
            params![selection, digest],
        )?)
    }
    fn reply_selection(&self, digest: &str) -> Result<String> {
        Ok(self.db.query_row(
            "SELECT json_extract(actor,'$.selection') FROM credentials WHERE hash=?",
            params![digest],
            |r| r.get(0),
        )?)
    }
    fn reply_reference(&self, digest: &str) -> Result<String> {
        Ok(self.db.query_row(
            "SELECT json_extract(actor,'$.selection.reference') FROM credentials WHERE hash=?",
            params![digest],
            |r| r.get(0),
        )?)
    }
    fn initialized(&self) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT EXISTS(SELECT 1 FROM credentials)", params![], |r| {
                r.get(0)
            })?)
    }
    fn expire_credentials(&self, now: i64) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM credentials WHERE expires<=?", params![now])?)
    }
    fn catalog_instances(&self) -> Result<Vec<Value>> {
        let mut statement = self.db.prepare(
            "SELECT instance,space,i.plugin,revision,title,enabled,generation
        FROM instances i JOIN definitions d ON i.plugin=d.plugin
        WHERE package IS NOT NULL ORDER BY instance",
        )?;
        let result = statement
            .query_map(params![], |r| {
                Ok(json!({
                    "id":r.get::<_,String>(0)?,"space":r.get::<_,String>(1)?,
                    "plugin":r.get::<_,String>(2)?,"revision":r.get::<_,i64>(3)?,
                    "title":r.get::<_,String>(4)?,"enabled":r.get::<_,bool>(5)?,
                    "generation":r.get::<_,String>(6)?
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn catalog_plugins(&self) -> Result<Vec<Value>> {
        let mut statement = self.db.prepare(
            "SELECT plugin,title,manifest,enabled FROM definitions
             WHERE package IS NOT NULL ORDER BY plugin",
        )?;
        let result = statement
            .query_map(params![], |r| {
                let text: String = r.get(2)?;
                let m: Value = serde_json::from_str(&text).unwrap_or_default();
                Ok(json!({
                    "id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,
                    "version":m["version"],"kind":m.get("kind").cloned().unwrap_or_else(|| json!("app")),
                    "scope":m.get("scope").cloned().unwrap_or_else(|| if m.get("kind").and_then(Value::as_str) == Some("skill_pack") { json!("global") } else { json!("instance") }),
                    "permissions":m["permissions"],
                    "mounts":m["mounts"],"enabled":r.get::<_,bool>(3)?
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn catalog_mounts(&self) -> Result<Vec<Value>> {
        let mut statement = self.db.prepare(
            "SELECT mount,instance,provider,member,permissions FROM mounts ORDER BY instance",
        )?;
        let result=statement.query_map(params![],|r| Ok(json!({
                "id":r.get::<_,String>(0)?,"instance":r.get::<_,String>(1)?,
                "provider":r.get::<_,String>(2)?,"member":r.get::<_,String>(3)?,
                "permissions":serde_json::from_str::<Value>(&r.get::<_,String>(4)?).unwrap_or_default()
            })))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn revoke_credential(&self, digest: &str) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM credentials WHERE hash=?", params![digest])?)
    }
    fn credential_expiry(&self, digest: &str) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT expires FROM credentials WHERE hash=?",
            params![digest],
            |r| r.get(0),
        )?)
    }
    fn list_roles(&self) -> Result<Vec<Value>> {
        let mut statement = self
            .db
            .prepare("SELECT space,role,plugin,permissions FROM identity_roles ORDER BY 1,2,3")?;
        let result=statement.query_map(params![],|r| {
            Ok(json!({
                "space":r.get::<_,String>(0)?, "role":r.get::<_,String>(1)?, "plugin":r.get::<_,String>(2)?,
                "permissions":serde_json::from_str::<Value>(&r.get::<_,String>(3)?).unwrap_or_default()
            }))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn list_members(&self) -> Result<Vec<Value>> {
        let mut statement = self
            .db
            .prepare("SELECT space,subject,role FROM identity_members ORDER BY 1,2")?;
        let result=statement.query_map(params![],|r| {
            Ok(json!({
                "space":r.get::<_,String>(0)?, "subject":r.get::<_,String>(1)?, "role":r.get::<_,String>(2)?
            }))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn list_bindings(&self) -> Result<Vec<Value>> {
        let mut statement = self.db.prepare(
            "SELECT space,subject,provider,member,binding FROM identity_bindings ORDER BY 1,2,3",
        )?;
        let result=statement.query_map(params![],|r| {
            Ok(json!({
                "space":r.get::<_,String>(0)?, "subject":r.get::<_,String>(1)?, "provider":r.get::<_,String>(2)?,
                "member":r.get::<_,String>(3)?, "binding":r.get::<_,String>(4)?
            }))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn list_overrides(&self) -> Result<Vec<Value>> {
        let mut statement = self.db.prepare(
            "SELECT space,subject,instance,permissions FROM identity_overrides ORDER BY 1,2,3",
        )?;
        let result=statement.query_map(params![],|r| {
            Ok(json!({
                "space":r.get::<_,String>(0)?, "subject":r.get::<_,String>(1)?, "instance":r.get::<_,String>(2)?,
                "permissions":serde_json::from_str::<Value>(&r.get::<_,String>(3)?).unwrap_or_default()
            }))
        })?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn deny_role_overrides(&self, space: &str, role: &str, plugin: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE identity_overrides SET permissions='[]' WHERE space=?1 AND subject IN
        (SELECT subject FROM identity_members WHERE space=?1 AND role=?2)
        AND instance IN (SELECT instance FROM instances WHERE plugin=?3)",
            params![space, role, plugin],
        )?)
    }
    fn invalidate_role(&self, epoch: &str, space: &str, role: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE identity_members SET epoch=? WHERE space=? AND role=?",
            params![epoch, space, role],
        )?)
    }
    fn invalidate_plugin(&self, epoch: &str, plugin: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE identity_members SET epoch=? WHERE (space,role) IN
        (SELECT space,role FROM identity_roles WHERE plugin=?)",
            params![epoch, plugin],
        )?)
    }
    fn deny_plugin_overrides(&self, plugin: &str) -> Result<usize> {
        Ok(self.db.execute("UPDATE identity_overrides SET permissions='[]' WHERE instance IN (SELECT instance FROM instances WHERE plugin=?)",params![plugin])?)
    }
    fn drop_roles(&self, plugin: &str) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM identity_roles WHERE plugin=?", params![plugin])?)
    }
    fn binding_conflicts(&self, instance: &str, provider: &str, member: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_bindings b JOIN instances i USING(space)
        WHERE i.instance=? AND b.provider=? AND b.member=?)",
            params![instance, provider, member],
            |r| r.get(0),
        )?)
    }
    fn identity_taken(&self, space: &str, provider: &str, member: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT EXISTS(SELECT 1 FROM identity_bindings WHERE space=?1 AND provider=?2 AND member=?3
        UNION ALL SELECT 1 FROM mounts m JOIN instances i USING(instance) WHERE i.space=?1 AND m.provider=?2 AND m.member=?3)",params![space,provider,member],|r|r.get(0))?)
    }
    fn expire_challenges(&self, now: i64) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM identity_pending WHERE expires<=?",
            params![now],
        )?)
    }
    fn space_contains(&self, space: &str, plugin: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM instances WHERE space=? AND plugin=?)",
            params![space, plugin],
            |r| r.get(0),
        )?)
    }
    fn set_role(&self, space: &str, role: &str, plugin: &str, permissions: &str) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO identity_roles VALUES(?,?,?,?)",
            params![space, role, plugin, permissions],
        )?)
    }
    fn drop_role(&self, space: &str, role: &str, plugin: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM identity_roles WHERE space=? AND role=? AND plugin=?",
            params![space, role, plugin],
        )?)
    }
    fn has_role(&self, space: &str, role: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM identity_roles WHERE space=? AND role=?)",
            params![space, role],
            |r| r.get(0),
        )?)
    }
    fn assign_role(
        &self,
        space: &str,
        subject: &str,
        role: &str,
        principal: &str,
        epoch: &str,
    ) -> Result<usize> {
        Ok(self.db.execute("INSERT INTO identity_members VALUES(?,?,?,?,?) ON CONFLICT(space,subject) DO UPDATE SET role=excluded.role,epoch=excluded.epoch",params![space,subject,role,principal,epoch])?)
    }
    fn deny_overrides(&self, space: &str, subject: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE identity_overrides SET permissions='[]' WHERE space=? AND subject=?",
            params![space, subject],
        )?)
    }
    fn remove_member(&self, space: &str, subject: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM identity_members WHERE space=? AND subject=?",
            params![space, subject],
        )?)
    }
    fn remove_bindings(&self, space: &str, subject: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM identity_bindings WHERE space=? AND subject=?",
            params![space, subject],
        )?)
    }
    fn remove_challenges(&self, space: &str, subject: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM identity_pending WHERE space=? AND subject=?",
            params![space, subject],
        )?)
    }
    fn remove_overrides(&self, space: &str, subject: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM identity_overrides WHERE space=? AND subject=?",
            params![space, subject],
        )?)
    }
    fn membership(&self, space: &str, subject: &str) -> Result<Option<(String, String)>> {
        Ok(self
            .db
            .query_row(
                "SELECT role,epoch FROM identity_members WHERE space=? AND subject=?",
                params![space, subject],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }
    fn challenge(&self, entry: Challenge<'_>) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO identity_pending VALUES(?,?,?,?,?,?,?)",
            params![
                entry.id,
                entry.space,
                entry.subject,
                entry.provider,
                entry.member,
                entry.epoch,
                entry.expires
            ],
        )?)
    }
    fn pending_binding(
        &self,
        challenge: &str,
        now: i64,
    ) -> Result<Option<(String, String, String, String)>> {
        Ok(self
            .db
            .query_row(
                "SELECT p.space,p.subject,p.provider,p.member FROM identity_pending p
                JOIN identity_members m USING(space,subject,epoch) WHERE challenge=? AND expires>?",
                params![challenge, now],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?)
    }
    fn consume_challenge(&self, challenge: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM identity_pending WHERE challenge=?",
            params![challenge],
        )?)
    }
    fn bind_member(
        &self,
        binding: &str,
        space: &str,
        subject: &str,
        provider: &str,
        member: &str,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO identity_bindings VALUES(?,?,?,?,?)",
            params![binding, space, subject, provider, member],
        )?)
    }
    fn unbind(&self, binding: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM identity_bindings WHERE binding=?",
            params![binding],
        )?)
    }
    fn subject_plugin(&self, space: &str, subject: &str, instance: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT i.plugin FROM instances i JOIN identity_roles r USING(space,plugin)
                JOIN identity_members m USING(space,role) WHERE i.space=? AND m.subject=? AND i.instance=?",params![space,subject,instance],|r|r.get(0)).optional()?)
    }
    fn set_override(
        &self,
        space: &str,
        subject: &str,
        instance: &str,
        permissions: &str,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO identity_overrides VALUES(?,?,?,?)",
            params![space, subject, instance, permissions],
        )?)
    }
    fn clear_override(&self, space: &str, subject: &str, instance: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM identity_overrides WHERE space=? AND subject=? AND instance=?",
            params![space, subject, instance],
        )?)
    }
    fn invalidate_member(&self, epoch: &str, space: &str, subject: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE identity_members SET epoch=? WHERE space=? AND subject=?",
            params![epoch, space, subject],
        )?)
    }
    fn space_capacity(&self) -> Result<bool> {
        Ok(self.db.query_row("SELECT (SELECT COUNT(*) FROM identity_members)<=512
        AND (SELECT COUNT(*) FROM identity_pending)<=512 AND (SELECT COUNT(*) FROM identity_bindings)<=1024
        AND (SELECT COUNT(*) FROM identity_roles)<=512 AND (SELECT COUNT(*) FROM identity_overrides)<=1024",params![],|r|r.get(0))?)
    }
    fn purge_space_credentials(&self) -> Result<usize> {
        Ok(self.db.execute("DELETE FROM credentials WHERE json_extract(actor,'$.role')='space'
        AND NOT EXISTS(SELECT 1 FROM identity_bindings WHERE binding=json_extract(actor,'$.session'))",params![])?)
    }
    fn lease_bindings(
        &self,
        provider: &str,
        member: &str,
    ) -> Result<Vec<(String, String, String)>> {
        let mut statement = self.db.prepare(GRANTS)?;
        let result = statement
            .query_map(params![provider, member], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn actor_space_bindings(
        &self,
        provider: &str,
        member: &str,
    ) -> Result<Vec<(String, String, String, String)>> {
        let mut statement = self.db.prepare(
            "SELECT b.binding, m.epoch, b.space, m.role
             FROM identity_bindings b
             JOIN identity_members m USING(space, subject)
             WHERE b.provider=?1 AND b.member=?2",
        )?;
        let result = statement
            .query_map(params![provider, member], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn actor_plugin_role_grants(
        &self,
        provider: &str,
        member: &str,
        plugin: &str,
    ) -> Result<Vec<(String, String, String, String)>> {
        let mut statement = self.db.prepare(
            "SELECT b.binding, m.epoch, b.space, r.permissions
             FROM identity_bindings b
             JOIN identity_members m USING(space, subject)
             JOIN identity_roles r USING(space, role)
             WHERE b.provider=?1 AND b.member=?2 AND r.plugin=?3",
        )?;
        let result = statement
            .query_map(params![provider, member, plugin], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn actor_direct_mounts(&self, provider: &str, member: &str) -> Result<Vec<String>> {
        let mut statement = self.db.prepare(
            "SELECT a.mount
             FROM mounts a
             JOIN instances i USING(instance)
             JOIN definitions d USING(plugin)
             WHERE d.enabled=1 AND a.provider=?1 AND a.member=?2",
        )?;
        let result = statement
            .query_map(params![provider, member], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
}
