use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use super::delivery::Intent;
use super::weixin::now_ms;
use bifrost_agent::AgentTurnProgressEvent;
use tracing::warn;

use super::types::{ImProviderConfig, ImTarget};
use super::weixin::{WeixinProvider, WeixinToolProgress};

struct PendingToolCall {
    tool_name: String,
    arguments_key: String,
    tool_call_id: Option<String>,
    sequence: u64,
}

pub(super) struct PreparedWeixinProgress {
    client_msg_id: String,
    tool_name: String,
    tool_call_id: Option<String>,
    finished_status: Option<&'static str>,
}

pub struct WeixinProgressSession {
    provider: Arc<WeixinProvider>,
    config: ImProviderConfig,
    target: ImTarget,
    channel_run_id: String,
    next_sequence: u64,
    plan: Option<String>,
    pending_tools: VecDeque<PendingToolCall>,
    typing_shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    typing_task: Option<tokio::task::JoinHandle<()>>,
}

impl WeixinProgressSession {
    pub async fn start(
        provider: Arc<WeixinProvider>,
        config: ImProviderConfig,
        target: ImTarget,
    ) -> Self {
        let channel_run_id = provider.begin_channel_run(&config, &target);
        let mut session = Self {
            provider,
            config,
            target,
            channel_run_id,
            next_sequence: 0,
            plan: None,
            pending_tools: VecDeque::new(),
            typing_shutdown: None,
            typing_task: None,
        };
        session.start_typing().await;
        session
    }

    #[cfg(test)]
    pub(crate) async fn start_for_test(
        provider: Arc<WeixinProvider>,
        config: ImProviderConfig,
        target: ImTarget,
        keepalive_interval: Duration,
    ) -> Self {
        let channel_run_id = provider.begin_channel_run(&config, &target);
        let mut session = Self {
            provider,
            config,
            target,
            channel_run_id,
            next_sequence: 0,
            plan: None,
            pending_tools: VecDeque::new(),
            typing_shutdown: None,
            typing_task: None,
        };
        session.start_typing_with_interval(keepalive_interval).await;
        session
    }

    pub fn channel_run_id(&self) -> &str {
        &self.channel_run_id
    }

    async fn start_typing(&mut self) {
        self.start_typing_with_interval(Duration::from_secs(5))
            .await;
    }

    async fn start_typing_with_interval(&mut self, keepalive_interval: Duration) {
        let provider = Arc::clone(&self.provider);
        let config = self.config.clone();
        let target = self.target.clone();
        let run = self.channel_run_id.clone();
        let label = task_label(&target, &run);
        let interval_ms = keepalive_interval.as_millis() as u64;
        let Ok(lead) = provider.window(&config, &target.receive_id, true, |state| {
            let now = now_ms();
            state.activity.retain(|_, (until, _)| *until > now);
            state
                .activity
                .insert(run.clone(), (now + 30_000, format!("{label} 正在准备")));
            Ok(state.claim_typing(now, interval_ms))
        }) else {
            return;
        };
        // Typing is optional. A missing ticket must never suppress the visible summary.
        let ticket = tokio::time::timeout(Duration::from_secs(1), async {
            for _ in 0..2 {
                let ticket = provider.typing_ticket(&config, &target).await.ok()?;
                if !lead
                    || provider
                        .send_typing_status(&config, &target, &ticket, 1)
                        .await
                        .is_ok()
                {
                    return Some(ticket);
                }
                provider.invalidate_typing_ticket(&config, &target);
            }
            None
        })
        .await
        .ok()
        .flatten();
        let (shutdown_tx, mut shutdown_rx) = tokio::sync::oneshot::channel();
        self.typing_shutdown = Some(shutdown_tx);
        self.typing_task = Some(tokio::spawn(async move {
            let mut interval = tokio::time::interval(keepalive_interval);
            interval.tick().await;
            let started = tokio::time::Instant::now();
            loop {
                tokio::select! {
                    biased;
                    _ = &mut shutdown_rx => break,
                    _ = interval.tick() => {}
                }
                let heartbeat = provider.window(&config, &target.receive_id, true, |state| {
                    let now = now_ms();
                    state.activity.retain(|_, (until, _)| *until > now);
                    if let Some(entry) = state.activity.get_mut(&run) {
                        entry.0 = now + 30_000;
                    }
                    let lead = state.claim_typing(now, interval_ms);
                    if state.summary
                        || state.blocked.is_some()
                        || started.elapsed() < Duration::from_secs(5)
                    {
                        return Ok((lead, None));
                    }
                    let rows = state
                        .activity
                        .values()
                        .take(8)
                        .map(|(_, value)| value.clone())
                        .collect::<Vec<_>>()
                        .join("\n");
                    let summary = format!(
                        "执行进度（{} 项）\n{rows}\n下一步：核对结果并汇报。可回复任务号查询详情。",
                        state.activity.len()
                    );
                    Ok((lead, Some(summary)))
                });
                let Ok((lead, summary)) = heartbeat else {
                    break;
                };
                if let Some(text) = summary {
                    let _ = provider
                        .text_intent(&config, &target, &text, None, Intent::Summary)
                        .await;
                }
                if let (true, Some(ticket)) = (lead, ticket.as_ref()) {
                    if provider
                        .send_typing_status(&config, &target, ticket, 1)
                        .await
                        .is_err()
                    {
                        provider.invalidate_typing_ticket(&config, &target);
                    }
                }
            }
            let last = provider
                .window(&config, &target.receive_id, true, |state| {
                    state.activity.remove(&run);
                    state.activity.retain(|_, (until, _)| *until > now_ms());
                    if state.activity.is_empty() {
                        state.typing_until = 0;
                        return Ok(true);
                    }
                    Ok(false)
                })
                .unwrap_or(false);
            if let (true, Some(ticket)) = (last, ticket) {
                let _ = provider
                    .send_typing_status(&config, &target, &ticket, 2)
                    .await;
            }
            if target.id.starts_with("worker:") {
                provider.end_channel_run(&config, &target, &run);
            }
        }));
    }

    pub(super) fn prepare_events(
        &mut self,
        events: Vec<AgentTurnProgressEvent>,
    ) -> Vec<PreparedWeixinProgress> {
        let mut prepared = Vec::new();
        let mut stage = None;
        for event in events {
            match event {
                AgentTurnProgressEvent::ToolStarted {
                    tool_name,
                    arguments,
                } => {
                    stage = Some(format!("正在{}", public_action(&tool_name)));
                    self.next_sequence = self.next_sequence.saturating_add(1);
                    let tool_call_id = format!(
                        "{}-tool-{:04}",
                        self.channel_run_id.chars().take(8).collect::<String>(),
                        self.next_sequence
                    );
                    let client_id = format!("{}-{}-start", self.channel_run_id, self.next_sequence);
                    prepared.push(PreparedWeixinProgress {
                        client_msg_id: client_id,
                        tool_name: tool_name.clone(),
                        tool_call_id: Some(tool_call_id.clone()),
                        finished_status: None,
                    });
                    self.pending_tools.push_back(PendingToolCall {
                        tool_name,
                        arguments_key: normalize_arguments_key(&arguments),
                        tool_call_id: Some(tool_call_id),
                        sequence: self.next_sequence,
                    });
                }
                AgentTurnProgressEvent::ToolFinished { log, .. } => {
                    let arguments_key = normalize_arguments_key(&log.arguments);
                    let position = self
                        .pending_tools
                        .iter()
                        .position(|pending| {
                            pending.tool_name == log.tool_name
                                && pending.arguments_key == arguments_key
                        })
                        .or_else(|| {
                            let mut matches = self
                                .pending_tools
                                .iter()
                                .enumerate()
                                .filter(|(_, pending)| pending.tool_name == log.tool_name);
                            let first = matches.next().map(|(position, _)| position);
                            first.filter(|_| matches.next().is_none())
                        });
                    let Some(pending) =
                        position.and_then(|position| self.pending_tools.remove(position))
                    else {
                        continue;
                    };
                    stage = Some(format!(
                        "{}{}",
                        public_action(&log.tool_name),
                        if log.success {
                            "完成"
                        } else {
                            "失败，正在检查"
                        }
                    ));
                    let client_id = format!("{}-{}-result", self.channel_run_id, pending.sequence);
                    prepared.push(PreparedWeixinProgress {
                        client_msg_id: client_id,
                        tool_name: pending.tool_name,
                        tool_call_id: pending.tool_call_id,
                        finished_status: Some(if log.success { "success" } else { "failed" }),
                    });
                }
                AgentTurnProgressEvent::PlanUpdated { steps, .. } => {
                    let done = steps
                        .iter()
                        .filter(|step| step.status == bifrost_agent::PlanStepStatus::Completed)
                        .count();
                    self.plan = Some(format!("计划已完成 {done}/{} 步 · ", steps.len()));
                    stage.get_or_insert_with(|| "核对计划".to_owned());
                }
                _ => {}
            }
        }
        if let Some(stage) = stage {
            let _ = self
                .provider
                .window(&self.config, &self.target.receive_id, true, |state| {
                    if let Some(entry) = state.activity.get_mut(&self.channel_run_id) {
                        entry.1 = format!(
                            "{} · {}{stage}（工具 {} 次）",
                            task_label(&self.target, &self.channel_run_id),
                            self.plan.as_deref().unwrap_or_default(),
                            self.next_sequence
                        );
                    }
                    Ok(())
                });
        }
        prepared
    }

    pub(super) fn prepare_delivery(
        &mut self,
        events: Vec<AgentTurnProgressEvent>,
    ) -> (
        Arc<WeixinProvider>,
        ImProviderConfig,
        ImTarget,
        String,
        Vec<PreparedWeixinProgress>,
    ) {
        let prepared = self.prepare_events(events);
        (
            Arc::clone(&self.provider),
            self.config.clone(),
            self.target.clone(),
            self.channel_run_id.clone(),
            prepared,
        )
    }

    pub(super) async fn deliver_prepared(
        provider: Arc<WeixinProvider>,
        config: ImProviderConfig,
        target: ImTarget,
        channel_run_id: String,
        prepared: Vec<PreparedWeixinProgress>,
    ) {
        if !WeixinProvider::native_tools(&config) {
            return;
        }
        for progress in prepared {
            let finished = progress.finished_status.is_some();
            if let Err(error) = provider
                .send_tool_progress(
                    &config,
                    &target,
                    WeixinToolProgress {
                        channel_run_id: &channel_run_id,
                        client_msg_id: &progress.client_msg_id,
                        tool_name: safe_tool(&progress.tool_name),
                        tool_call_id: progress.tool_call_id.as_deref(),
                        finished_status: progress.finished_status,
                    },
                )
                .await
            {
                warn!(
                    provider_id = %config.id,
                    tool_name = safe_tool(&progress.tool_name),
                    error = %error,
                    finished,
                    "failed to send weixin tool progress"
                );
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn apply_events(&mut self, events: Vec<AgentTurnProgressEvent>) {
        let (provider, config, target, channel_run_id, prepared) = self.prepare_delivery(events);
        Self::deliver_prepared(provider, config, target, channel_run_id, prepared).await;
    }

    pub async fn finish(&mut self) {
        if let Some(shutdown) = self.typing_shutdown.take() {
            let _ = shutdown.send(());
        }
        let unfinished = self
            .pending_tools
            .drain(..)
            .map(|pending| PreparedWeixinProgress {
                client_msg_id: format!("{}-{}-result", self.channel_run_id, pending.sequence),
                tool_name: pending.tool_name,
                tool_call_id: pending.tool_call_id,
                finished_status: Some("failed"),
            })
            .collect();
        Self::deliver_prepared(
            self.provider.clone(),
            self.config.clone(),
            self.target.clone(),
            self.channel_run_id.clone(),
            unfinished,
        )
        .await;
        if let Some(mut task) = self.typing_task.take() {
            if tokio::time::timeout(Duration::from_secs(5), &mut task)
                .await
                .is_err()
            {
                task.abort();
            }
        }
    }
}

impl Drop for WeixinProgressSession {
    fn drop(&mut self) {
        if let Some(shutdown) = self.typing_shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

fn task_label(target: &ImTarget, run: &str) -> String {
    target
        .id
        .strip_prefix("worker:")
        .map(str::to_owned)
        .unwrap_or_else(|| format!("主任务 {}", run.chars().take(8).collect::<String>()))
}

fn safe_tool(name: &str) -> &str {
    match name {
        "read_file" | "write_file" | "apply_patch" | "exec_command" | "shell" | "search"
        | "web_search" | "update_plan" => name,
        _ => "tool",
    }
}

fn public_action(name: &str) -> &'static str {
    match safe_tool(name) {
        "read_file" => "读取资料",
        "write_file" | "apply_patch" => "更新文件",
        "search" | "web_search" => "检索资料",
        "update_plan" => "更新计划",
        "shell" | "exec_command" => "执行命令",
        _ => "调用工具",
    }
}

fn normalize_arguments_key(arguments: &str) -> String {
    arguments.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::im_gateway::types::ImProviderType;

    #[tokio::test]
    async fn finish_aborts_a_typing_task_that_ignores_shutdown() {
        let typing_task = tokio::spawn(std::future::pending::<()>());
        let abort_handle = typing_task.abort_handle();
        let mut session = WeixinProgressSession {
            provider: Arc::new(WeixinProvider::new()),
            config: ImProviderConfig {
                id: "weixin-test".to_string(),
                provider_type: ImProviderType::Weixin,
                display_name: "Weixin Test".to_string(),
                enabled: true,
                base_url: None,
                app_id: None,
                secret_ref: None,
                owner_open_id: None,
                owner_auth_enabled: true,
                non_owner_dm_policy: Default::default(),
                event_connection_enabled: false,
                event_types: Vec::new(),
                agent_config: None,
                group_thread_auto_follow: None,
                created_at: 0,
                updated_at: 0,
            },
            target: ImTarget {
                id: "target".to_string(),
                provider_id: "weixin-test".to_string(),
                display_name: "Target".to_string(),
                receive_id_type: "open_id".to_string(),
                receive_id: "user".to_string(),
                default_msg_type: "text".to_string(),
                enabled: true,
                created_at: 0,
                updated_at: 0,
            },
            channel_run_id: "run".to_string(),
            next_sequence: 0,
            plan: None,
            pending_tools: VecDeque::new(),
            typing_shutdown: None,
            typing_task: Some(typing_task),
        };

        session.finish().await;
        tokio::task::yield_now().await;

        assert!(abort_handle.is_finished());
        assert!(session.typing_task.is_none());
    }
}
