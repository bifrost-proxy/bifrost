use super::*;
use crate::im_gateway::types::NonOwnerDmPolicy;

#[derive(Clone, PartialEq, Eq)]
pub(in crate::handlers::im_gateway) struct Binding {
    manager: bool,
    strict: bool,
    epoch: Option<Epoch>,
}

impl Binding {
    pub(in crate::handlers::im_gateway) fn new(
        dir: &std::path::Path,
        p: &ImProviderConfig,
    ) -> Self {
        Self {
            manager: p.is_manager_mode(),
            strict: restricted(p),
            epoch: ImProviderStore::mailbox_epochs(dir, &p.id),
        }
    }
}

// Deliberately no model, connection manager, worker launcher, tools, route
// interpreter, workspace path from configuration, or access to a parent turn.
pub(in crate::handlers::im_gateway) struct Inbox {
    binding: Binding,
    session: String,
    port: Option<u16>,
    sessions: Arc<ImAgentSessionManager>,
    console: Arc<Console>,
    dir: PathBuf,
    providers: Arc<ImProviderStore>,
    agent: Arc<ImAgentConfigStore>,
    tasks: Arc<ImManagerStore>,
    active: Arc<manager::ActiveManagerWorkers>,
    logs: Arc<ImMessageLogStore>,
    events: Arc<ImEventStore>,
}

const HELP: &str = "仅支持已授权插件声明的业务指令。开发与管理需本人在本机权限面板单独开启。";

impl Inbox {
    pub(in crate::handlers::im_gateway) fn new(s: &ImGatewayService, binding: Binding) -> Self {
        Self {
            binding,
            session: fresh(),
            port: s.proxy_port,
            sessions: s.agent_session_manager.clone(),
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
            &self.tasks,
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
        if !plain(event) {
            return;
        }
        let Some(msg) = &event.message else { return };
        if (msg.text == "绑定管理" || msg.text.starts_with("执行管理 "))
            && (!p.owner_auth_enabled || owner(&p) != event.source.user_id.as_deref())
        {
            tracing::warn!("private Manager command denied: sender mismatch");
            return;
        }
        let reply = if crate::worker_runtime::im_gateway::is_im_gateway_worker_process() {
            let Some(epoch) = self.binding.epoch.clone() else {
                return;
            };
            let mut sanitized = event.clone();
            sanitized.raw_digest = None;
            if let Some(m) = &mut sanitized.message {
                m.raw_content = None;
            }
            crate::worker_runtime::im_broker::manager_notice(epoch, self.session.clone(), sanitized)
                .await
        } else {
            self.command(event, &msg.text).await.ok()
        }
        .unwrap_or_else(|| HELP.into());
        if self.live(event, |_, _, _| Ok(())).is_ok() {
            plugin_reply::notice(client, &p, event, &self.logs, reply).await;
        }
    }

    pub(super) async fn command(&self, event: &ImEvent, text: &str) -> Result<String> {
        if text == "绑定管理"
            || text.starts_with("执行管理 ")
            || text.starts_with("停止任务 ")
                && self
                    .live(event, |_, policy, _| Ok(policy.pairing.verified()))
                    .unwrap_or(false)
        {
            return self.manage(event, text).await;
        }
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
                    if policy.pairing.verified() {
                        return Err(DENY);
                    }
                    let id = text.strip_prefix("停止任务 ").ok_or(DENY)?;
                    let stop = self.prepare(p, id, now, policy.until.ok_or(DENY)?)?;
                    if policy.pending.len() >= 8
                        || policy.pending.iter().any(|s| s.task.task_id == id)
                    {
                        return Err(DENY);
                    }
                    policy.pending.push(stop);
                    policy.record(
                        Some((self.tasks.as_ref(), p.id.as_str())),
                        now,
                        "stop_task",
                        id,
                        "pending",
                    );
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
        let action = match &op {
            native::Operation::New => Operation::ProjectNew,
            native::Operation::Read(_) => Operation::ProjectRead,
            native::Operation::Write(..) => Operation::ProjectWrite,
            native::Operation::Check => Operation::ProjectCheck,
            native::Operation::Test => Operation::ProjectTest,
        };
        authorize(Caller::Project, action).map_err(|_| DENY)?;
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
            policy.record(
                Some((self.tasks.as_ref(), event.provider_id.as_str())),
                now,
                "develop",
                &project,
                state,
            );
            Ok(result.unwrap_or_else(|| {
                "隔离操作失败，请检查项目、文件、语法或测试用例。未安装插件。".into()
            }))
        })
    }

    async fn manage(&self, event: &ImEvent, text: &str) -> Result<String> {
        enum Plan {
            Notice(&'static str),
            Run(owner::Launch, u64),
        }
        let plan = self.live(event, |p, policy, now| {
            let execute = |policy: &mut Policy| {
                if !plain(event)
                    || !p.owner_auth_enabled
                    || owner(p) != event.source.user_id.as_deref()
                    || !matches!(policy.grant, Grant::Management)
                    || event.received_at <= policy.since
                    || event.received_at > now
                    || now - event.received_at > 120_000
                    || event.message.as_ref().is_none_or(|m| m.text != text)
                {
                    return Err(DENY);
                }
                let pair = text == "绑定管理";
                let persist = Some((self.tasks.as_ref(), p.id.as_str()));
                policy
                    .pairing
                    .claim(event, &self.session, policy.since, now, pair, persist)?;
                if pair {
                    policy.record(persist, now, "bind", "Owner", "pending");
                    return Ok(Plan::Notice(
                        "请在两分钟内刷新本机「权限与审批」，核对当前通道和账号并确认本人私聊。",
                    ));
                }
                if let Some(id) = text.strip_prefix("停止任务 ") {
                    authorize(Caller::Owner, Operation::TaskStop).map_err(|_| DENY)?;
                    let stop = self.prepare(p, id, now, policy.until.ok_or(DENY)?)?;
                    if !self
                        .active
                        .abort_exact(&self.tasks, &stop.task, stop.handle, now)
                    {
                        return Err(STALE);
                    }
                    self.sessions.release_active(&stop.task.worker_session_key);
                    policy.record(persist, now, Operation::TaskStop.id(), id, "success");
                    return Ok(Plan::Notice("已停止指定任务。"));
                }
                let (op, args) = owner::parse(text, self.port)?;
                policy.record(persist, now, op.id(), op.scope(), "authorized");
                // Spawn under the same lock as claim and revoke. Never wait here.
                let run = owner::launch(op, args, &self.dir)?;
                Ok(Plan::Run(run, policy.since))
            };
            execute(policy).inspect_err(|_| {
                policy.record(
                    Some((self.tasks.as_ref(), p.id.as_str())),
                    now,
                    "manager",
                    "private",
                    "denied",
                )
            })
        })?;
        let (mut run, since) = match plan {
            Plan::Notice(msg) => return Ok(msg.into()),
            Plan::Run(run, since) => (run, since),
        };
        let ok = matches!(tokio::time::timeout(std::time::Duration::from_secs(60),run.child.wait()).await,Ok(Ok(status)) if status.success());
        let outcome = if ok { "success" } else { "failed" };
        tracing::info!(operation=run.op.id(),risk=?run.op.risk(),outcome,"Owner command completed");
        self.live(event, |p, policy, now| {
            if policy.since != since || !policy.pairing.verified() {
                return Err(DENY);
            }
            policy.record(
                Some((self.tasks.as_ref(), p.id.as_str())),
                now,
                run.op.id(),
                run.op.scope(),
                outcome,
            );
            Ok(format!(
                "{} · {:?} · {}",
                run.op.id(),
                run.op.risk(),
                if ok {
                    "已执行"
                } else {
                    "未确认成功，请在本机核对，不要重复执行"
                }
            ))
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
            || (p.provider_type == ImProviderType::Feishu
                && (crate::im_gateway::feishu::card_action::plugin_decision(
                    e,
                    p.secret_ref.as_deref(),
                    now_ms(),
                )
                .is_some()
                    || crate::im_gateway::feishu::card_action::plugin_proposal_decision(
                        e,
                        p.secret_ref.as_deref(),
                        now_ms(),
                    )
                    .is_some())))
        && e.source.chat_id.as_deref().is_some_and(|s| !s.is_empty())
        && (p.provider_type != ImProviderType::Weixin || e.source.chat_id.as_deref() == Some(user))
        && (p.provider_type != ImProviderType::Feishu
            || owner(p) == Some(user)
            || p.effective_non_owner_dm_policy() == NonOwnerDmPolicy::Allow)
}

fn plain(event: &ImEvent) -> bool {
    event.message.as_ref().is_some_and(|m| {
        matches!(m.raw_type.as_deref(), Some("text" | "1"))
            && m.root_id.is_none()
            && m.parent_id.is_none()
            && m.reply_to.is_none()
            && m.thread_id.is_none()
            && m.doc_comment.is_none()
            && m.images.is_empty()
            && m.files.is_empty()
            && m.mentions.is_empty()
            && m.text.len() <= 40_000
    })
}

pub(crate) async fn control(
    s: &ImGatewayService,
    epoch: Epoch,
    session: String,
    event: ImEvent,
) -> Option<String> {
    if !plain(&event) || session.len() != 32 {
        return None;
    }
    let mut inbox = Inbox::new(
        s,
        Binding {
            manager: true,
            strict: true,
            epoch: Some(epoch),
        },
    );
    inbox.session = session;
    inbox
        .command(&event, &event.message.as_ref()?.text)
        .await
        .ok()
}
