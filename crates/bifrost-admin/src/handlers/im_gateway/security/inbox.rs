use super::*;
use crate::im_gateway::types::NonOwnerDmPolicy;

#[derive(Clone, PartialEq, Eq)]
pub(in crate::handlers::im_gateway) struct Binding {
    manager: bool,
    epoch: Option<Epoch>,
}

impl Binding {
    pub(in crate::handlers::im_gateway) fn new(
        dir: &std::path::Path,
        p: &ImProviderConfig,
    ) -> Self {
        Self {
            manager: p.is_manager_mode(),
            epoch: ImProviderStore::mailbox_epochs(dir, &p.id),
        }
    }
}

// Deliberately no model, connection manager, worker launcher, tools, route
// interpreter, workspace path from configuration, or access to a parent turn.
pub(in crate::handlers::im_gateway) struct Inbox {
    binding: Binding,
    console: Arc<Console>,
    dir: PathBuf,
    providers: Arc<ImProviderStore>,
    agent: Arc<ImAgentConfigStore>,
    tasks: Arc<ImManagerStore>,
    active: Arc<manager::ActiveManagerWorkers>,
    logs: Arc<ImMessageLogStore>,
    events: Arc<ImEventStore>,
}

const HELP: &str = "仅支持已授权的业务，例如「家庭积分 报表」「阅读记录 报表」。开发与管理需本人在本机权限面板单独开启。";

impl Inbox {
    pub(in crate::handlers::im_gateway) fn new(s: &ImGatewayService, binding: Binding) -> Self {
        Self {
            binding,
            console: s.security.clone(),
            dir: s.data_dir.clone(),
            providers: s.provider_store.clone(),
            agent: s.agent_config_store.clone(),
            tasks: s.manager_store.clone(),
            active: s.active_manager_workers.clone(),
            logs: s.message_log_store.clone(),
            events: s.event_store.clone(),
        }
    }

    fn live<T>(
        &self,
        event: &ImEvent,
        f: impl FnOnce(&ImProviderConfig, &mut Policy, u64) -> Result<T>,
    ) -> Result<T> {
        if !self.agent.load().enabled {
            return Err(DENY);
        }
        self.console.with(
            &self.dir,
            &self.providers,
            &event.provider_id,
            |p, policy, now| {
                if self.binding.epoch.as_ref() != Some(&policy.epoch) || !allowed(p, event) {
                    return Err(DENY);
                }
                f(p, policy, now)
            },
        )
    }

    pub(in crate::handlers::im_gateway) async fn run(
        &self,
        mut rx: mpsc::UnboundedReceiver<ImEvent>,
        client: ImProviderClient,
        id: String,
    ) {
        let mut dedup = event_loop::EventDedup::new();
        while let Some(event) = rx.recv().await {
            let mut completion = self.events.pending_completion(&event);
            if event.provider_id == id && !dedup.contains(&event.event_id) {
                dedup.record(&event.event_id);
                self.turn(&event, &client).await;
            }
            completion.complete();
        }
    }

    async fn turn(&self, event: &ImEvent, client: &ImProviderClient) {
        let Ok(p) = self.live(event, |p, _, _| Ok(p.clone())) else {
            return;
        };
        let session = event_loop::session_key_for_provider_event(&p, event);
        if plugin_reply::handle_private(&self.dir, client, &p, event, &session, &self.logs).await {
            return;
        }
        let Some(msg) = &event.message else { return };
        if !matches!(msg.raw_type.as_deref(), Some("text" | "1"))
            || msg.root_id.is_some()
            || msg.parent_id.is_some()
            || msg.reply_to.is_some()
            || msg.thread_id.is_some()
            || msg.doc_comment.is_some()
            || !msg.images.is_empty()
            || !msg.files.is_empty()
            || !msg.mentions.is_empty()
        {
            return;
        }
        let reply = self
            .command(event, &msg.text)
            .await
            .unwrap_or_else(|_| HELP.into());
        if self.live(event, |_, _, _| Ok(())).is_ok() {
            plugin_reply::notice(client, &p, event, &self.logs, reply).await;
        }
    }

    pub(super) async fn command(&self, event: &ImEvent, text: &str) -> Result<String> {
        let plan = self.live(event, |p, policy, now| {
            if owner(p) != event.source.user_id.as_deref()
                || event.received_at <= policy.since
                || event.received_at > now
                || now.saturating_sub(event.received_at) > 120_000
            {
                return Err(DENY);
            }
            match &policy.grant {
                Grant::Management => {
                    let id = text.strip_prefix("停止任务 ").ok_or(DENY)?;
                    let stop = self.prepare(p, id, now, policy.until.ok_or(DENY)?)?;
                    if policy.pending.len() >= 8
                        || policy.pending.iter().any(|s| s.task.task_id == id)
                    {
                        return Err(DENY);
                    }
                    policy.pending.push(stop);
                    policy.record(now, "stop_task", id, "pending");
                    Ok(None)
                }
                Grant::Development { project, workspace } => {
                    Ok(Some((project.clone(), workspace.clone())))
                }
                Grant::Application => Err(DENY),
            }
        })?;
        let Some((project, workspace)) = plan else {
            return Ok(
                "请在本机「权限与审批」中复核停止请求，至多两分钟有效。任务尚未停止。".into(),
            );
        };
        let op = native::parse(text, &project).ok_or(DENY)?;
        let result = workspace.execute(&project, op).await;
        self.live(event, |_, policy, now| {
            let Grant::Development {
                workspace: active, ..
            } = &policy.grant
            else {
                return Err(DENY);
            };
            if !Arc::ptr_eq(active, &workspace) {
                return Err(DENY);
            }
            let state = if result.is_some() {
                "success"
            } else {
                "failed"
            };
            policy.record(now, "develop", &project, state);
            Ok(result.unwrap_or_else(|| {
                "隔离操作失败，请检查项目、文件、语法或测试用例。未安装插件。".into()
            }))
        })
    }

    fn prepare(&self, p: &ImProviderConfig, id: &str, now: u64, end: u64) -> Result<Stop> {
        if !(4..=64).contains(&id.len())
            || !id.starts_with("wt_")
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(DENY);
        }
        let handle = self.active.running(id).ok_or(DENY)?;
        let task = self.tasks.get_task(id).ok().flatten().ok_or(DENY)?;
        if task.provider_id != p.id
            || task.parent_session_key != event_loop::manager_primary_session_key(p, None)
            || task.worker_session_key != format!("mgr-worker:{}:{id}", p.id)
            || task.im_receive_id_type.as_deref() != Some("open_id")
            || task.im_receive_id.as_deref() != owner(p)
            || task.status != ManagerTaskStatus::Running
            || task.role != crate::im_gateway::ManagerTaskRole::Worker
            || task.device_selector.is_some()
            || task.remote_call_id.is_some()
            || task.adopted_external_session_id.is_some()
        {
            return Err(DENY);
        }
        Ok(Stop {
            id: fresh(),
            task,
            handle,
            until: end.min(now + 120_000),
        })
    }
}

pub(in crate::handlers::im_gateway) fn allowed(p: &ImProviderConfig, e: &ImEvent) -> bool {
    let Some(user) = e
        .source
        .user_id
        .as_deref()
        .filter(|s| !s.is_empty() && s.trim() == *s)
    else {
        return false;
    };
    p.id == e.provider_id
        && p.provider_type == e.provider_type
        && p.enabled
        && restricted(p)
        && e.event_type == "message.receive"
        && !e.event_id.is_empty()
        && e.message.is_some()
        && e.source.sender_type.as_deref() == Some("user")
        && e.source.chat_type.as_deref() == Some("p2p")
        // Feishu signed callbacks have a parent message, not a new message ID.
        && (e.source.message_id.as_deref().is_some_and(|s| !s.is_empty())
            || (p.provider_type==ImProviderType::Feishu
                && crate::im_gateway::feishu::card_action::plugin_decision(
                    e, p.secret_ref.as_deref(), now_ms()
                ).is_some()))
        && e.source.chat_id.as_deref().is_some_and(|s| !s.is_empty())
        && (p.provider_type != ImProviderType::Weixin || e.source.chat_id.as_deref() == Some(user))
        && (p.provider_type != ImProviderType::Feishu
            || owner(p) == Some(user)
            || p.effective_non_owner_dm_policy() == NonOwnerDmPolicy::Allow)
}
