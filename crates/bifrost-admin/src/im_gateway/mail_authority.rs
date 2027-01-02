//! Capabilities are opaque and revocable. CLI flags name objects, never principals.
use super::{
    mail_delivery::{binding, digest},
    manager_store::ImManagerStore,
};
use serde_json::json;
use std::io::Write;

use super::{
    manager_workspace::resolve_manager_workspace_path, peer_registry::normalize_workspace_dir,
    types::ImProviderConfig,
};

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
    store: &super::manager_store::ImManagerStore,
    cfg: &ImProviderConfig,
    session: &str,
) -> Option<String> {
    scope_at(store.mail_root(), cfg, session)
}
pub(in crate::im_gateway) fn scope_at(
    root: &std::path::Path,
    cfg: &ImProviderConfig,
    session: &str,
) -> Option<String> {
    let ws = resolve_manager_workspace_path(root, cfg).0;
    binding(root, cfg, session, &normalize_workspace_dir(&ws))
}

mod sqlite;

pub(crate) struct Credential {
    role: String,
    subject: String,
    provider: String,
    session: String,
    binding: String,
}
pub(crate) trait Authority {
    fn reset_epoch(&self) -> Result<(), String>;
    fn issue(&self, digest: &str, credential: Credential, expires: u64) -> Result<(), String>;
    fn live(&self, digest: &str, now: u64) -> Option<Credential>;
}
impl ImManagerStore {
    // Only the admin router starts an epoch. Separate IM subprocesses share
    // the database but must not reset the control plane's credentials.
    pub(crate) fn begin_mail_epoch(&self, port: Option<u16>) -> Result<(), String> {
        self.authority().reset_epoch()?;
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

    pub(crate) fn mail_grant(
        &self,
        cfg: &ImProviderConfig,
        session: &str,
        worker: Option<&str>,
        now: u64,
    ) -> Option<String> {
        let epoch =
            crate::im_gateway::ImProviderStore::mailbox_epochs(self.mail_root(), &cfg.id)?.0;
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
        let Credential {
            role,
            subject,
            provider: p,
            session: s,
            binding: b,
        } = self.authority().live(&digest(json!(key)), now)?;
        if role == "admin" {
            return Some(Principal::Admin);
        }
        let cfg = providers.iter().find(|x| x.id == p)?;
        let epoch =
            crate::im_gateway::ImProviderStore::mailbox_epochs(self.mail_root(), &cfg.id)?.0;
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
impl ImManagerStore {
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
        self.authority()
            .issue(
                &digest(json!(token)),
                Credential {
                    role: role.into(),
                    subject: subject.into(),
                    provider: provider.into(),
                    session: session.into(),
                    binding: scope.into(),
                },
                expires,
            )
            .ok()?;
        Some(token)
    }
}
