use super::{Authority, Credential};
use crate::im_gateway::manager_store::sqlite::SqliteManager;
use rusqlite::params;

impl Authority for SqliteManager {
    fn reset_epoch(&self) -> Result<(), String> {
        self.connection
            .lock()
            .execute("DELETE FROM im_mail_authority", [])
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    fn issue(&self, digest: &str, credential: Credential, expires: u64) -> Result<(), String> {
        let Credential {
            role,
            subject,
            provider,
            session,
            binding,
        } = credential;
        self.connection.lock().execute(
            "INSERT INTO im_mail_authority(digest,role,subject,provider,session,binding,expires)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![digest,role,subject,provider,session,binding,expires],
        ).map_err(|_|"mail credential unavailable".to_owned())?;
        Ok(())
    }
    fn live(&self, digest: &str, now: u64) -> Option<Credential> {
        self.connection.lock().query_row(
            "SELECT role,subject,provider,session,binding FROM im_mail_authority WHERE digest=?1 AND expires>?2",
            params![digest,now],
            |r|Ok(Credential{role:r.get(0)?,subject:r.get(1)?,provider:r.get(2)?,session:r.get(3)?,binding:r.get(4)?})
        ).ok()
    }
}
