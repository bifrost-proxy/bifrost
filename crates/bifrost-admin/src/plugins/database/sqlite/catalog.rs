use super::*;
impl Catalog for Sqlite {
    fn active_manifests(&self, installing: Option<&str>) -> Result<Vec<String>> {
        let mut statement=self.db.prepare("SELECT manifest FROM definitions WHERE (enabled=1 OR plugin=?) AND package IS NOT NULL")?;
        let result = statement
            .query_map(params![installing], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn populated(&self, plugin: &str, collection: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM record_rows JOIN instances USING(instance)
                 WHERE plugin=? AND collection=?)",
            params![plugin, collection],
            |r| r.get(0),
        )?)
    }
    fn instance_states(&self, plugin: &str) -> Result<Vec<(String, String)>> {
        let mut statement = self
            .db
            .prepare("SELECT instance,state FROM instances WHERE plugin=? ORDER BY instance")?;
        let result = statement
            .query_map(params![plugin], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn migrate_state(&self, state: &str, instance: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE instances SET state=?,revision=revision+1 WHERE instance=?",
            params![state, instance],
        )?)
    }
    fn plugin_mounts(&self, plugin: &str) -> Result<Vec<(String, String)>> {
        let mut statement = self.db.prepare(
            "SELECT mount,permissions FROM mounts JOIN instances USING(instance) WHERE plugin=?",
        )?;
        let result = statement
            .query_map(params![plugin], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn unmount(&self, id: &str) -> Result<usize> {
        Ok(self
            .db
            .execute("DELETE FROM mounts WHERE mount=?", params![id])?)
    }
    fn set_recovery(&self, digest: &str) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO lifecycle_recovery VALUES(1,?)",
            params![digest],
        )?)
    }
    fn consume_recovery(&self, digest: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM lifecycle_recovery WHERE hash=?",
            params![digest],
        )?)
    }
    fn revoke_owners(&self) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM credentials WHERE json_extract(actor,'$.role')='owner'",
            params![],
        )?)
    }
    fn installation(&self, plugin: &str) -> Result<Option<InstallationRow>> {
        Ok(self.db.query_row("SELECT d.manifest,d.package,d.enabled,s.digest,s.publisher,s.trusted FROM definitions d LEFT JOIN lifecycle_source s USING(plugin) WHERE plugin=?",params![plugin],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?))).optional()?)
    }
    fn pin_publisher(
        &self,
        plugin: &str,
        checksum: &str,
        publisher: Option<&str>,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO lifecycle_source VALUES(?1,?2,?3,?3)
         ON CONFLICT(plugin) DO UPDATE SET digest=excluded.digest,publisher=excluded.publisher,
         trusted=coalesce(lifecycle_source.trusted,excluded.publisher)",
            params![plugin, checksum, publisher],
        )?)
    }
    fn backup_publisher(&self, backup: &str, plugin: &str) -> Result<Option<String>> {
        Ok(self.db.query_row(
            "SELECT publisher FROM lifecycle_backups WHERE backup=? AND plugin=?",
            params![backup, plugin],
            |r| r.get(0),
        )?)
    }
    fn install_definition(
        &self,
        id: &str,
        manifest: &str,
        package: &str,
        generation: &str,
        enabled: bool,
        title: &str,
    ) -> Result<usize> {
        Ok(self.db.execute("INSERT INTO definitions(plugin,manifest,package,generation,enabled,title) VALUES(?,?,?,?,?,?)
        ON CONFLICT(plugin) DO UPDATE SET manifest=excluded.manifest,package=excluded.package,
        generation=excluded.generation,enabled=excluded.enabled,title=excluded.title",params![id,manifest,package,generation,enabled,title])?)
    }
    fn create_backup(&self, entry: CreateBackup<'_>) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO lifecycle_backups VALUES(?,?,?,?,?,?,?,?)",
            params![
                entry.id,
                entry.plugin,
                entry.version,
                entry.now,
                entry.reason,
                entry.package,
                entry.digest,
                entry.publisher,
            ],
        )?)
    }
    fn backup_instances(&self, backup: &str, plugin: &str) -> Result<usize> {
        Ok(self.db.execute("INSERT INTO lifecycle_states SELECT ?,instance,state,revision FROM instances WHERE plugin=?",params![backup,plugin])?)
    }
    fn backup_records(&self, backup: &str, plugin: &str) -> Result<usize> {
        Ok(self.db.execute("INSERT INTO lifecycle_rows SELECT ?,instance,collection,id,doc,seq FROM record_rows JOIN instances USING(instance) WHERE plugin=?",params![backup,plugin])?)
    }
    fn backup_indexes(&self, backup: &str, plugin: &str) -> Result<usize> {
        Ok(self.db.execute("INSERT INTO lifecycle_index SELECT ?,instance,collection,field,value,id FROM record_index JOIN instances USING(instance) WHERE plugin=?",params![backup,plugin])?)
    }
    fn backup_history(&self, plugin: &str) -> Result<Vec<BackupHistoryRow>> {
        let mut statement = self.db.prepare(
            "SELECT backup,version,at,reason,digest,publisher,
        (SELECT count(*) FROM lifecycle_states WHERE backup=b.backup)
        FROM lifecycle_backups b WHERE plugin=? ORDER BY rowid DESC",
        )?;
        let result = statement
            .query_map(params![plugin], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn load_backup(
        &self,
        plugin: &str,
        backup: Option<&str>,
        version: Option<&str>,
    ) -> Result<Option<(String, String, String)>> {
        Ok(self
            .db
            .query_row(
                "SELECT backup,package,digest FROM lifecycle_backups
         WHERE plugin=? AND (backup=? OR version=?) ORDER BY rowid DESC LIMIT 1",
                params![plugin, backup, version],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?)
    }
    fn different_instances(&self, plugin: &str, backup: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT EXISTS(SELECT instance FROM instances WHERE plugin=?1 EXCEPT SELECT instance FROM lifecycle_states WHERE backup=?2)
         OR EXISTS(SELECT instance FROM lifecycle_states WHERE backup=?2 EXCEPT SELECT instance FROM instances WHERE plugin=?1)",params![plugin,backup],|r|r.get(0))?)
    }
    fn backup_states(&self, backup: &str) -> Result<Vec<(String, String)>> {
        let mut statement = self
            .db
            .prepare("SELECT instance,state FROM lifecycle_states WHERE backup=?")?;
        let result = statement
            .query_map(params![backup], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn restore_state(&self, state: &str, instance: &str, plugin: &str) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE instances SET state=?,revision=revision+1 WHERE instance=? AND plugin=?",
            params![state, instance, plugin],
        )?)
    }
    fn clear_indexes(&self, plugin: &str) -> Result<usize> {
        Ok(self.db.execute("DELETE FROM record_index WHERE instance IN (SELECT instance FROM instances WHERE plugin=?)",params![plugin])?)
    }
    fn clear_records(&self, plugin: &str) -> Result<usize> {
        Ok(self.db.execute("DELETE FROM record_rows WHERE instance IN (SELECT instance FROM instances WHERE plugin=?)",params![plugin])?)
    }
    fn restore_records(&self, backup: &str, plugin: &str) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT INTO record_rows(instance,collection,id,doc,seq)
            SELECT instance,collection,id,doc,seq FROM lifecycle_rows JOIN instances USING(instance)
            WHERE backup=? AND plugin=? ORDER BY seq",
            params![backup, plugin],
        )?)
    }
    fn restore_indexes(&self, backup: &str, plugin: &str) -> Result<usize> {
        Ok(self.db.execute("INSERT INTO record_index(instance,collection,field,value,id)
            SELECT instance,collection,field,value,id FROM lifecycle_index JOIN instances USING(instance)
            WHERE backup=? AND plugin=?",params![backup,plugin])?)
    }
    fn revoke_mounts(&self, plugin: &str) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM mounts WHERE instance IN (SELECT instance FROM instances WHERE plugin=?)",
            params![plugin],
        )?)
    }
    fn update_status(
        &self,
        enabled: bool,
        generation: &str,
        remove: bool,
        plugin: &str,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "UPDATE definitions SET enabled=?, generation=?,
                package=CASE WHEN ? THEN NULL ELSE package END
                WHERE plugin=? AND package IS NOT NULL",
            params![enabled, generation, remove, plugin],
        )?)
    }
    fn create_instance(
        &self,
        instance: &str,
        plugin: &str,
        space: &str,
        state: &str,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR IGNORE INTO instances VALUES(?,?,?,?,0)",
            params![instance, plugin, space, state],
        )?)
    }
    fn mount(
        &self,
        id: &str,
        instance: &str,
        provider: &str,
        member: &str,
        permissions: &str,
    ) -> Result<usize> {
        Ok(self.db.execute(
            "INSERT OR REPLACE INTO mounts VALUES(?,?,?,?,?)",
            params![id, instance, provider, member, permissions],
        )?)
    }
    fn audit_history(&self) -> Result<Vec<Value>> {
        let mut statement = self.db.prepare(
            "SELECT at,actor,verb,target,outcome FROM audit ORDER BY rowid DESC LIMIT 100",
        )?;
        let result = statement
            .query_map(params![], |r| {
                Ok(json!({
                    "at":r.get::<_,i64>(0)?,
                    "actor":r.get::<_,String>(1)?,
                    "action":r.get::<_,String>(2)?,
                    "target":r.get::<_,String>(3)?,
                    "outcome":r.get::<_,String>(4)?
                }))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn catalog_capacity(&self) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT (SELECT count(*) FROM instances)<=512 AND
        (SELECT count(*) FROM definitions WHERE package IS NOT NULL)<=128 AND
        (SELECT count(*) FROM mounts)<=512",
            params![],
            |r| r.get(0),
        )?)
    }
    fn purge_members(&self) -> Result<usize> {
        Ok(self.db.execute(
            "DELETE FROM credentials WHERE json_extract(actor,'$.role')='member'
        AND NOT EXISTS(SELECT 1 FROM mounts WHERE mount=json_extract(actor,'$.mounts[0]'))",
            params![],
        )?)
    }
    fn skill_sources(&self, instance: Option<&str>) -> Result<Vec<(String, String)>> {
        let mut statement=self.db.prepare("SELECT i.instance,d.plugin FROM instances i JOIN definitions d USING(plugin)
        WHERE enabled=1 AND package IS NOT NULL AND (?1 IS NULL OR i.instance=?1) ORDER BY d.plugin,i.instance")?;
        let result = statement
            .query_map(params![instance], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
    fn skill_bundle(&self, plugin: &str) -> Result<(String, String)> {
        Ok(self.db.query_row("SELECT manifest,coalesce(json_extract(package,'$.skills'),'{}') FROM definitions WHERE plugin=?",params![plugin],|r|Ok((r.get(0)?,r.get(1)?)))?)
    }
    fn scoped_skill_plugins(&self, plugin: Option<&str>) -> Result<Vec<(String, String, String)>> {
        let mut statement = self.db.prepare(
            "SELECT plugin, manifest, coalesce(json_extract(package,'$.skills'),'{}')
             FROM definitions
             WHERE enabled=1 AND package IS NOT NULL AND (?1 IS NULL OR plugin=?1)
             ORDER BY plugin",
        )?;
        let result = statement
            .query_map(params![plugin], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(result)
    }
}
