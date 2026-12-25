use std::sync::Arc;

use bifrost_core::{BifrostError, Result};
use tracing::{info, warn};

use super::super::feishu::FeishuProvider;
use super::super::types::{ImProviderConfig, ImTarget};
use super::{
    build_feishu_progress_card, normalized_message_id, rollover_frozen_summary, truncate_one_line,
    FeishuProgressCardHandle, FeishuProgressCardSession, ImAgentProgressRegistry,
    ImAgentProgressSnapshot, ImProgressPhase, ProgressCardMessageInfo,
};

#[derive(Debug, Clone)]
pub struct ForceRolloverOptions<'a> {
    pub initial_message: &'a str,
    pub reply_to_message_id: Option<&'a str>,
    pub reply_in_thread: bool,
    pub freeze_notice: &'a str,
    pub new_card_notice: Option<&'a str>,
    pub previous_output_override: Option<&'a str>,
    pub preserve_runner_summary: bool,
}

pub(super) fn format_frozen_rollover_output(
    override_output: Option<&str>,
    current_output: &str,
    freeze_notice: &str,
) -> String {
    let base = override_output
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| current_output.trim());
    let marker = format!("> 🔒 {freeze_notice}");
    if base.is_empty() {
        marker
    } else if base.contains(&marker) {
        base.to_string()
    } else {
        format!("{base}\n\n{marker}")
    }
}

impl FeishuProgressCardSession {
    /// Force-rollover the current Feishu progress card (whether `Running`, `Finished`, or
    /// `Failed`) to a brand-new progress card at the bottom of the chat/thread, and freeze/seal
    /// the previous card cleanly without deleting or recalling it.
    ///
    /// - Emits the new card first; if sending fails, restores the previous handle/snapshot/routing
    ///   state intact and returns `Err` so a running worker keeps its active card and does not
    ///   lose progress updates.
    /// - Once the new card is emitted, detaches the old handle from future updates and freezes it
    ///   with `freeze_notice` (`streaming_mode: false`). Transient failures while freezing the old
    ///   card are logged and never fail the rollover or block the new card.
    pub async fn force_rollover_turn(
        &mut self,
        options: ForceRolloverOptions<'_>,
    ) -> Result<ProgressCardMessageInfo> {
        let previous_handle = self.handle.clone();
        let previous_snapshot = self.snapshot.clone();
        let previous_generation = self.generation;
        let previous_compact_card_mode = self.compact_card_mode;
        let previous_card_budget = self.card_budget;
        let previous_reply_to_message_id = self.reply_to_message_id.clone();
        let previous_reply_in_thread = self.reply_in_thread;
        let previous_turn_message_start = self.turn_message_start;

        let session_key = self.snapshot.session_key.clone();
        let mut next_snapshot = ImAgentProgressSnapshot::new(session_key, options.initial_message);
        next_snapshot.action_context = previous_snapshot.action_context.clone();
        if options.preserve_runner_summary {
            next_snapshot.runner = previous_snapshot.runner.clone();
        }
        if let Some(notice) = options
            .new_card_notice
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            next_snapshot.activity_notice = Some(truncate_one_line(notice, 80));
        }

        self.snapshot = next_snapshot;
        self.reply_to_message_id = normalized_message_id(options.reply_to_message_id);
        self.reply_in_thread = options.reply_in_thread;
        self.turn_message_start = self.message_history.len();

        if let Err(error) = self.send_initial_card().await {
            self.snapshot = previous_snapshot;
            self.handle = previous_handle;
            self.generation = previous_generation;
            self.compact_card_mode = previous_compact_card_mode;
            self.card_budget = previous_card_budget;
            self.reply_to_message_id = previous_reply_to_message_id;
            self.reply_in_thread = previous_reply_in_thread;
            self.turn_message_start = previous_turn_message_start;
            return Err(error);
        }

        let mut frozen_snapshot = previous_snapshot;
        if matches!(frozen_snapshot.phase, ImProgressPhase::Running) {
            frozen_snapshot.phase = ImProgressPhase::Finished;
        }
        frozen_snapshot.action_context = None;
        let freeze_notice = truncate_one_line(options.freeze_notice, 80);
        frozen_snapshot.activity_notice = Some(freeze_notice.clone());
        frozen_snapshot.output = format_frozen_rollover_output(
            options.previous_output_override,
            &frozen_snapshot.output,
            &freeze_notice,
        );
        self.freeze_previous_card_handle(previous_handle, &frozen_snapshot)
            .await;

        self.message_info().ok_or_else(|| {
            BifrostError::Network("new Feishu progress card handle missing after rollover".into())
        })
    }

    async fn freeze_previous_card_handle(
        &self,
        previous_handle: Option<FeishuProgressCardHandle>,
        frozen_snapshot: &ImAgentProgressSnapshot,
    ) {
        let Some(mut handle) = previous_handle else {
            return;
        };
        let card = build_feishu_progress_card(frozen_snapshot, false);
        let (sequence, uuid) = handle.next_sequence();
        if let Err(error) = self
            .feishu
            .update_card_entity(&self.provider, &handle.card_id, card, sequence, &uuid)
            .await
        {
            warn!(
                card_id = %handle.card_id,
                message_id = handle.message_id.as_deref().unwrap_or(""),
                error = %error,
                "failed to freeze previous Feishu progress card entity after rollover"
            );
        }
        let summary = rollover_frozen_summary(frozen_snapshot);
        let settings = serde_json::json!({
            "config": {
                "streaming_mode": false,
                "summary": {
                    "content": summary
                }
            }
        });
        let (sequence, uuid) = handle.next_sequence();
        if let Err(error) = self
            .feishu
            .update_card_settings(&self.provider, &handle.card_id, settings, sequence, &uuid)
            .await
        {
            warn!(
                card_id = %handle.card_id,
                message_id = handle.message_id.as_deref().unwrap_or(""),
                error = %error,
                "failed to close previous Feishu progress card streaming after rollover"
            );
        } else {
            info!(
                card_id = %handle.card_id,
                message_id = handle.message_id.as_deref().unwrap_or(""),
                "froze previous Feishu progress card after rollover"
            );
        }
    }
}

impl ImAgentProgressRegistry {
    /// Start a Feishu progress card session with explicit thread routing and optional initial
    /// activity notice (used for cold-start Worker progress cards after daemon restart).
    #[allow(clippy::too_many_arguments)]
    pub async fn start_feishu_with_routing(
        &self,
        session_key: &str,
        feishu: Arc<FeishuProvider>,
        provider: ImProviderConfig,
        target: ImTarget,
        initial_message: &str,
        reply_to_message_id: Option<&str>,
        reply_in_thread: bool,
        activity_notice: Option<&str>,
    ) -> Result<Arc<tokio::sync::Mutex<FeishuProgressCardSession>>> {
        self.start_feishu_with_routing_and_action_context(
            session_key,
            feishu,
            provider,
            target,
            initial_message,
            reply_to_message_id,
            reply_in_thread,
            activity_notice,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn start_feishu_with_routing_and_action_context(
        &self,
        session_key: &str,
        feishu: Arc<FeishuProvider>,
        provider: ImProviderConfig,
        target: ImTarget,
        initial_message: &str,
        reply_to_message_id: Option<&str>,
        reply_in_thread: bool,
        activity_notice: Option<&str>,
        action_context: Option<super::ProgressCardActionContext>,
    ) -> Result<Arc<tokio::sync::Mutex<FeishuProgressCardSession>>> {
        let mut snapshot = ImAgentProgressSnapshot::new(session_key, initial_message);
        snapshot.action_context = action_context;
        if let Some(notice) = activity_notice
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            snapshot.activity_notice = Some(truncate_one_line(notice, 80));
        }
        let mut session = if reply_in_thread {
            FeishuProgressCardSession::new_replying_in_thread(
                feishu,
                provider,
                target,
                snapshot,
                reply_to_message_id,
            )
        } else {
            FeishuProgressCardSession::new_replying_to(
                feishu,
                provider,
                target,
                snapshot,
                reply_to_message_id,
            )
        };
        session.start().await?;
        let session = Arc::new(tokio::sync::Mutex::new(session));
        self.register_feishu_session(session_key, Arc::clone(&session))
            .await;
        Ok(session)
    }

    /// Force-rollover an existing Feishu progress card session regardless of whether it is
    /// `Running`, `Finished`, or `Failed`. Returns `None` if no in-memory session exists for
    /// `session_key`.
    pub async fn force_rollover_existing(
        &self,
        session_key: &str,
        options: ForceRolloverOptions<'_>,
    ) -> Option<Result<ProgressCardMessageInfo>> {
        let session = self
            .sessions
            .get(session_key)
            .map(|entry| Arc::clone(entry.value()))?;
        let result = session.lock().await.force_rollover_turn(options).await;
        if result.is_ok() {
            self.ensure_feishu_heartbeat(session_key, session).await;
        }
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;
    use std::sync::Arc;

    use bifrost_agent::AgentTurnProgressEvent;

    use super::*;
    use crate::im_gateway::progress_card::tests::{
        mock_feishu_provider, mock_progress_target, spawn_mock_feishu_progress_server,
        spawn_mock_feishu_progress_server_with_card_update_failure,
        spawn_mock_feishu_progress_server_with_send_failure,
    };
    use crate::im_gateway::progress_card::ProgressRunnerSummary;

    #[test]
    fn format_frozen_rollover_output_handles_empty_existing_override_and_dedup() {
        let notice = "已收到新指令，本卡片已冻结，最新进度见下方新卡片";
        assert_eq!(
            format_frozen_rollover_output(None, "", notice),
            format!("> 🔒 {notice}")
        );
        assert_eq!(
            format_frozen_rollover_output(None, "Turn 1 summary", notice),
            format!("Turn 1 summary\n\n> 🔒 {notice}")
        );
        assert_eq!(
            format_frozen_rollover_output(Some("Override summary"), "Old", notice),
            format!("Override summary\n\n> 🔒 {notice}")
        );
        let already = format!("Turn 1 summary\n\n> 🔒 {notice}");
        assert_eq!(
            format_frozen_rollover_output(None, &already, notice),
            already
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn force_rollover_finished_and_failed_cards_preserves_phase_freezes_old_and_rearms_heartbeat(
    ) {
        let server = spawn_mock_feishu_progress_server().await;
        let registry = ImAgentProgressRegistry::new();
        let session = registry
            .start_feishu(
                "mgr-worker:p:wt_1",
                Arc::new(FeishuProvider::new()),
                mock_feishu_provider(&server.base_url),
                mock_progress_target(),
                "[Worker] Fix (wt_1 · codex)",
            )
            .await
            .expect("start initial worker card");

        registry
            .finish(
                "mgr-worker:p:wt_1",
                Some("Turn 1 failed with exit 1".to_string()),
                true,
            )
            .await
            .expect("finish failed card");
        {
            let mut guard = session.lock().await;
            assert_eq!(guard.snapshot().phase, ImProgressPhase::Failed);
            // Simulate old heartbeat having exited after terminal phase.
            guard.heartbeat_active = false;
        }

        let rolled = registry
            .force_rollover_existing(
                "mgr-worker:p:wt_1",
                ForceRolloverOptions {
                    initial_message: "[Worker] Fix (wt_1 · codex)",
                    reply_to_message_id: None,
                    reply_in_thread: false,
                    freeze_notice: "任务已发起重试，本卡片已冻结，最新进度见下方新卡片",
                    new_card_notice: Some("任务重试执行中"),
                    previous_output_override: None,
                    preserve_runner_summary: false,
                },
            )
            .await
            .expect("session existed")
            .expect("force rollover succeeded");

        assert_eq!(rolled.card_id, "card_2");
        assert_eq!(rolled.message_id.as_deref(), Some("om_2"));
        assert_eq!(server.card_counter.load(Ordering::SeqCst), 2);
        assert_eq!(server.message_counter.load(Ordering::SeqCst), 2);
        assert_eq!(server.recall_counter.load(Ordering::SeqCst), 0);

        // Heartbeat must be re-armed on the newly running session.
        let guard = session.lock().await;
        assert_eq!(guard.snapshot().phase, ImProgressPhase::Running);
        assert!(guard.heartbeat_active);
        assert_eq!(
            guard.snapshot().activity_notice.as_deref(),
            Some("任务重试执行中")
        );
        drop(guard);

        // Frozen card update must preserve original failure output + freeze notice.
        let updates = server
            .card_update_payloads
            .lock()
            .expect("card update payloads")
            .clone();
        let last_update = updates.last().expect("freeze update recorded");
        assert!(last_update.contains("Turn 1 failed with exit 1"));
        assert!(last_update.contains("任务已发起重试，本卡片已冻结，最新进度见下方新卡片"));
        assert!(last_update.contains("失败"));
        assert!(last_update.contains("\"streaming_mode\":false"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn force_rollover_running_card_preserves_runner_thread_routing_and_degrades_on_freeze_error(
    ) {
        // Inject a failure on the old-card update_card_entity call (1st PUT /cards/{id}).
        let server = spawn_mock_feishu_progress_server_with_card_update_failure(Some(1)).await;
        let registry = ImAgentProgressRegistry::new();
        let session = registry
            .start_feishu_with_routing(
                "mgr-worker:p:wt_steer",
                Arc::new(FeishuProvider::new()),
                mock_feishu_provider(&server.base_url),
                mock_progress_target(),
                "[Worker] Thread Task (wt_steer · codex)",
                Some("om_thread_root_1"),
                true,
                None,
            )
            .await
            .expect("start thread-bound worker card");

        registry
            .update_runner_summary(
                "mgr-worker:p:wt_steer",
                ProgressRunnerSummary {
                    runner_id: "codex".to_string(),
                    adapter: "codex".to_string(),
                    model: Some("gpt-5.4".to_string()),
                    model_source: Some("config".to_string()),
                    reasoning_effort: Some("high".to_string()),
                    work_dir: Some("/tmp/repo".to_string()),
                    external_thread_id: Some("thr_1".to_string()),
                    external_conversation_id: None,
                    reasoning_summary: None,
                    reasoning_source: None,
                    weekly_usage: None,
                    token_usage: None,
                },
            )
            .await;

        let rolled = registry
            .force_rollover_existing(
                "mgr-worker:p:wt_steer",
                ForceRolloverOptions {
                    initial_message: "[Worker] Thread Task (wt_steer · codex)",
                    reply_to_message_id: Some("om_thread_root_1"),
                    reply_in_thread: true,
                    freeze_notice: "已收到实时引导指令，本卡片已冻结，最新进度见下方新卡片",
                    new_card_notice: Some("已注入实时引导，继续执行中"),
                    previous_output_override: None,
                    preserve_runner_summary: true,
                },
            )
            .await
            .expect("session existed")
            .expect("freeze error must not block sending new card");

        assert_eq!(rolled.card_id, "card_2");
        assert_eq!(rolled.message_id.as_deref(), Some("om_2"));

        // Verify thread routing preserved on both initial and rolled-over cards.
        let paths = server.message_paths.lock().expect("paths").clone();
        assert_eq!(
            paths,
            vec![
                "/open-apis/im/v1/messages/om_thread_root_1/reply",
                "/open-apis/im/v1/messages/om_thread_root_1/reply",
            ]
        );
        let payloads = server.message_payloads.lock().expect("payloads").clone();
        assert_eq!(payloads[0]["reply_in_thread"], true);
        assert_eq!(payloads[1]["reply_in_thread"], true);

        // Runner summary preserved across live steer rollover.
        let guard = session.lock().await;
        assert_eq!(
            guard
                .snapshot()
                .runner
                .as_ref()
                .and_then(|r| r.model.as_deref()),
            Some("gpt-5.4")
        );
        drop(guard);

        // Subsequent progress events apply to card_2 only, never card_1.
        registry
            .apply_event(
                "mgr-worker:p:wt_steer",
                AgentTurnProgressEvent::AssistantFinal {
                    content: "Steered output".to_string(),
                },
            )
            .await;
        let guard = session.lock().await;
        assert_eq!(guard.message_info().unwrap().card_id, "card_2");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn force_rollover_send_failure_restores_previous_running_session() {
        // Fail sending message #2 so rollover cannot emit a new card.
        let server = spawn_mock_feishu_progress_server_with_send_failure(Some(2)).await;
        let registry = ImAgentProgressRegistry::new();
        let session = registry
            .start_feishu(
                "mgr-worker:p:wt_fail_send",
                Arc::new(FeishuProvider::new()),
                mock_feishu_provider(&server.base_url),
                mock_progress_target(),
                "[Worker] Resilient",
            )
            .await
            .expect("start initial card");

        let err = registry
            .force_rollover_existing(
                "mgr-worker:p:wt_fail_send",
                ForceRolloverOptions {
                    initial_message: "[Worker] Resilient",
                    reply_to_message_id: None,
                    reply_in_thread: false,
                    freeze_notice: "freeze",
                    new_card_notice: Some("new"),
                    previous_output_override: None,
                    preserve_runner_summary: true,
                },
            )
            .await
            .expect("session existed")
            .expect_err("send failure must abort rollover");
        assert!(
            err.to_string().contains("send denied") || err.to_string().contains("99991664"),
            "unexpected error: {err}"
        );

        let guard = session.lock().await;
        assert_eq!(guard.snapshot().phase, ImProgressPhase::Running);
        assert_eq!(guard.message_info().unwrap().card_id, "card_1");
        assert_eq!(
            guard.message_info().unwrap().message_id.as_deref(),
            Some("om_1")
        );
        assert_eq!(server.card_update_counter.load(Ordering::SeqCst), 0);
        assert_eq!(server.settings_update_counter.load(Ordering::SeqCst), 0);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn force_rollover_returns_none_when_session_missing_from_registry() {
        let registry = ImAgentProgressRegistry::new();
        assert!(registry
            .force_rollover_existing(
                "mgr-worker:p:missing",
                ForceRolloverOptions {
                    initial_message: "[Worker] Missing",
                    reply_to_message_id: None,
                    reply_in_thread: false,
                    freeze_notice: "freeze",
                    new_card_notice: None,
                    previous_output_override: None,
                    preserve_runner_summary: false,
                },
            )
            .await
            .is_none());
    }
}
