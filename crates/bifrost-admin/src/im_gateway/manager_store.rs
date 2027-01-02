use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

pub const MAX_MANAGER_DISPATCH_DEPTH: u32 = 1;
pub const WORKER_SESSION_KEY_PREFIX: &str = "mgr-worker:";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagerTaskStatus {
    Queued,
    Running,
    NeedsInput,
    Completed,
    Failed,
    Stopped,
    Archived,
}

impl ManagerTaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::NeedsInput => "needs_input",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Stopped => "stopped",
            Self::Archived => "archived",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "queued" => Some(Self::Queued),
            "running" => Some(Self::Running),
            "needs_input" => Some(Self::NeedsInput),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "stopped" => Some(Self::Stopped),
            "archived" => Some(Self::Archived),
            _ => None,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Queued | Self::Running | Self::NeedsInput)
    }

    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Stopped | Self::Archived
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagerTaskRole {
    Worker,
    Adopted,
}

impl ManagerTaskRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Adopted => "adopted",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "adopted" => Self::Adopted,
            _ => Self::Worker,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingWorkerQuestion {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_prompt_id: Option<String>,
    pub question: String,
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice_card_message_id: Option<String>,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerTask {
    pub task_id: String,
    pub provider_id: String,
    pub parent_session_key: String,
    pub worker_session_key: String,
    pub name: String,
    pub role: ManagerTaskRole,
    pub depth: u32,
    pub runner_id: String,
    pub adapter: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub prompt: String,
    pub work_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_repo_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_call_id: Option<String>,
    pub status: ManagerTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub im_receive_id_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub im_receive_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub im_reply_to_message_id: Option<String>,
    #[serde(default)]
    pub im_reply_in_thread: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub im_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress_card_message_id: Option<String>,
    pub show_progress_card: bool,
    pub notify_parent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_question: Option<PendingWorkerQuestion>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted_external_session_id: Option<String>,
    pub created_at: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
}

impl ManagerTask {
    /// Whether outbound IM messages for this worker (progress cards, choice cards, callbacks)
    /// should reply inside a Feishu thread (`reply_in_thread = true`).
    pub fn should_reply_in_thread(&self) -> bool {
        self.im_reply_in_thread
            || self
                .im_thread_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|v| !v.is_empty())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerWorkerAnchor {
    pub provider_id: String,
    pub message_id: String,
    pub task_id: String,
    pub chat_id: String,
    pub worker_session_key: String,
    pub manager_session_key: String,
    pub kind: String,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagerTaskEvent {
    pub id: i64,
    pub task_id: String,
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub content: String,
    pub created_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingManagerFollowUps {
    pub provider_id: String,
    pub session_key: String,
    pub suggestions: Vec<String>,
    pub created_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Default)]
pub struct ManagerTaskFilter {
    pub provider_id: Option<String>,
    pub parent_session_key: Option<String>,
    pub status: Option<ManagerTaskStatus>,
    pub statuses: Vec<ManagerTaskStatus>,
    pub runner: Option<String>,
    pub search: Option<String>,
    pub include_archived: bool,
    pub offset: Option<usize>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct ManagerTaskPage {
    pub tasks: Vec<ManagerTask>,
    pub total: usize,
    pub counts_by_status: BTreeMap<String, usize>,
}

pub(crate) mod repository;
pub(crate) mod sqlite;
/// All task, authority and mailbox operations for this instance share one repository.
pub struct ImManagerStore {
    repo: Box<dyn repository::ManagerRepository>,
}
impl ImManagerStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            repo: crate::database::registry::manager(data_dir),
        }
    }
}
#[cfg(test)]
pub(crate) use tests::sample_task;

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn sample_task(
        task_id: &str,
        provider_id: &str,
        status: ManagerTaskStatus,
    ) -> ManagerTask {
        ManagerTask {
            task_id: task_id.to_string(),
            provider_id: provider_id.to_string(),
            parent_session_key: format!("{provider_id}:ou_owner"),
            worker_session_key: format!("{WORKER_SESSION_KEY_PREFIX}{provider_id}:{task_id}"),
            name: format!("Task {task_id}"),
            role: ManagerTaskRole::Worker,
            depth: 1,
            runner_id: "codex".to_string(),
            adapter: "codex".to_string(),
            model: None,
            reasoning_effort: None,
            prompt: "Run checks".to_string(),
            work_dir: "/tmp/repo".to_string(),
            source_repo_dir: None,
            worktree_path: None,
            worktree_branch: None,
            device_selector: None,
            device_name: None,
            remote_call_id: None,
            status,
            im_receive_id_type: Some("chat_id".to_string()),
            im_receive_id: Some("oc_chat".to_string()),
            im_reply_to_message_id: None,
            im_reply_in_thread: false,
            im_thread_id: None,
            progress_card_message_id: None,
            show_progress_card: true,
            notify_parent: true,
            pending_question: None,
            latest_run_id: None,
            summary: None,
            error: None,
            last_event_summary: None,
            adopted_external_session_id: None,
            created_at: 1_000,
            updated_at: 1_000,
            started_at: Some(1_000),
            finished_at: None,
        }
    }

    #[test]
    fn task_crud_filters_anchors_and_events_roundtrip() {
        let temp = tempfile::tempdir().expect("temp dir");
        let store = ImManagerStore::new(temp.path());
        assert!(store.db_path().ends_with("im_manager.db"));

        let t1 = sample_task("wt_1", "feishu-a", ManagerTaskStatus::Running);
        let t2 = sample_task("wt_2", "feishu-a", ManagerTaskStatus::Completed);
        let t3 = sample_task("wt_3", "feishu-b", ManagerTaskStatus::Archived);
        store.create_task(&t1).expect("create t1");
        store.create_task(&t2).expect("create t2");
        store.create_task(&t3).expect("create t3");

        assert_eq!(store.count_active_tasks("feishu-a").unwrap(), 1);
        assert_eq!(store.count_provider_tasks("feishu-a").unwrap(), (1, 2));
        assert!(store.is_worker_session(&t1.worker_session_key));
        assert!(!store.is_worker_session("feishu-a:ou_owner"));

        let active_a = store
            .list_tasks(&ManagerTaskFilter {
                provider_id: Some("feishu-a".to_string()),
                status: Some(ManagerTaskStatus::Running),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(active_a.len(), 1);
        assert_eq!(active_a[0].task_id, "wt_1");

        let all_non_archived = store.list_tasks(&ManagerTaskFilter::default()).unwrap();
        assert_eq!(all_non_archived.len(), 2);

        let all_with_archived = store
            .list_tasks(&ManagerTaskFilter {
                include_archived: true,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(all_with_archived.len(), 3);

        store
            .set_progress_card_message_id("wt_1", "om_card_1", 2_000)
            .unwrap();
        store
            .upsert_worker_anchor(&ManagerWorkerAnchor {
                provider_id: "feishu-a".to_string(),
                message_id: "om_card_1".to_string(),
                task_id: "wt_1".to_string(),
                chat_id: "oc_chat".to_string(),
                worker_session_key: t1.worker_session_key.clone(),
                manager_session_key: t1.parent_session_key.clone(),
                kind: "progress_card".to_string(),
                created_at: 2_000,
            })
            .unwrap();

        let (anchor, resolved_task) = store
            .resolve_worker_anchor("feishu-a", &["om_missing", "om_card_1"])
            .unwrap()
            .expect("resolved anchor");
        assert_eq!(anchor.message_id, "om_card_1");
        assert_eq!(resolved_task.task_id, "wt_1");
        assert_eq!(
            resolved_task.progress_card_message_id.as_deref(),
            Some("om_card_1")
        );
        assert!(store
            .resolve_worker_anchor("feishu-b", &["om_card_1"])
            .unwrap()
            .is_none());

        store
            .set_pending_question(
                "wt_1",
                Some(&PendingWorkerQuestion {
                    input_prompt_id: None,
                    question: "Proceed with migration?".to_string(),
                    options: vec!["Approve".to_string(), "Cancel".to_string()],
                    choice_card_message_id: Some("om_choice_1".to_string()),
                    created_at: 3_000,
                }),
                Some(ManagerTaskStatus::NeedsInput),
                3_000,
            )
            .unwrap();
        let reloaded = store.get_task("wt_1").unwrap().unwrap();
        assert_eq!(reloaded.status, ManagerTaskStatus::NeedsInput);
        assert_eq!(
            reloaded.pending_question.unwrap().options,
            vec!["Approve".to_string(), "Cancel".to_string()]
        );

        store
            .append_task_event("wt_1", "tool_started", Some("exec"), "cargo test", 4_000)
            .unwrap();
        store
            .append_task_event("wt_1", "completed", None, "All tests passed", 5_000)
            .unwrap();
        let events = store.list_task_events("wt_1", 10).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_type, "tool_started");
        assert_eq!(events[1].content, "All tests passed");

        store
            .update_task_state(
                "wt_1",
                ManagerTaskStatus::Completed,
                Some("run-123"),
                Some("Done"),
                None,
                None,
                None,
                Some(5_000),
                5_000,
            )
            .unwrap();
        let finished = store.get_task("wt_1").unwrap().unwrap();
        assert_eq!(finished.status, ManagerTaskStatus::Completed);
        assert_eq!(finished.summary.as_deref(), Some("Done"));
        assert_eq!(finished.finished_at, Some(5_000));
        assert!(finished.status.is_terminal());
        assert!(!finished.status.is_active());

        let stale = sample_task("wt_stale", "feishu-a", ManagerTaskStatus::Running);
        store.create_task(&stale).unwrap();
        assert_eq!(store.reconcile_interrupted_tasks(6_000).unwrap(), 1);
        let reconciled = store.get_task("wt_stale").unwrap().unwrap();
        assert_eq!(reconciled.status, ManagerTaskStatus::Failed);
        assert!(reconciled
            .error
            .as_deref()
            .unwrap_or("")
            .contains("interrupted by Bifrost service restart"));
    }

    #[test]
    fn status_and_role_parsers_handle_known_and_unknown_values() {
        for status in [
            ManagerTaskStatus::Queued,
            ManagerTaskStatus::Running,
            ManagerTaskStatus::NeedsInput,
            ManagerTaskStatus::Completed,
            ManagerTaskStatus::Failed,
            ManagerTaskStatus::Stopped,
            ManagerTaskStatus::Archived,
        ] {
            assert_eq!(ManagerTaskStatus::parse(status.as_str()), Some(status));
        }
        assert_eq!(ManagerTaskStatus::parse("unknown"), None);
        assert_eq!(ManagerTaskRole::parse("adopted"), ManagerTaskRole::Adopted);
        assert_eq!(ManagerTaskRole::parse("worker"), ManagerTaskRole::Worker);
        assert_eq!(ManagerTaskRole::parse("other"), ManagerTaskRole::Worker);
    }

    #[test]
    fn list_tasks_page_supports_multi_status_runner_search_and_pagination() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = ImManagerStore::new(dir.path());

        let mut t1 = sample_task("wt_alpha", "feishu-a", ManagerTaskStatus::Running);
        t1.name = "优化飞书渲染".to_string();
        t1.runner_id = "Codex".to_string();
        t1.adapter = "codex".to_string();
        t1.worktree_branch = Some("feat/feishu-render".to_string());
        t1.work_dir = "/srv/repos/bifrost".to_string();
        t1.updated_at = 5_000;

        let mut t2 = sample_task("wt_beta", "feishu-a", ManagerTaskStatus::NeedsInput);
        t2.name = "Inspect VPN routes".to_string();
        t2.runner_id = "claude-fast".to_string();
        t2.adapter = "claude-code".to_string();
        t2.worktree_branch = Some("fix/vpn-routes".to_string());
        t2.work_dir = "/srv/repos/vpn".to_string();
        t2.updated_at = 4_000;

        let mut t3 = sample_task("wt_gamma", "feishu-a", ManagerTaskStatus::Completed);
        t3.name = "Add pagination".to_string();
        t3.runner_id = "codex-pro".to_string();
        t3.adapter = "codex".to_string();
        t3.worktree_branch = Some("feat/agent-list".to_string());
        t3.work_dir = "/srv/repos/bifrost".to_string();
        t3.updated_at = 3_000;

        let mut t4 = sample_task("wt_delta", "feishu-a", ManagerTaskStatus::Failed);
        t4.name = "Legacy cleanup".to_string();
        t4.runner_id = "traex-main".to_string();
        t4.adapter = "traex".to_string();
        t4.updated_at = 2_000;

        let mut t5 = sample_task("wt_arch", "feishu-a", ManagerTaskStatus::Archived);
        t5.name = "Old archived task".to_string();
        t5.runner_id = "Codex".to_string();
        t5.adapter = "codex".to_string();
        t5.updated_at = 1_000;

        for t in [&t1, &t2, &t3, &t4, &t5] {
            store.create_task(t).unwrap();
        }

        // Multi-status filter + pagination + counts_by_status computed before slicing
        let active_page = store
            .list_tasks_page(&ManagerTaskFilter {
                provider_id: Some("feishu-a".to_string()),
                statuses: vec![
                    ManagerTaskStatus::Queued,
                    ManagerTaskStatus::Running,
                    ManagerTaskStatus::NeedsInput,
                ],
                offset: Some(1),
                limit: Some(1),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(active_page.total, 2);
        assert_eq!(active_page.tasks.len(), 1);
        assert_eq!(active_page.tasks[0].task_id, "wt_beta");
        assert_eq!(active_page.counts_by_status.get("running"), Some(&1));
        assert_eq!(active_page.counts_by_status.get("needs_input"), Some(&1));

        // Runner filter matches runner_id or adapter case-insensitively
        let codex_page = store
            .list_tasks_page(&ManagerTaskFilter {
                runner: Some("CODEX".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(codex_page.total, 2);
        assert_eq!(
            codex_page
                .tasks
                .iter()
                .map(|t| t.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["wt_alpha", "wt_gamma"]
        );

        let specific_runner = store
            .list_tasks_page(&ManagerTaskFilter {
                runner: Some("CLAUDE-FAST".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(specific_runner.total, 1);
        assert_eq!(specific_runner.tasks[0].task_id, "wt_beta");

        // Search matches name (Unicode), taskId, branch, and workDir case-insensitively
        let by_name = store
            .list_tasks_page(&ManagerTaskFilter {
                search: Some("飞书渲染".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(by_name.total, 1);
        assert_eq!(by_name.tasks[0].task_id, "wt_alpha");

        let by_id = store
            .list_tasks_page(&ManagerTaskFilter {
                search: Some("WT_DELTA".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(by_id.total, 1);
        assert_eq!(by_id.tasks[0].task_id, "wt_delta");

        let by_branch = store
            .list_tasks_page(&ManagerTaskFilter {
                search: Some("agent-list".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(by_branch.total, 1);
        assert_eq!(by_branch.tasks[0].task_id, "wt_gamma");

        let by_workdir = store
            .list_tasks_page(&ManagerTaskFilter {
                search: Some("/SRV/REPOS/VPN".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(by_workdir.total, 1);
        assert_eq!(by_workdir.tasks[0].task_id, "wt_beta");

        // Offset past total returns empty page with preserved total & counts
        let empty_page = store
            .list_tasks_page(&ManagerTaskFilter {
                offset: Some(10),
                limit: Some(5),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(empty_page.total, 4);
        assert!(empty_page.tasks.is_empty());
        assert_eq!(empty_page.counts_by_status.get("running"), Some(&1));
    }

    #[test]
    fn pending_followups_set_overwrite_consume_ttl_clear_and_cross_store_visibility() {
        let temp = tempfile::tempdir().expect("temp dir");
        let store_main = ImManagerStore::new(temp.path());
        let store_worker = ImManagerStore::new(temp.path());

        // Validation guards
        assert!(store_main
            .set_pending_followups("", "s1", &["Q1".to_string()], 1_000, 2_000)
            .is_err());
        assert!(store_main
            .set_pending_followups("p1", "  ", &["Q1".to_string()], 1_000, 2_000)
            .is_err());
        assert!(!store_main.clear_pending_followups("", "s1").unwrap());
        assert!(store_main
            .take_pending_followups("p1", "", 1_500)
            .unwrap()
            .is_none());

        // Set + overwrite from main process store, then one-shot consume from worker store
        let first = store_main
            .set_pending_followups(
                "feishu-main",
                "feishu-main:ou_owner",
                &["旧问题1".to_string(), "旧问题2".to_string()],
                1_000,
                10_000,
            )
            .unwrap();
        assert_eq!(first.suggestions, vec!["旧问题1", "旧问题2"]);

        let overwritten = store_main
            .set_pending_followups(
                "feishu-main",
                "feishu-main:ou_owner",
                &[
                    "新问题1".to_string(),
                    "新问题2".to_string(),
                    "新问题3".to_string(),
                ],
                2_000,
                20_000,
            )
            .unwrap();
        assert_eq!(overwritten.suggestions.len(), 3);

        let consumed = store_worker
            .take_pending_followups("feishu-main", "feishu-main:ou_owner", 5_000)
            .unwrap()
            .expect("worker process should see main process write");
        assert_eq!(consumed.suggestions, vec!["新问题1", "新问题2", "新问题3"]);
        // One-shot: second take returns None in both stores
        assert!(store_main
            .take_pending_followups("feishu-main", "feishu-main:ou_owner", 5_001)
            .unwrap()
            .is_none());

        // TTL expiry returns None and cleans up
        store_main
            .set_pending_followups(
                "feishu-main",
                "feishu-main:ou_owner",
                &["过期问题".to_string()],
                1_000,
                3_000,
            )
            .unwrap();
        assert!(store_worker
            .take_pending_followups("feishu-main", "feishu-main:ou_owner", 3_000)
            .unwrap()
            .is_none());

        // Clear prevents stale leak across turns
        store_main
            .set_pending_followups(
                "feishu-main",
                "feishu-main:ou_owner",
                &["上一轮残留".to_string()],
                4_000,
                40_000,
            )
            .unwrap();
        assert!(store_worker
            .clear_pending_followups("feishu-main", "feishu-main:ou_owner")
            .unwrap());
        assert!(!store_worker
            .clear_pending_followups("feishu-main", "feishu-main:ou_owner")
            .unwrap());
        assert!(store_worker
            .take_pending_followups("feishu-main", "feishu-main:ou_owner", 5_000)
            .unwrap()
            .is_none());
    }
}
