use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub const MAX_MANAGER_DISPATCH_DEPTH: u32 = 1;
pub const WORKER_SESSION_KEY_PREFIX: &str = "mgr-worker:";
const MAX_TASK_EVENTS_PER_TASK: usize = 200;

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

pub struct ImManagerStore {
    pub(super) connection: Mutex<Connection>,
    db_path: PathBuf,
}

impl ImManagerStore {
    pub fn new(data_dir: &Path) -> Self {
        let admin_dir = data_dir.join("admin");
        let _ = std::fs::create_dir_all(&admin_dir);
        let db_path = admin_dir.join("im_manager.db");
        let connection = open_manager_db(&db_path).unwrap_or_else(|error| {
            tracing::error!(
                path = %db_path.display(),
                error = %error,
                "failed to open persistent im_manager.db, falling back to in-memory sqlite"
            );
            let fallback = Connection::open_in_memory().expect("in-memory sqlite");
            init_schema(&fallback).expect("init fallback im_manager schema");
            fallback
        });
        Self {
            connection: Mutex::new(connection),
            db_path,
        }
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn create_task(&self, task: &ManagerTask) -> Result<(), String> {
        let pending_question_json = task
            .pending_question
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| format!("serialize pending_question: {error}"))?;
        let scope = super::provider_store::ImProviderStore::new(self.mail_root())
            .get(&task.provider_id)
            .and_then(|p| super::mail_authority::scope(self, &p, &task.parent_session_key));
        let mut db = self.connection.lock();
        let connection = db.transaction().map_err(|e| e.to_string())?;
        connection
            .execute(
                "INSERT INTO im_manager_tasks (
                    task_id, provider_id, parent_session_key, worker_session_key,
                    name, role, depth, runner_id, adapter, model, reasoning_effort, prompt, work_dir,
                    source_repo_dir, worktree_path, worktree_branch,
                    device_selector, device_name, remote_call_id,
                    status, im_receive_id_type, im_receive_id,
                    im_reply_to_message_id, im_reply_in_thread, im_thread_id, progress_card_message_id,
                    show_progress_card, notify_parent, pending_question_json,
                    latest_run_id, summary, error, last_event_summary,
                    adopted_external_session_id,
                    created_at, updated_at, started_at, finished_at
                ) VALUES (
                    ?1, ?2, ?3, ?4,
                    ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16,
                    ?17, ?18, ?19,
                    ?20, ?21, ?22,
                    ?23, ?24, ?25, ?26,
                    ?27, ?28, ?29,
                    ?30, ?31, ?32, ?33,
                    ?34,
                    ?35, ?36, ?37, ?38
                )",
                params![
                    task.task_id,
                    task.provider_id,
                    task.parent_session_key,
                    task.worker_session_key,
                    task.name,
                    task.role.as_str(),
                    task.depth as i64,
                    task.runner_id,
                    task.adapter,
                    task.model,
                    task.reasoning_effort,
                    task.prompt,
                    task.work_dir,
                    task.source_repo_dir,
                    task.worktree_path,
                    task.worktree_branch,
                    task.device_selector,
                    task.device_name,
                    task.remote_call_id,
                    task.status.as_str(),
                    task.im_receive_id_type,
                    task.im_receive_id,
                    task.im_reply_to_message_id,
                    if task.im_reply_in_thread { 1i64 } else { 0i64 },
                    task.im_thread_id,
                    task.progress_card_message_id,
                    if task.show_progress_card { 1i64 } else { 0i64 },
                    if task.notify_parent { 1i64 } else { 0i64 },
                    pending_question_json,
                    task.latest_run_id,
                    task.summary,
                    task.error,
                    task.last_event_summary,
                    task.adopted_external_session_id,
                    task.created_at as i64,
                    task.updated_at as i64,
                    task.started_at.map(|v| v as i64),
                    task.finished_at.map(|v| v as i64),
                ],
            )
            .map_err(|error| format!("insert manager task '{}': {error}", task.task_id))?;
        if let Some(b) = scope {
            connection
                .execute(
                    "INSERT INTO im_mail_task_scope(task_id,binding) VALUES(?1,?2)",
                    params![task.task_id, b],
                )
                .map_err(|e| e.to_string())?;
        }
        connection.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Compare the complete approved snapshot inside the same write transaction.
    pub(crate) fn stop_if_unchanged(&self, task: &ManagerTask, now: u64) -> bool {
        let mut conn = self.connection.lock();
        let Ok(tx) = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        else {
            return false;
        };
        if task.status != ManagerTaskStatus::Running
            || Self::get_task_on(&tx, &task.task_id)
                .ok()
                .flatten()
                .as_ref()
                != Some(task)
        {
            return false;
        }
        matches!(
            tx.execute(
                "UPDATE im_manager_tasks SET status=?2, pending_question_json=NULL,
            finished_at=?3, updated_at=?3, last_event_summary='Stopped by local Owner approval'
            WHERE task_id=?1",
                params![
                    task.task_id,
                    ManagerTaskStatus::Stopped.as_str(),
                    now as i64
                ]
            ),
            Ok(1)
        ) && tx.commit().is_ok()
    }

    pub fn get_task(&self, task_id: &str) -> Result<Option<ManagerTask>, String> {
        Self::get_task_on(&self.connection.lock(), task_id)
    }

    pub(super) fn get_task_on(
        connection: &Connection,
        task_id: &str,
    ) -> Result<Option<ManagerTask>, String> {
        connection
            .query_row(
                &format!("{SELECT_TASK_COLUMNS} FROM im_manager_tasks WHERE task_id = ?1"),
                params![task_id.trim()],
                row_to_task,
            )
            .optional()
            .map_err(|error| format!("query manager task '{task_id}': {error}"))
    }

    pub fn get_task_by_worker_session(
        &self,
        worker_session_key: &str,
    ) -> Result<Option<ManagerTask>, String> {
        let connection = self.connection.lock();
        connection
            .query_row(
                &format!(
                    "{SELECT_TASK_COLUMNS} FROM im_manager_tasks WHERE worker_session_key = ?1"
                ),
                params![worker_session_key.trim()],
                row_to_task,
            )
            .optional()
            .map_err(|error| {
                format!("query manager task by worker session '{worker_session_key}': {error}")
            })
    }

    pub fn is_worker_session(&self, session_key: &str) -> bool {
        let trimmed = session_key.trim();
        if trimmed.starts_with(WORKER_SESSION_KEY_PREFIX) {
            return true;
        }
        self.get_task_by_worker_session(trimmed)
            .ok()
            .flatten()
            .is_some()
    }

    pub fn count_active_tasks(&self, provider_id: &str) -> Result<usize, String> {
        let connection = self.connection.lock();
        let count: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM im_manager_tasks
                 WHERE provider_id = ?1 AND status IN ('queued', 'running', 'needs_input')",
                params![provider_id.trim()],
                |row| row.get(0),
            )
            .map_err(|error| format!("count active manager tasks: {error}"))?;
        Ok(count.max(0) as usize)
    }

    pub fn count_provider_tasks(&self, provider_id: &str) -> Result<(usize, usize), String> {
        let connection = self.connection.lock();
        let active: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM im_manager_tasks
                 WHERE provider_id = ?1 AND status IN ('queued', 'running', 'needs_input')",
                params![provider_id.trim()],
                |row| row.get(0),
            )
            .map_err(|error| format!("count active provider tasks: {error}"))?;
        let total: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM im_manager_tasks
                 WHERE provider_id = ?1 AND status != 'archived'",
                params![provider_id.trim()],
                |row| row.get(0),
            )
            .map_err(|error| format!("count total provider tasks: {error}"))?;
        Ok((active.max(0) as usize, total.max(0) as usize))
    }

    pub fn list_tasks(&self, filter: &ManagerTaskFilter) -> Result<Vec<ManagerTask>, String> {
        self.list_tasks_page(filter).map(|page| page.tasks)
    }

    pub fn list_tasks_page(&self, filter: &ManagerTaskFilter) -> Result<ManagerTaskPage, String> {
        let connection = self.connection.lock();
        let mut clauses = Vec::new();
        let mut bound: Vec<String> = Vec::new();

        if let Some(provider_id) = filter
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            bound.push(provider_id.to_string());
            clauses.push(format!("provider_id = ?{}", bound.len()));
        }
        if let Some(parent) = filter
            .parent_session_key
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            bound.push(parent.to_string());
            clauses.push(format!("parent_session_key = ?{}", bound.len()));
        }

        let mut effective_statuses = Vec::new();
        for status in &filter.statuses {
            if !effective_statuses.contains(status) {
                effective_statuses.push(*status);
            }
        }
        if let Some(status) = filter.status {
            if !effective_statuses.contains(&status) {
                effective_statuses.push(status);
            }
        }
        if !effective_statuses.is_empty() {
            let mut placeholders = Vec::with_capacity(effective_statuses.len());
            for status in effective_statuses {
                bound.push(status.as_str().to_string());
                placeholders.push(format!("?{}", bound.len()));
            }
            clauses.push(format!("status IN ({})", placeholders.join(", ")));
        } else if !filter.include_archived {
            clauses.push("status != 'archived'".to_string());
        }

        if let Some(runner) = filter
            .runner
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            bound.push(runner.to_string());
            let idx = bound.len();
            clauses.push(format!(
                "(LOWER(runner_id) = LOWER(?{idx}) OR LOWER(adapter) = LOWER(?{idx}))"
            ));
        }

        let mut sql = format!("{SELECT_TASK_COLUMNS} FROM im_manager_tasks");
        if !clauses.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&clauses.join(" AND "));
        }
        sql.push_str(" ORDER BY updated_at DESC, created_at DESC");

        let mut stmt = connection
            .prepare(&sql)
            .map_err(|error| format!("prepare list manager tasks: {error}"))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(bound.iter()), row_to_task)
            .map_err(|error| format!("query list manager tasks: {error}"))?;
        let mut filtered = Vec::new();
        let search_needle = filter
            .search
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_lowercase);
        for row in rows {
            let task = row.map_err(|error| format!("decode manager task row: {error}"))?;
            if let Some(needle) = search_needle.as_deref() {
                let matched = task.name.to_lowercase().contains(needle)
                    || task.task_id.to_lowercase().contains(needle)
                    || task
                        .worktree_branch
                        .as_deref()
                        .is_some_and(|b| b.to_lowercase().contains(needle))
                    || task.work_dir.to_lowercase().contains(needle);
                if !matched {
                    continue;
                }
            }
            filtered.push(task);
        }

        let total = filtered.len();
        let mut counts_by_status = BTreeMap::new();
        for task in &filtered {
            *counts_by_status
                .entry(task.status.as_str().to_string())
                .or_insert(0) += 1;
        }

        let offset = filter.offset.unwrap_or(0).min(filtered.len());
        let tasks = match filter.limit.filter(|v| *v > 0) {
            Some(limit) => filtered.into_iter().skip(offset).take(limit).collect(),
            None => filtered.into_iter().skip(offset).collect(),
        };

        Ok(ManagerTaskPage {
            tasks,
            total,
            counts_by_status,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_task_state(
        &self,
        task_id: &str,
        status: ManagerTaskStatus,
        latest_run_id: Option<&str>,
        summary: Option<&str>,
        error_msg: Option<&str>,
        last_event_summary: Option<&str>,
        started_at: Option<u64>,
        finished_at: Option<u64>,
        updated_at: u64,
    ) -> Result<bool, String> {
        let connection = self.connection.lock();
        let changed = connection
            .execute(
                "UPDATE im_manager_tasks SET
                    status = ?2,
                    latest_run_id = COALESCE(?3, latest_run_id),
                    summary = COALESCE(?4, summary),
                    error = ?5,
                    last_event_summary = COALESCE(?6, last_event_summary),
                    started_at = COALESCE(?7, started_at),
                    finished_at = COALESCE(?8, finished_at),
                    updated_at = ?9
                 WHERE task_id = ?1",
                params![
                    task_id.trim(),
                    status.as_str(),
                    latest_run_id,
                    summary,
                    error_msg,
                    last_event_summary,
                    started_at.map(|v| v as i64),
                    finished_at.map(|v| v as i64),
                    updated_at as i64,
                ],
            )
            .map_err(|error| format!("update manager task state '{task_id}': {error}"))?;
        Ok(changed > 0)
    }

    /// Reconcile any previously active (`queued` / `running`) tasks left behind by an
    /// unclean shutdown or daemon restart so concurrency slots are never leaked permanently.
    pub fn reconcile_interrupted_tasks(&self, now: u64) -> Result<usize, String> {
        let connection = self.connection.lock();
        let changed = connection
            .execute(
                "UPDATE im_manager_tasks
                 SET status = 'failed',
                     error = COALESCE(error, 'Worker interrupted by Bifrost service restart'),
                     last_event_summary = 'Interrupted by service restart',
                     finished_at = COALESCE(finished_at, ?1),
                     updated_at = ?1
                 WHERE status IN ('queued', 'running')",
                params![now as i64],
            )
            .map_err(|error| format!("reconcile interrupted manager tasks: {error}"))?;
        Ok(changed)
    }

    pub fn set_progress_card_message_id(
        &self,
        task_id: &str,
        message_id: &str,
        updated_at: u64,
    ) -> Result<(), String> {
        let connection = self.connection.lock();
        connection
            .execute(
                "UPDATE im_manager_tasks
                 SET progress_card_message_id = ?2, updated_at = ?3
                 WHERE task_id = ?1",
                params![task_id.trim(), message_id.trim(), updated_at as i64],
            )
            .map_err(|error| format!("set progress_card_message_id for '{task_id}': {error}"))?;
        Ok(())
    }

    pub fn set_im_thread_id(
        &self,
        task_id: &str,
        thread_id: &str,
        updated_at: u64,
    ) -> Result<(), String> {
        let trimmed = thread_id.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let connection = self.connection.lock();
        connection
            .execute(
                "UPDATE im_manager_tasks
                 SET im_thread_id = ?2, im_reply_in_thread = 1, updated_at = ?3
                 WHERE task_id = ?1",
                params![task_id.trim(), trimmed, updated_at as i64],
            )
            .map_err(|error| format!("set im_thread_id for '{task_id}': {error}"))?;
        Ok(())
    }

    pub fn set_pending_question(
        &self,
        task_id: &str,
        question: Option<&PendingWorkerQuestion>,
        next_status: Option<ManagerTaskStatus>,
        updated_at: u64,
    ) -> Result<(), String> {
        let json = question
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| format!("serialize pending question: {error}"))?;
        let connection = self.connection.lock();
        if let Some(status) = next_status {
            connection
                .execute(
                    "UPDATE im_manager_tasks
                     SET pending_question_json = ?2, status = ?3, updated_at = ?4
                     WHERE task_id = ?1",
                    params![task_id.trim(), json, status.as_str(), updated_at as i64],
                )
                .map_err(|error| format!("update pending question for '{task_id}': {error}"))?;
        } else {
            connection
                .execute(
                    "UPDATE im_manager_tasks
                     SET pending_question_json = ?2, updated_at = ?3
                     WHERE task_id = ?1",
                    params![task_id.trim(), json, updated_at as i64],
                )
                .map_err(|error| format!("update pending question for '{task_id}': {error}"))?;
        }
        Ok(())
    }

    pub fn set_remote_call_id(
        &self,
        task_id: &str,
        remote_call_id: &str,
        updated_at: u64,
    ) -> Result<(), String> {
        let connection = self.connection.lock();
        connection
            .execute(
                "UPDATE im_manager_tasks
                 SET remote_call_id = ?2, updated_at = ?3
                 WHERE task_id = ?1",
                params![task_id.trim(), remote_call_id.trim(), updated_at as i64],
            )
            .map_err(|error| format!("set remote_call_id for '{task_id}': {error}"))?;
        Ok(())
    }

    pub fn update_task_model_options(
        &self,
        task_id: &str,
        model: Option<&str>,
        reasoning_effort: Option<&str>,
        updated_at: u64,
    ) -> Result<(), String> {
        let connection = self.connection.lock();
        connection
            .execute(
                "UPDATE im_manager_tasks
                 SET model = COALESCE(?2, model),
                     reasoning_effort = COALESCE(?3, reasoning_effort),
                     updated_at = ?4
                 WHERE task_id = ?1",
                params![task_id.trim(), model, reasoning_effort, updated_at as i64],
            )
            .map_err(|error| format!("update model options for '{task_id}': {error}"))?;
        Ok(())
    }

    pub fn clear_worktree_metadata(&self, task_id: &str, updated_at: u64) -> Result<(), String> {
        let connection = self.connection.lock();
        connection
            .execute(
                "UPDATE im_manager_tasks
                 SET worktree_path = NULL, updated_at = ?2
                 WHERE task_id = ?1",
                params![task_id.trim(), updated_at as i64],
            )
            .map_err(|error| format!("clear worktree metadata for '{task_id}': {error}"))?;
        Ok(())
    }

    pub fn list_finished_tasks(
        &self,
        provider_id: Option<&str>,
    ) -> Result<Vec<ManagerTask>, String> {
        let connection = self.connection.lock();
        let mut sql = format!(
            "{SELECT_TASK_COLUMNS} FROM im_manager_tasks WHERE status IN ('completed', 'failed', 'stopped')"
        );
        let mut bound: Vec<String> = Vec::new();
        if let Some(pid) = provider_id.map(str::trim).filter(|v| !v.is_empty()) {
            bound.push(pid.to_string());
            sql.push_str(" AND provider_id = ?1");
        }
        sql.push_str(" ORDER BY updated_at DESC, created_at DESC");
        let mut stmt = connection
            .prepare(&sql)
            .map_err(|error| format!("prepare list finished manager tasks: {error}"))?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(bound.iter()), row_to_task)
            .map_err(|error| format!("query list finished manager tasks: {error}"))?;
        let mut tasks = Vec::new();
        for row in rows {
            tasks.push(row.map_err(|error| format!("decode finished manager task row: {error}"))?);
        }
        Ok(tasks)
    }

    // Unlike the rolling event log and mutable task summary, a result reference
    // stays bound to one callback until the task is deleted.
    pub(crate) fn save_worker_result(
        &self,
        task: &ManagerTask,
        result_id: &str,
        content: &str,
    ) -> Result<(), String> {
        let saved = self
            .connection
            .lock()
            .execute(
                "INSERT INTO im_manager_worker_results (task_id, result_id, content)
             SELECT task_id, ?4, ?5 FROM im_manager_tasks
             WHERE task_id = ?1 AND provider_id = ?2 AND parent_session_key = ?3",
                params![
                    task.task_id,
                    task.provider_id,
                    task.parent_session_key,
                    result_id,
                    content
                ],
            )
            .map_err(|e| format!("save worker result: {e}"))?;
        if saved == 0 {
            return Err("worker task no longer bound to this session".into());
        }
        Ok(())
    }

    pub(crate) fn worker_result(
        &self,
        task_id: &str,
        result_id: &str,
    ) -> Result<Option<String>, String> {
        self.connection.lock().query_row(
            "SELECT content FROM im_manager_worker_results WHERE task_id = ?1 AND result_id = ?2",
            params![task_id, result_id], |row| row.get(0)
        ).optional().map_err(|e| format!("read worker result: {e}"))
    }

    pub fn delete_task(&self, task_id: &str) -> Result<bool, String> {
        let task_id = task_id.trim();
        let mut connection = self.connection.lock();
        let tx = connection
            .transaction()
            .map_err(|error| format!("begin delete manager task tx '{task_id}': {error}"))?;
        tx.execute(
            "DELETE FROM im_manager_worker_results WHERE task_id = ?1",
            [task_id],
        )
        .map_err(|error| format!("delete worker results: {error}"))?;
        tx.execute(
            "DELETE FROM im_manager_task_events WHERE task_id = ?1",
            params![task_id],
        )
        .map_err(|error| format!("delete manager task events '{task_id}': {error}"))?;
        tx.execute(
            "DELETE FROM im_manager_worker_anchors WHERE task_id = ?1",
            params![task_id],
        )
        .map_err(|error| format!("delete manager worker anchors '{task_id}': {error}"))?;
        let changed = tx
            .execute(
                "DELETE FROM im_manager_tasks WHERE task_id = ?1",
                params![task_id],
            )
            .map_err(|error| format!("delete manager task '{task_id}': {error}"))?;
        tx.commit()
            .map_err(|error| format!("commit delete manager task tx '{task_id}': {error}"))?;
        Ok(changed > 0)
    }

    pub fn upsert_worker_anchor(&self, anchor: &ManagerWorkerAnchor) -> Result<(), String> {
        let connection = self.connection.lock();
        connection
            .execute(
                "INSERT INTO im_manager_worker_anchors (
                    provider_id, message_id, task_id, chat_id,
                    worker_session_key, manager_session_key, kind, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(provider_id, message_id) DO UPDATE SET
                    task_id = excluded.task_id,
                    chat_id = excluded.chat_id,
                    worker_session_key = excluded.worker_session_key,
                    manager_session_key = excluded.manager_session_key,
                    kind = excluded.kind",
                params![
                    anchor.provider_id.trim(),
                    anchor.message_id.trim(),
                    anchor.task_id.trim(),
                    anchor.chat_id.trim(),
                    anchor.worker_session_key.trim(),
                    anchor.manager_session_key.trim(),
                    anchor.kind.trim(),
                    anchor.created_at as i64,
                ],
            )
            .map_err(|error| format!("upsert manager worker anchor: {error}"))?;
        Ok(())
    }

    /// Resolve the first matching Worker anchor from candidate message IDs
    /// (typically `[root_id, parent_id, reply_to_message_id]`).
    pub fn resolve_worker_anchor(
        &self,
        provider_id: &str,
        candidate_message_ids: &[&str],
    ) -> Result<Option<(ManagerWorkerAnchor, ManagerTask)>, String> {
        let provider_id = provider_id.trim();
        let connection = self.connection.lock();
        for raw_id in candidate_message_ids {
            let message_id = raw_id.trim();
            if message_id.is_empty() {
                continue;
            }
            let anchor = connection
                .query_row(
                    "SELECT provider_id, message_id, task_id, chat_id,
                            worker_session_key, manager_session_key, kind, created_at
                     FROM im_manager_worker_anchors
                     WHERE provider_id = ?1 AND message_id = ?2",
                    params![provider_id, message_id],
                    |row| {
                        Ok(ManagerWorkerAnchor {
                            provider_id: row.get(0)?,
                            message_id: row.get(1)?,
                            task_id: row.get(2)?,
                            chat_id: row.get(3)?,
                            worker_session_key: row.get(4)?,
                            manager_session_key: row.get(5)?,
                            kind: row.get(6)?,
                            created_at: row.get::<_, i64>(7)?.max(0) as u64,
                        })
                    },
                )
                .optional()
                .map_err(|error| format!("lookup worker anchor '{message_id}': {error}"))?;
            if let Some(anchor) = anchor {
                let task = connection
                    .query_row(
                        &format!("{SELECT_TASK_COLUMNS} FROM im_manager_tasks WHERE task_id = ?1"),
                        params![anchor.task_id],
                        row_to_task,
                    )
                    .optional()
                    .map_err(|error| format!("load anchored task '{}': {error}", anchor.task_id))?;
                if let Some(task) = task {
                    return Ok(Some((anchor, task)));
                }
            }
        }
        Ok(None)
    }

    /// List all non-archived Worker tasks associated with a Feishu group thread.
    ///
    /// Covers both:
    /// - Progress-card anchor threads (`im_manager_worker_anchors` / `progress_card_message_id`)
    /// - Workers spawned inside an ordinary activated thread (`im_thread_id`, `im_reply_to_message_id`,
    ///   or `parent_session_key`).
    ///
    /// Strictly enforces provider + group chat isolation so tasks from other chats are never returned.
    pub fn list_tasks_for_thread(
        &self,
        provider_id: &str,
        chat_id: &str,
        thread_id: &str,
        root_message_id: Option<&str>,
        thread_session_key: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ManagerTask>, String> {
        let provider_id = provider_id.trim();
        let chat_id = chat_id.trim();
        let thread_id = thread_id.trim();
        if provider_id.is_empty() || chat_id.is_empty() || thread_id.is_empty() {
            return Ok(Vec::new());
        }
        let root_id = root_message_id
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("");
        let session_key = thread_session_key
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or("");
        let chat_session_fragment = format!(":group:{chat_id}");
        let limit = limit.clamp(1, 50) as i64;

        let connection = self.connection.lock();
        let sql = format!(
            "{SELECT_TASK_COLUMNS}
             FROM im_manager_tasks
             WHERE provider_id = ?1
               AND status != 'archived'
               AND (
                   im_thread_id = ?3
                   OR (?4 != '' AND (im_reply_to_message_id = ?4 OR progress_card_message_id = ?4))
                   OR (?5 != '' AND parent_session_key = ?5)
                   OR (?4 != '' AND task_id IN (
                       SELECT task_id FROM im_manager_worker_anchors
                       WHERE provider_id = ?1 AND chat_id = ?2 AND message_id = ?4
                   ))
               )
               AND (
                   im_receive_id = ?2
                   OR parent_session_key LIKE ?6
                   OR task_id IN (
                       SELECT task_id FROM im_manager_worker_anchors
                       WHERE provider_id = ?1 AND chat_id = ?2
                   )
               )
             ORDER BY
               CASE WHEN status IN ('running', 'needs_input', 'queued') THEN 0 ELSE 1 END ASC,
               updated_at DESC
             LIMIT ?7"
        );
        let like_pattern = format!("%{chat_session_fragment}%");
        let mut stmt = connection
            .prepare(&sql)
            .map_err(|error| format!("prepare list_tasks_for_thread: {error}"))?;
        let rows = stmt
            .query_map(
                params![
                    provider_id,
                    chat_id,
                    thread_id,
                    root_id,
                    session_key,
                    like_pattern,
                    limit
                ],
                row_to_task,
            )
            .map_err(|error| format!("query list_tasks_for_thread: {error}"))?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|error| format!("decode list_tasks_for_thread: {error}"))
    }

    pub fn append_task_event(
        &self,
        task_id: &str,
        event_type: &str,
        title: Option<&str>,
        content: &str,
        created_at: u64,
    ) -> Result<(), String> {
        let connection = self.connection.lock();
        connection
            .execute(
                "INSERT INTO im_manager_task_events (task_id, event_type, title, content, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![task_id.trim(), event_type.trim(), title, content, created_at as i64],
            )
            .map_err(|error| format!("append task event for '{task_id}': {error}"))?;
        let _ = connection.execute(
            "DELETE FROM im_manager_task_events
             WHERE task_id = ?1 AND id NOT IN (
                 SELECT id FROM im_manager_task_events
                 WHERE task_id = ?1
                 ORDER BY id DESC
                 LIMIT ?2
             )",
            params![task_id.trim(), MAX_TASK_EVENTS_PER_TASK as i64],
        );
        let preview = truncate_single_line(content, 180);
        let _ = connection.execute(
            "UPDATE im_manager_tasks SET last_event_summary = ?2, updated_at = ?3 WHERE task_id = ?1",
            params![task_id.trim(), preview, created_at as i64],
        );
        Ok(())
    }

    pub fn list_task_events(
        &self,
        task_id: &str,
        limit: usize,
    ) -> Result<Vec<ManagerTaskEvent>, String> {
        let limit = limit.clamp(1, MAX_TASK_EVENTS_PER_TASK);
        let connection = self.connection.lock();
        let mut stmt = connection
            .prepare(
                "SELECT id, task_id, event_type, title, content, created_at
                 FROM (
                     SELECT id, task_id, event_type, title, content, created_at
                     FROM im_manager_task_events
                     WHERE task_id = ?1
                     ORDER BY id DESC
                     LIMIT ?2
                 ) ORDER BY id ASC",
            )
            .map_err(|error| format!("prepare list task events: {error}"))?;
        let rows = stmt
            .query_map(params![task_id.trim(), limit as i64], |row| {
                Ok(ManagerTaskEvent {
                    id: row.get(0)?,
                    task_id: row.get(1)?,
                    event_type: row.get(2)?,
                    title: row.get(3)?,
                    content: row.get(4)?,
                    created_at: row.get::<_, i64>(5)?.max(0) as u64,
                })
            })
            .map_err(|error| format!("query task events: {error}"))?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row.map_err(|error| format!("decode task event row: {error}"))?);
        }
        Ok(events)
    }

    pub fn set_pending_followups(
        &self,
        provider_id: &str,
        session_key: &str,
        suggestions: &[String],
        created_at: u64,
        expires_at: u64,
    ) -> Result<PendingManagerFollowUps, String> {
        let provider_id = provider_id.trim();
        let session_key = session_key.trim();
        if provider_id.is_empty() || session_key.is_empty() {
            return Err("provider_id and session_key are required".to_string());
        }
        let suggestions_json = serde_json::to_string(suggestions)
            .map_err(|error| format!("serialize pending followups: {error}"))?;
        let connection = self.connection.lock();
        connection
            .execute(
                "INSERT INTO im_manager_pending_followups (
                    provider_id, session_key, suggestions_json, created_at, expires_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(provider_id, session_key) DO UPDATE SET
                    suggestions_json = excluded.suggestions_json,
                    created_at = excluded.created_at,
                    expires_at = excluded.expires_at",
                params![
                    provider_id,
                    session_key,
                    suggestions_json,
                    created_at as i64,
                    expires_at as i64
                ],
            )
            .map_err(|error| {
                format!("upsert pending followups for '{provider_id}/{session_key}': {error}")
            })?;
        Ok(PendingManagerFollowUps {
            provider_id: provider_id.to_string(),
            session_key: session_key.to_string(),
            suggestions: suggestions.to_vec(),
            created_at,
            expires_at,
        })
    }

    pub fn clear_pending_followups(
        &self,
        provider_id: &str,
        session_key: &str,
    ) -> Result<bool, String> {
        let provider_id = provider_id.trim();
        let session_key = session_key.trim();
        if provider_id.is_empty() || session_key.is_empty() {
            return Ok(false);
        }
        let connection = self.connection.lock();
        let affected = connection
            .execute(
                "DELETE FROM im_manager_pending_followups
                 WHERE provider_id = ?1 AND session_key = ?2",
                params![provider_id, session_key],
            )
            .map_err(|error| {
                format!("clear pending followups for '{provider_id}/{session_key}': {error}")
            })?;
        Ok(affected > 0)
    }

    /// Atomically consume (one-shot take) pending follow-up suggestions for
    /// `(provider_id, session_key)` if present and not expired at `now_ms`.
    /// Expired or malformed entries are deleted and treated as absent.
    pub fn take_pending_followups(
        &self,
        provider_id: &str,
        session_key: &str,
        now_ms: u64,
    ) -> Result<Option<PendingManagerFollowUps>, String> {
        let provider_id = provider_id.trim();
        let session_key = session_key.trim();
        if provider_id.is_empty() || session_key.is_empty() {
            return Ok(None);
        }
        let mut connection = self.connection.lock();
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|error| format!("begin take pending followups transaction: {error}"))?;
        let row = tx
            .query_row(
                "SELECT suggestions_json, created_at, expires_at
                 FROM im_manager_pending_followups
                 WHERE provider_id = ?1 AND session_key = ?2",
                params![provider_id, session_key],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?.max(0) as u64,
                        row.get::<_, i64>(2)?.max(0) as u64,
                    ))
                },
            )
            .optional()
            .map_err(|error| {
                format!("query pending followups for '{provider_id}/{session_key}': {error}")
            })?;
        let Some((suggestions_json, created_at, expires_at)) = row else {
            tx.commit()
                .map_err(|error| format!("commit empty take pending followups: {error}"))?;
            return Ok(None);
        };
        tx.execute(
            "DELETE FROM im_manager_pending_followups
             WHERE provider_id = ?1 AND session_key = ?2",
            params![provider_id, session_key],
        )
        .map_err(|error| {
            format!("delete consumed pending followups for '{provider_id}/{session_key}': {error}")
        })?;
        tx.commit()
            .map_err(|error| format!("commit take pending followups: {error}"))?;

        if expires_at <= now_ms {
            return Ok(None);
        }
        let suggestions: Vec<String> = serde_json::from_str(&suggestions_json).unwrap_or_default();
        if suggestions.is_empty() {
            return Ok(None);
        }
        Ok(Some(PendingManagerFollowUps {
            provider_id: provider_id.to_string(),
            session_key: session_key.to_string(),
            suggestions,
            created_at,
            expires_at,
        }))
    }
}

const SELECT_TASK_COLUMNS: &str = "SELECT
    task_id, provider_id, parent_session_key, worker_session_key,
    name, role, depth, runner_id, adapter, model, reasoning_effort, prompt, work_dir,
    source_repo_dir, worktree_path, worktree_branch,
    device_selector, device_name, remote_call_id,
    status, im_receive_id_type, im_receive_id,
    im_reply_to_message_id, im_reply_in_thread, im_thread_id, progress_card_message_id,
    show_progress_card, notify_parent, pending_question_json,
    latest_run_id, summary, error, last_event_summary,
    adopted_external_session_id,
    created_at, updated_at, started_at, finished_at";

fn row_to_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<ManagerTask> {
    let role_str: String = row.get(5)?;
    let status_str: String = row.get(19)?;
    let pending_json: Option<String> = row.get(28)?;
    let pending_question = pending_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<PendingWorkerQuestion>(raw).ok());
    Ok(ManagerTask {
        task_id: row.get(0)?,
        provider_id: row.get(1)?,
        parent_session_key: row.get(2)?,
        worker_session_key: row.get(3)?,
        name: row.get(4)?,
        role: ManagerTaskRole::parse(&role_str),
        depth: row.get::<_, i64>(6)?.max(0) as u32,
        runner_id: row.get(7)?,
        adapter: row.get(8)?,
        model: row.get(9)?,
        reasoning_effort: row.get(10)?,
        prompt: row.get(11)?,
        work_dir: row.get(12)?,
        source_repo_dir: row.get(13)?,
        worktree_path: row.get(14)?,
        worktree_branch: row.get(15)?,
        device_selector: row.get(16)?,
        device_name: row.get(17)?,
        remote_call_id: row.get(18)?,
        status: ManagerTaskStatus::parse(&status_str).unwrap_or(ManagerTaskStatus::Failed),
        im_receive_id_type: row.get(20)?,
        im_receive_id: row.get(21)?,
        im_reply_to_message_id: row.get(22)?,
        im_reply_in_thread: row.get::<_, i64>(23)? != 0,
        im_thread_id: row.get(24)?,
        progress_card_message_id: row.get(25)?,
        show_progress_card: row.get::<_, i64>(26)? != 0,
        notify_parent: row.get::<_, i64>(27)? != 0,
        pending_question,
        latest_run_id: row.get(29)?,
        summary: row.get(30)?,
        error: row.get(31)?,
        last_event_summary: row.get(32)?,
        adopted_external_session_id: row.get(33)?,
        created_at: row.get::<_, i64>(34)?.max(0) as u64,
        updated_at: row.get::<_, i64>(35)?.max(0) as u64,
        started_at: row.get::<_, Option<i64>>(36)?.map(|v| v.max(0) as u64),
        finished_at: row.get::<_, Option<i64>>(37)?.map(|v| v.max(0) as u64),
    })
}

fn open_manager_db(db_path: &Path) -> Result<Connection, String> {
    let connection =
        Connection::open(db_path).map_err(|error| format!("open sqlite db: {error}"))?;
    connection
        .busy_timeout(Duration::from_secs(5))
        .map_err(|error| format!("set busy_timeout: {error}"))?;
    let _ = connection.pragma_update(None, "journal_mode", "WAL");
    let _ = connection.pragma_update(None, "synchronous", "NORMAL");
    init_schema(&connection)?;
    Ok(connection)
}

fn init_schema(connection: &Connection) -> Result<(), String> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS im_manager_tasks (
                task_id TEXT PRIMARY KEY,
                provider_id TEXT NOT NULL,
                parent_session_key TEXT NOT NULL,
                worker_session_key TEXT NOT NULL UNIQUE,
                name TEXT NOT NULL,
                role TEXT NOT NULL DEFAULT 'worker',
                depth INTEGER NOT NULL DEFAULT 1,
                runner_id TEXT NOT NULL,
                adapter TEXT NOT NULL,
                model TEXT,
                reasoning_effort TEXT,
                prompt TEXT NOT NULL,
                work_dir TEXT NOT NULL,
                source_repo_dir TEXT,
                worktree_path TEXT,
                worktree_branch TEXT,
                device_selector TEXT,
                device_name TEXT,
                remote_call_id TEXT,
                status TEXT NOT NULL,
                im_receive_id_type TEXT,
                im_receive_id TEXT,
                im_reply_to_message_id TEXT,
                im_reply_in_thread INTEGER NOT NULL DEFAULT 0,
                im_thread_id TEXT,
                progress_card_message_id TEXT,
                show_progress_card INTEGER NOT NULL DEFAULT 1,
                notify_parent INTEGER NOT NULL DEFAULT 1,
                pending_question_json TEXT,
                latest_run_id TEXT,
                summary TEXT,
                error TEXT,
                last_event_summary TEXT,
                adopted_external_session_id TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                started_at INTEGER,
                finished_at INTEGER
            );
            CREATE INDEX IF NOT EXISTS idx_im_manager_tasks_provider_status
                ON im_manager_tasks(provider_id, status, updated_at DESC);
            CREATE INDEX IF NOT EXISTS idx_im_manager_tasks_parent
                ON im_manager_tasks(parent_session_key, updated_at DESC);
            CREATE TABLE IF NOT EXISTS im_manager_worker_anchors (
                provider_id TEXT NOT NULL,
                message_id TEXT NOT NULL,
                task_id TEXT NOT NULL,
                chat_id TEXT NOT NULL,
                worker_session_key TEXT NOT NULL,
                manager_session_key TEXT NOT NULL,
                kind TEXT NOT NULL DEFAULT 'progress_card',
                created_at INTEGER NOT NULL,
                PRIMARY KEY(provider_id, message_id)
            );
            CREATE INDEX IF NOT EXISTS idx_im_manager_anchors_task
                ON im_manager_worker_anchors(provider_id, task_id);
            CREATE TABLE IF NOT EXISTS im_manager_task_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id TEXT NOT NULL,
                event_type TEXT NOT NULL,
                title TEXT,
                content TEXT NOT NULL,
                created_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_im_manager_events_task
                ON im_manager_task_events(task_id, id DESC);
            CREATE TABLE IF NOT EXISTS im_manager_worker_results (
                task_id TEXT NOT NULL,
                result_id TEXT NOT NULL,
                content TEXT NOT NULL,
                PRIMARY KEY(task_id, result_id)
            ) WITHOUT ROWID;
            CREATE TABLE IF NOT EXISTS im_manager_pending_followups (
                provider_id TEXT NOT NULL,
                session_key TEXT NOT NULL,
                suggestions_json TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                expires_at INTEGER NOT NULL,
                PRIMARY KEY(provider_id, session_key)
            );
            CREATE TABLE IF NOT EXISTS im_manager_mailbox (
                mail_id TEXT PRIMARY KEY,
                workspace_dir TEXT NOT NULL,
                provider_id TEXT NOT NULL,
                to_session_key TEXT NOT NULL,
                from_kind TEXT NOT NULL,
                from_id TEXT NOT NULL,
                from_label TEXT,
                kind TEXT NOT NULL,
                topic TEXT,
                body TEXT NOT NULL,
                delivery_mode TEXT NOT NULL,
                dedupe_key TEXT,
                hop_count INTEGER NOT NULL DEFAULT 0,
                status TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                read_at INTEGER,
                acked_at INTEGER,
                expires_at INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_im_manager_mailbox_to_status
                ON im_manager_mailbox(to_session_key, status, created_at);
            CREATE INDEX IF NOT EXISTS idx_im_manager_mailbox_workspace
                ON im_manager_mailbox(workspace_dir, created_at);
            CREATE INDEX IF NOT EXISTS idx_im_manager_mailbox_from
                ON im_manager_mailbox(from_kind, from_id, created_at);
            CREATE INDEX IF NOT EXISTS idx_im_manager_mailbox_dedupe
                ON im_manager_mailbox(to_session_key, dedupe_key);
            CREATE TABLE IF NOT EXISTS im_manager_mailbox_quota (
                task_id TEXT PRIMARY KEY,
                notify_count INTEGER NOT NULL,
                last_notify_at INTEGER NOT NULL
            );
            INSERT OR IGNORE INTO im_manager_mailbox_quota(task_id, notify_count, last_notify_at)
                SELECT from_id, COUNT(*), MAX(created_at) FROM im_manager_mailbox
                WHERE from_kind='worker' AND delivery_mode='notify' GROUP BY from_id;
            CREATE TRIGGER IF NOT EXISTS im_manager_mailbox_delete_quota
                AFTER DELETE ON im_manager_tasks BEGIN
                    DELETE FROM im_manager_mailbox_quota WHERE task_id=OLD.task_id;
                END;",
        )
        .map_err(|error| format!("initialize im_manager schema: {error}"))?;
    let migration = connection
        .unchecked_transaction()
        .map_err(|e| e.to_string())?;
    super::mail_delivery::init(&migration)?;
    migration.commit().map_err(|e| e.to_string())?;
    // Idempotent additive migrations for existing im_manager.db instances.
    let _ = connection.execute("ALTER TABLE im_manager_tasks ADD COLUMN model TEXT", []);
    let _ = connection.execute(
        "ALTER TABLE im_manager_tasks ADD COLUMN reasoning_effort TEXT",
        [],
    );
    let _ = connection.execute(
        "ALTER TABLE im_manager_tasks ADD COLUMN im_reply_in_thread INTEGER NOT NULL DEFAULT 0",
        [],
    );
    Ok(())
}

fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = single.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{prefix}…")
    } else {
        prefix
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
