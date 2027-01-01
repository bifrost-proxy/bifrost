//! Capabilities are opaque and revocable. CLI flags name objects, never principals.
use super::mail_delivery::{binding, digest};
use super::{
    manager_store::ImManagerStore, manager_workspace::resolve_manager_workspace_path,
    peer_registry::normalize_workspace_dir, types::ImProviderConfig,
};
use rusqlite::params;
use serde_json::json;
use std::io::Write;

pub(crate) const CAP_ENV: &str = "BIFROST_MAILBOX_CAPABILITY";

#[derive(Clone)]
pub(crate) enum Principal {
    Admin,
    Owner(String, String, String),
    Worker(String, String, String, String),
}

impl Principal {
    pub(crate) fn session<'a>(&'a self, requested: Option<&'a str>) -> Result<Option<&'a str>, ()> {
        match self {
            Self::Admin => Ok(requested),
            Self::Owner(s, _, _) if requested.is_none_or(|r| r == s) => Ok(Some(s)),
            _ => Err(()),
        }
    }
    pub(crate) fn allows(
        &self,
        worker: bool,
        subject: &str,
        provider: &str,
        target: &str,
        scope: &str,
    ) -> bool {
        match self {
            Self::Admin => true,
            Self::Owner(s, p, b) => !worker && s == subject && p == provider && b == scope,
            Self::Worker(id, p, s, b) => {
                worker && id == subject && p == provider && s == target && b == scope
            }
        }
    }
}

pub(crate) fn scope(
    store: &ImManagerStore,
    cfg: &ImProviderConfig,
    session: &str,
) -> Option<String> {
    let ws = resolve_manager_workspace_path(store.mail_root(), cfg).0;
    binding(
        store.mail_root(),
        cfg,
        session,
        &normalize_workspace_dir(&ws),
    )
}

impl ImManagerStore {
    // Only the admin router starts an epoch. Separate IM subprocesses share
    // the database but must not reset the control plane's credentials.
    pub(crate) fn begin_mail_epoch(&self, port: Option<u16>) -> Result<(), String> {
        self.connection
            .lock()
            .execute("DELETE FROM im_mail_authority", [])
            .map_err(|e| e.to_string())?;
        let Some(port) = port else { return Ok(()) };
        let key = self
            .issue_mail("admin", "", "", "", "", i64::MAX as u64)
            .ok_or("admin credential unavailable")?;
        let root = self.mail_root().join("admin");
        let mut opts = std::fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let temp = root.join(uuid::Uuid::new_v4().to_string());
        let path = root.join(format!("mailbox-{port}.key"));
        let mut file = opts
            .create_new(true)
            .write(true)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        file.write_all(key.as_bytes()).map_err(|e| e.to_string())?;
        drop(file);
        #[cfg(windows)]
        if path.exists() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        std::fs::rename(temp, path).map_err(|e| e.to_string())
    }

    fn issue_mail(
        &self,
        role: &str,
        subject: &str,
        provider: &str,
        session: &str,
        scope: &str,
        expires: u64,
    ) -> Option<String> {
        let token = uuid::Uuid::new_v4().to_string();
        self.connection.lock().execute("INSERT INTO im_mail_authority(digest,role,subject,provider,session,binding,expires) VALUES(?1,?2,?3,?4,?5,?6,?7)",params![digest(json!(token)),role,subject,provider,session,scope,expires]).ok()?;
        Some(token)
    }
    pub(crate) fn mail_grant(
        &self,
        cfg: &ImProviderConfig,
        session: &str,
        worker: Option<&str>,
        now: u64,
    ) -> Option<String> {
        let epoch = super::ImProviderStore::mailbox_epochs(self.mail_root(), &cfg.id)?.0;
        let b = digest(json!([scope(self, cfg, session)?, epoch]));
        let role = if worker.is_some() { "worker" } else { "owner" };
        self.issue_mail(
            role,
            worker.unwrap_or(session),
            &cfg.id,
            session,
            &b,
            now + 900_000,
        )
    }
    pub(crate) fn mail_principal(
        &self,
        key: &str,
        providers: &[ImProviderConfig],
        now: u64,
    ) -> Option<Principal> {
        let (role,subject,p,s,b):(String,String,String,String,String)=self.connection.lock().query_row(
 "SELECT role,subject,provider,session,binding FROM im_mail_authority WHERE digest=?1 AND expires>?2",params![digest(json!(key)),now],
 |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).ok()?;
        if role == "admin" {
            return Some(Principal::Admin);
        }
        let cfg = providers.iter().find(|x| x.id == p)?;
        let epoch = super::ImProviderStore::mailbox_epochs(self.mail_root(), &cfg.id)?.0;
        let binding = scope(self, cfg, &s)?;
        if digest(json!([binding, epoch])) != b {
            return None;
        }
        match role.as_str() {
            "owner" => Some(Principal::Owner(s, p, binding)),
            "worker" if self.get_task(&subject).ok()??.status.is_active() => {
                Some(Principal::Worker(subject, p, s, binding))
            }
            _ => None,
        }
    }
}
