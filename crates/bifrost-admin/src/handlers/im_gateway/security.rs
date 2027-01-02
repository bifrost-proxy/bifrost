//! Manager authority lives only in this host process. Neither provider input,
//! Runner preferences, nor queued tasks can mint a Console grant.
use super::*;
use crate::im_gateway::{
    manager_security_store::{PersistedSecurityGrant, SecurityAuditRecord},
    ImManagerStore, ManagerTask, ManagerTaskStatus,
};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};

pub(super) mod inbox;
pub(crate) use inbox::control;
mod native;
mod owner;
use bifrost_command::operation::{authorize, Caller, Operation};
pub(super) use inbox::{Binding, Inbox};

type Epoch = (String, String);
type Result<T> = std::result::Result<T, StatusCode>;
const DENY: StatusCode = StatusCode::FORBIDDEN;
const BAD: StatusCode = StatusCode::BAD_REQUEST;
const STALE: StatusCode = StatusCode::CONFLICT;
fn fresh() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn owner(p: &ImProviderConfig) -> Option<&str> {
    p.owner_open_id
        .as_deref()
        .filter(|v| !v.is_empty() && *v == v.trim())
}
fn subject(p: &ImProviderConfig) -> Option<String> {
    owner(p).map(|s| {
        format!(
            "Owner · {}",
            &blake3::hash(format!("{}\0{s}", p.id).as_bytes()).to_hex()[..10]
        )
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Change {
    provider_id: String,
    version: String,
    op: String,
    mode: Option<String>,
    project: Option<String>,
    ttl_seconds: Option<u64>,
    id: Option<String>,
}

enum Grant {
    Application,
    Development {
        project: String,
        workspace: Arc<native::Workspace>,
    },
    Management,
}

struct Stop {
    id: String,
    task: ManagerTask,
    handle: tokio::task::Id,
    until: u64,
}

struct Policy {
    epoch: Epoch,
    subject: Option<String>,
    version: String,
    grant: Grant,
    since: u64,
    until: Option<u64>,
    principal: Option<String>,
    pairing: owner::Pairing,
    pending: Vec<Stop>,
    history: VecDeque<Value>,
}

impl Policy {
    fn new(epoch: Epoch, subject: Option<String>) -> Self {
        Self {
            epoch,
            subject,
            version: fresh(),
            grant: Grant::Application,
            since: 0,
            until: None,
            principal: None,
            pairing: Default::default(),
            pending: vec![],
            history: VecDeque::new(),
        }
    }

    fn load_from_store(
        store: &ImManagerStore,
        provider_id: &str,
        epoch: Epoch,
        principal: Option<String>,
        subject: Option<String>,
        now: u64,
    ) -> Self {
        let mut policy = Self::new(epoch.clone(), subject.clone());
        policy.principal = principal.clone();
        if let Ok(entries) = store.list_security_audit(provider_id, 50) {
            for entry in entries {
                policy.history.push_back(json!({
                    "at": entry.at,
                    "subject": entry.subject,
                    "action": entry.action,
                    "resource": entry.resource,
                    "outcome": entry.outcome,
                }));
            }
        }
        if let Ok(Some(saved)) = store.load_security_grant(provider_id) {
            let same_epoch = (saved.epoch_a, saved.epoch_b) == epoch;
            if same_epoch && saved.principal == principal {
                policy.version = saved.version;
                policy.since = saved.since;
                match saved.mode.as_str() {
                    "management"
                        if saved
                            .until
                            .is_some_and(|end| now < end && now >= saved.since) =>
                    {
                        policy.grant = Grant::Management;
                        policy.until = saved.until;
                    }
                    "development" => {
                        // In-memory isolated TempDir workspaces do not survive process restarts;
                        // downgrade cleanly to application mode and record the restart expiry.
                        policy.record(
                            Some((store, provider_id)),
                            now,
                            "expire",
                            saved.project.as_deref().unwrap_or("授权"),
                            "restart_expired",
                        );
                    }
                    _ => {}
                }
            }
        }
        policy
    }

    fn persist_grant(&self, store: &ImManagerStore, provider_id: &str) {
        let (mode, project) = match &self.grant {
            Grant::Application => ("application", None),
            Grant::Management => ("management", None),
            Grant::Development { project, .. } => ("development", Some(project.clone())),
        };
        let _ = store.save_security_grant(&PersistedSecurityGrant {
            provider_id: provider_id.to_string(),
            epoch_a: self.epoch.0.clone(),
            epoch_b: self.epoch.1.clone(),
            principal: self.principal.clone(),
            subject: self.subject.clone(),
            version: self.version.clone(),
            mode: mode.to_string(),
            project,
            since: self.since,
            until: self.until,
        });
    }

    fn record(
        &mut self,
        persist: Option<(&ImManagerStore, &str)>,
        at: u64,
        action: &str,
        resource: &str,
        outcome: &str,
    ) {
        self.version = fresh();
        let actor = self.subject.as_deref().unwrap_or("本机管理员").to_string();
        self.history.push_front(json!({
            "at": at,
            "subject": actor,
            "action": action,
            "resource": resource,
            "outcome": outcome
        }));
        self.history.truncate(50);
        if let Some((store, provider_id)) = persist {
            let _ = store.append_security_audit(
                provider_id,
                &SecurityAuditRecord {
                    at,
                    subject: actor,
                    action: action.to_string(),
                    resource: resource.to_string(),
                    outcome: outcome.to_string(),
                },
            );
            self.persist_grant(store, provider_id);
        }
    }

    fn clear(&mut self) {
        self.pending.clear();
        self.pairing = Default::default();
        self.grant = Grant::Application;
        self.until = None;
    }

    fn expire(&mut self, persist: Option<(&ImManagerStore, &str)>, now: u64) {
        if self.until.is_some_and(|end| now >= end || now < self.since) {
            self.clear();
            self.record(persist, now, "expire", "授权", "expired");
        } else {
            let expired: Vec<_> = self
                .pending
                .iter()
                .filter(|s| now >= s.until)
                .map(|s| s.task.task_id.clone())
                .collect();
            self.pending.retain(|s| now < s.until);
            for id in expired {
                self.record(persist, now, "stop_task", &id, "expired")
            }
        }
    }

    fn snapshot(&self, provider: &str, now: u64, available: bool) -> Value {
        let (mode, project, engine, detail) = match &self.grant {
            Grant::Application => ("application", None, "host",
                "仅已授权的业务操作。无通用模型、命令、文件或网络工具。"),
            Grant::Management => ("management", None, "host",
                "仅当前通道。绑定本人私聊并在本机确认后可直接执行 L0–L4，不逐次审批。委托操作仍受限。"),
            Grant::Development { project, .. } => ("development", Some(project), "codex",
                "Codex 0.180.0 命名权限，临时项目可写，禁网络。仅创建、查看、写入、检查和测试。撤销后清空项目。"),
        };
        let pending = self
            .pending
            .iter()
            .map(|s| {
                let id = &s.task.task_id;
                json!({
                    "id": s.id, "subject": self.subject, "action": "stop_task",
                    "resource": id, "parameters": format!("taskId={id}"),
                    "risk": "停止本机任务，未保存工作可能丢失", "expiresAt": s.until
                })
            })
            .collect::<Vec<_>>();
        let detail = if available {
            detail.into()
        } else {
            format!("{detail} 受限开发不可用，需通过 macOS Codex 0.180.0 隔离自检。")
        };
        json!({
            "version": self.version, "providerId": provider, "serverTime": now,
            "verified":self.pairing.verified(),"pairing":self.pairing.pending(now),
            "mode": mode, "project": project, "owner": self.subject, "expiresAt": self.until,
            "sandbox": {"available": available, "engine": engine, "detail": detail},
            "pending": pending, "audit": self.history
        })
    }

    fn apply(
        &mut self,
        service: &ImGatewayService,
        c: &Change,
        workspace: Option<native::Workspace>,
        now: u64,
    ) -> Result<()> {
        if self.version != c.version {
            return Err(STALE);
        }
        let persist = Some((service.manager_store.as_ref(), c.provider_id.as_str()));
        match (
            c.op.as_str(),
            c.mode.as_deref(),
            c.project.as_deref(),
            c.ttl_seconds,
            c.id.as_deref(),
        ) {
            ("revoke", None, None, None, None)
            | ("configure", Some("application"), None, None, None) => {
                self.clear();
                self.record(
                    persist,
                    now,
                    &c.op,
                    "授权",
                    if c.op == "revoke" {
                        "revoked"
                    } else {
                        "application"
                    },
                );
            }
            ("configure", Some(mode), project, Some(ttl @ 60..=3600), None) => {
                if self.subject.is_none() {
                    return Err(DENY);
                }
                let grant = match (mode, project) {
                    ("management", None) => Grant::Management,
                    ("development", Some(name)) if valid_project(name) => Grant::Development {
                        project: name.into(),
                        workspace: Arc::new(workspace.ok_or(StatusCode::SERVICE_UNAVAILABLE)?),
                    },
                    _ => return Err(BAD),
                };
                self.clear();
                self.grant = grant;
                self.since = now;
                self.until = Some(now + 1000 * ttl);
                self.record(persist, now, "configure", project.unwrap_or("授权"), mode);
            }
            ("bind", None, None, None, Some(id)) if matches!(self.grant, Grant::Management) => {
                self.pairing.bind(id, now)?;
                self.record(persist, now, "bind", "Owner", "success");
            }
            ("approve" | "reject", None, None, None, Some(id))
                if matches!(self.grant, Grant::Management) =>
            {
                let pos = self.pending.iter().position(|s| s.id == id).ok_or(STALE)?;
                let stop = self.pending.remove(pos);
                let resource = &stop.task.task_id;
                if c.op == "reject" {
                    self.record(persist, now, "stop_task", resource, "rejected");
                } else {
                    // Consume before acting. Never resolve a replacement run by name.
                    authorize(Caller::ApprovedStop, Operation::TaskStop).map_err(|_| DENY)?;
                    self.record(persist, now, "stop_task", resource, "approved");
                    if !service.active_manager_workers.abort_exact(
                        &service.manager_store,
                        &stop.task,
                        stop.handle,
                        now,
                    ) {
                        self.record(persist, now, "stop_task", resource, "failed");
                        return Err(STALE);
                    }
                    service
                        .agent_session_manager
                        .release_active(&stop.task.worker_session_key);
                    self.record(persist, now, "stop_task", resource, "success");
                }
            }
            _ => return Err(BAD),
        }
        Ok(())
    }
}

fn valid_project(name: &str) -> bool {
    name.len() <= 48
        && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[derive(Default)]
pub(super) struct Console {
    policies: Mutex<HashMap<String, Policy>>,
    sandbox: tokio::sync::OnceCell<bool>,
    initializing: tokio::sync::Mutex<()>,
}

impl Console {
    // No await inside this critical section. Provider file lock precedes policy lock.
    fn with<T>(
        &self,
        dir: &std::path::Path,
        providers: &ImProviderStore,
        store: &ImManagerStore,
        id: &str,
        f: impl FnOnce(&ImProviderConfig, &mut Policy, u64) -> Result<T>,
    ) -> Result<T> {
        let (_lock, p) = providers.mailbox_snapshot(id).ok_or(DENY)?;
        if !restricted(&p)
            || !matches!(
                p.provider_type,
                ImProviderType::Feishu | ImProviderType::Weixin
            )
        {
            return Err(DENY);
        }
        let epoch = ImProviderStore::mailbox_epochs(dir, id).ok_or(DENY)?;
        let principal = owner(&p)
            .filter(|_| p.owner_auth_enabled)
            .map(str::to_owned);
        let owner = principal.as_ref().and_then(|_| subject(&p));
        let now = now_ms();
        let mut all = self.policies.lock();
        let policy = all.entry(id.into()).or_insert_with(|| {
            Policy::load_from_store(
                store,
                id,
                epoch.clone(),
                principal.clone(),
                owner.clone(),
                now,
            )
        });
        if policy.epoch != epoch || policy.principal != principal {
            let mut next = Policy::new(epoch, owner);
            next.principal = principal;
            next.history = std::mem::take(&mut policy.history);
            next.persist_grant(store, id);
            *policy = next;
        }
        policy.expire(Some((store, id)), now);
        f(&p, policy, now)
    }

    async fn update(
        &self,
        service: &ImGatewayService,
        id: &str,
        change: Option<&Change>,
    ) -> Result<Value> {
        let with = |c: &Change| {
            self.with(
                &service.data_dir,
                &service.provider_store,
                &service.manager_store,
                id,
                |_, policy, _| {
                    if policy.version != c.version {
                        return Err(STALE);
                    }
                    if policy.subject.is_none() {
                        return Err(DENY);
                    }
                    Ok(())
                },
            )
        };
        let mut workspace = None;
        if let Some(c) = change.filter(|c| c.mode.as_deref() == Some("development")) {
            let _guard = self.initializing.try_lock().map_err(|_| STALE)?;
            with(c)?;
            if !c.project.as_deref().is_some_and(valid_project) {
                return Err(BAD);
            }
            if *self.sandbox.get_or_init(native::probe).await {
                workspace =
                    native::Workspace::verified(std::env::current_exe().map_err(|_| DENY)?).await;
            }
        } else if change.is_none() {
            self.sandbox.get_or_init(native::probe).await;
        }
        self.with(
            &service.data_dir,
            &service.provider_store,
            &service.manager_store,
            id,
            |p, policy, now| {
                if let Some(c) = change {
                    policy.apply(service, c, workspace, now)?;
                    if let Some(ttl) = c.ttl_seconds {
                        // Cleanup even if the owner never opens the drawer again.
                        let weak = Arc::downgrade(&service.security);
                        let store = Arc::clone(&service.manager_store);
                        let key = id.to_string();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_secs(ttl)).await;
                            if let Some(console) = weak.upgrade() {
                                if let Some(p) = console.policies.lock().get_mut(&key) {
                                    p.expire(Some((store.as_ref(), &key)), now_ms());
                                }
                            }
                        });
                    }
                }
                let mut result = policy.snapshot(id, now, self.sandbox.get() == Some(&true));
                result["channel"] = json!(p.provider_type);
                result["effective"] = json!(
                    service.agent_config_store.load().enabled
                        && policy.subject.is_some()
                        && (policy.pairing.verified()
                            || matches!(policy.grant, Grant::Development { .. }))
                );
                Ok(result)
            },
        )
    }
}

pub(super) async fn handle(
    req: Request<Incoming>,
    service: &ImGatewayService,
) -> Response<BoxBody> {
    let res = match *req.method() {
        Method::GET => {
            let query = utils::parse_query_params(req.uri().query().unwrap_or_default());
            let Some(id) = query.get("providerId") else {
                return error_response(BAD, "providerId required");
            };
            service.security.update(service, id, None).await
        }
        Method::POST => {
            let Ok(bytes) = http_body_util::Limited::new(req.into_body(), 4096)
                .collect()
                .await
            else {
                return error_response(BAD, "invalid change");
            };
            let Ok(change) = serde_json::from_slice::<Change>(&bytes.to_bytes()) else {
                return error_response(BAD, "invalid change");
            };
            service
                .security
                .update(service, &change.provider_id, Some(&change))
                .await
        }
        _ => return method_not_allowed(),
    };
    match res {
        Ok(value) => {
            let mut r = json_response(&value);
            r.headers_mut()
                .insert("cache-control", "no-store".parse().unwrap());
            r
        }
        Err(code) => error_response(
            code,
            if code == STALE {
                "授权或任务已变化，请刷新并重新核对"
            } else {
                "无法执行，请检查本机权限、有效期与隔离能力"
            },
        ),
    }
}

/// Strict restricted application mode applies only when a connected Manager
/// explicitly opts into `ImProviderSecurityMode::StrictApplication`.
/// In the default `OwnerManager` mode, verified Owners keep normal Agent Manager
/// workflows (free-form chat, Worker dispatch, schedules, Mailbox), while
/// non-owner / untrusted P2P inbound remains guarded by `non_owner_dm_policy`
/// and declared plugin channels.
pub(super) fn restricted(provider: &ImProviderConfig) -> bool {
    provider.is_manager_mode()
        && provider.event_connection_enabled
        && provider.is_strict_application_mode()
}

#[cfg(test)]
mod tests;
