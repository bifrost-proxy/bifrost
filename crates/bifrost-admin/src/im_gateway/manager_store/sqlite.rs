use super::{repository::*, *};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use std::{path::PathBuf, time::Duration};
const MAX_TASK_EVENTS_PER_TASK: usize = 200;
pub(crate) struct SqliteManager {
    pub(in crate::im_gateway) connection: Mutex<Connection>,
    db_path: PathBuf,
}
#[cfg(test)]
impl ImManagerStore {
    pub(in crate::im_gateway) fn fixture(&self) -> &Mutex<Connection> {
        &(self.repo.as_ref() as &dyn std::any::Any)
            .downcast_ref::<SqliteManager>()
            .unwrap()
            .connection
    }
}
impl Tasks for SqliteManager {
    fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn create_task(&self, task: &ManagerTask) -> Result<(), String> {
        let pending_question_json = task
            .pending_question
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|error| format!("serialize pending_question: {error}"))?;
        let scope = crate::im_gateway::provider_store::ImProviderStore::new(self.mail_root())
            .get(&task.provider_id)
            .and_then(|p| {
                crate::im_gateway::mail_authority::scope_at(
                    self.mail_root(),
                    &p,
                    &task.parent_session_key,
                )
            });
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
    fn stop_if_unchanged(&self, task: &ManagerTask, now: u64) -> bool {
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

    fn get_task(&self, task_id: &str) -> Result<Option<ManagerTask>, String> {
        Self::get_task_on(&self.connection.lock(), task_id)
    }

    fn get_task_by_worker_session(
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

    fn is_worker_session(&self, session_key: &str) -> bool {
        let trimmed = session_key.trim();
        if trimmed.starts_with(WORKER_SESSION_KEY_PREFIX) {
            return true;
        }
        self.get_task_by_worker_session(trimmed)
            .ok()
            .flatten()
            .is_some()
    }

    fn count_active_tasks(&self, provider_id: &str) -> Result<usize, String> {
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

    fn count_provider_tasks(&self, provider_id: &str) -> Result<(usize, usize), String> {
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

    fn list_tasks(&self, filter: &ManagerTaskFilter) -> Result<Vec<ManagerTask>, String> {
        self.list_tasks_page(filter).map(|page| page.tasks)
    }

    fn list_tasks_page(&self, filter: &ManagerTaskFilter) -> Result<ManagerTaskPage, String> {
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
    fn update_task_state(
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
    fn reconcile_interrupted_tasks(&self, now: u64) -> Result<usize, String> {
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

    fn set_progress_card_message_id(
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

    fn set_im_thread_id(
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

    fn set_pending_question(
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

    fn set_remote_call_id(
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

    fn update_task_model_options(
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

    fn clear_worktree_metadata(&self, task_id: &str, updated_at: u64) -> Result<(), String> {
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

    fn list_finished_tasks(&self, provider_id: Option<&str>) -> Result<Vec<ManagerTask>, String> {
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
    fn save_worker_result(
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

    fn worker_result(&self, task_id: &str, result_id: &str) -> Result<Option<String>, String> {
        self.connection.lock().query_row(
            "SELECT content FROM im_manager_worker_results WHERE task_id = ?1 AND result_id = ?2",
            params![task_id, result_id], |row| row.get(0)
        ).optional().map_err(|e| format!("read worker result: {e}"))
    }

    fn delete_task(&self, task_id: &str) -> Result<bool, String> {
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

    fn upsert_worker_anchor(&self, anchor: &ManagerWorkerAnchor) -> Result<(), String> {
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
    fn resolve_worker_anchor(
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
    fn list_tasks_for_thread(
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

    fn append_task_event(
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

    fn list_task_events(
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

    fn set_pending_followups(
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

    fn clear_pending_followups(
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
    fn take_pending_followups(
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
impl SqliteManager {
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
    pub(in crate::im_gateway) fn get_task_on(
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
    crate::im_gateway::mail_delivery::sqlite::init(&migration)?;
    crate::im_gateway::manager_security_store::sqlite::init(&migration)?;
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
