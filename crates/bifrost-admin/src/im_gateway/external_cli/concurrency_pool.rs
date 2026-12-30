use super::{
    ExternalCliProgressEvent, ExternalCliProgressEventType, ExternalCliRunRequest,
    DEFAULT_EXTERNAL_CLI_MAX_CONCURRENCY, DEFAULT_EXTERNAL_CLI_WORKER_MAX_CONCURRENCY,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};

pub const EXTERNAL_CLI_CANCELLED_WHILE_QUEUED_ERROR: &str =
    "external CLI run cancelled while queued";
pub const EXTERNAL_CLI_GUIDE_SESSION_QUEUED_REASON: &str =
    "external runner is queued waiting for a concurrency slot";

pub const DEFAULT_EXTERNAL_CLI_MAX_QUEUE_SIZE: usize = 64;
const MIN_EXTERNAL_CLI_MAX_QUEUE_SIZE: usize = 1;
const MAX_EXTERNAL_CLI_MAX_QUEUE_SIZE: usize = 1024;
pub const DEFAULT_EXTERNAL_CLI_OWNER_RESERVED_SLOTS: usize = 1;
pub const DEFAULT_EXTERNAL_CLI_QUEUE_NOTICE_DELAY_SECS: u64 = 6;
const MAX_EXTERNAL_CLI_CHAT_CONCURRENCY: usize = 16;
const MAX_EXTERNAL_CLI_WORKER_CONCURRENCY: usize = 32;
const MAX_EXTERNAL_CLI_QUEUE_TIMEOUT_SECS: u64 = 86_400;

const PARAM_QUEUE_PRIORITY: &str = "queuePriority";
const PARAM_CHAT_MAX_CONCURRENCY: &str = "chatMaxConcurrency";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ExternalCliQueuePriority {
    Background = 0,
    GroupInteractive = 1,
    OwnerP2p = 2,
}

impl ExternalCliQueuePriority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OwnerP2p => "owner_p2p",
            Self::GroupInteractive => "group_interactive",
            Self::Background => "background",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "owner_p2p" | "owner-p2p" | "owner" | "p2p" | "high" => Some(Self::OwnerP2p),
            "group_interactive" | "group-interactive" | "group" | "interactive" | "normal" => {
                Some(Self::GroupInteractive)
            }
            "background" | "schedule" | "scheduled" | "isolated" | "low" => Some(Self::Background),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalCliPoolKind {
    Chat,
    Worker,
}

impl ExternalCliPoolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Worker => "worker",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalCliQueueWaitingInfo {
    pub pool: String,
    pub priority: String,
    pub ahead: usize,
    pub position: usize,
    pub active: usize,
    pub max_concurrency: usize,
    pub waited_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalCliPoolSnapshot {
    pub active_total: usize,
    pub active_non_owner: usize,
    pub max_concurrency: usize,
    pub effective_reserved_owner_slots: usize,
    pub queued_len: usize,
    pub max_queue_size: usize,
}

impl ExternalCliPoolSnapshot {
    pub fn available_permits(&self) -> usize {
        self.max_concurrency.saturating_sub(self.active_total)
    }
}

struct QueueWaiter {
    waiter_id: u64,
    priority: ExternalCliQueuePriority,
    seq: u64,
    #[allow(dead_code)]
    session_key: Option<String>,
    grant_tx: oneshot::Sender<ExternalCliPoolPermit>,
}

struct PoolState {
    max_concurrency: usize,
    reserved_owner_slots: usize,
    max_queue_size: usize,
    active_total: usize,
    active_non_owner: usize,
    next_waiter_id: u64,
    next_seq: u64,
    waiters: Vec<QueueWaiter>,
}

impl PoolState {
    fn effective_reserved_owner_slots(&self) -> usize {
        if self.max_concurrency >= 2 {
            self.reserved_owner_slots.min(self.max_concurrency - 1)
        } else {
            0
        }
    }

    fn non_owner_cap(&self) -> usize {
        self.max_concurrency
            .saturating_sub(self.effective_reserved_owner_slots())
    }

    fn can_admit(&self, priority: ExternalCliQueuePriority) -> bool {
        if self.active_total >= self.max_concurrency {
            return false;
        }
        match priority {
            ExternalCliQueuePriority::OwnerP2p => true,
            ExternalCliQueuePriority::GroupInteractive | ExternalCliQueuePriority::Background => {
                self.active_non_owner < self.non_owner_cap()
            }
        }
    }

    fn record_acquire(&mut self, priority: ExternalCliQueuePriority) {
        self.active_total += 1;
        if priority != ExternalCliQueuePriority::OwnerP2p {
            self.active_non_owner += 1;
        }
    }

    fn record_release(&mut self, priority: ExternalCliQueuePriority) {
        self.active_total = self.active_total.saturating_sub(1);
        if priority != ExternalCliQueuePriority::OwnerP2p {
            self.active_non_owner = self.active_non_owner.saturating_sub(1);
        }
    }

    fn next_eligible_waiter_index(&self) -> Option<usize> {
        self.waiters
            .iter()
            .enumerate()
            .filter(|(_, waiter)| self.can_admit(waiter.priority))
            .max_by(|(_, a), (_, b)| a.priority.cmp(&b.priority).then_with(|| b.seq.cmp(&a.seq)))
            .map(|(idx, _)| idx)
    }

    fn ahead_count(&self, waiter_id: u64) -> Option<usize> {
        let target = self
            .waiters
            .iter()
            .find(|waiter| waiter.waiter_id == waiter_id)?;
        let count = self
            .waiters
            .iter()
            .filter(|other| {
                other.waiter_id != waiter_id
                    && (other.priority > target.priority
                        || (other.priority == target.priority && other.seq < target.seq))
            })
            .count();
        Some(count)
    }
}

pub struct ExternalCliConcurrencyPool {
    kind: ExternalCliPoolKind,
    state: Mutex<PoolState>,
}

pub struct ExternalCliPoolPermit {
    pool: Arc<ExternalCliConcurrencyPool>,
    priority: ExternalCliQueuePriority,
    armed: bool,
}

impl ExternalCliPoolPermit {
    fn new(pool: Arc<ExternalCliConcurrencyPool>, priority: ExternalCliQueuePriority) -> Self {
        Self {
            pool,
            priority,
            armed: true,
        }
    }

    fn disarm(mut self) {
        self.armed = false;
    }

    #[cfg(test)]
    pub(crate) fn priority(&self) -> ExternalCliQueuePriority {
        self.priority
    }
}

impl Drop for ExternalCliPoolPermit {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.pool.release(self.priority);
    }
}

pub struct PendingPoolTicket {
    pool: Arc<ExternalCliConcurrencyPool>,
    waiter_id: u64,
    priority: ExternalCliQueuePriority,
    grant_rx: oneshot::Receiver<ExternalCliPoolPermit>,
    completed: bool,
}

impl PendingPoolTicket {
    pub fn ahead_count(&self) -> Option<usize> {
        self.pool.ahead_count(self.waiter_id)
    }

    pub fn pool_snapshot(&self) -> ExternalCliPoolSnapshot {
        self.pool.snapshot()
    }

    pub async fn wait(
        mut self,
        cancel_rx: &mut watch::Receiver<bool>,
        timeout: Option<Duration>,
        notice_delay: Option<Duration>,
        progress_tx: Option<&mpsc::Sender<ExternalCliProgressEvent>>,
    ) -> Result<ExternalCliPoolPermit, String> {
        if *cancel_rx.borrow() {
            return Err(EXTERNAL_CLI_CANCELLED_WHILE_QUEUED_ERROR.to_string());
        }

        let started = tokio::time::Instant::now();
        let mut timeout_sleep = timeout.map(|duration| Box::pin(tokio::time::sleep(duration)));
        let mut notice_sleep = notice_delay
            .filter(|duration| !duration.is_zero())
            .map(|duration| Box::pin(tokio::time::sleep(duration)));
        let mut notice_sent = false;

        loop {
            tokio::select! {
                granted = &mut self.grant_rx => {
                    self.completed = true;
                    return granted.map_err(|_| "external CLI concurrency queue closed".to_string());
                }
                changed = cancel_rx.changed() => {
                    if changed.is_ok() && *cancel_rx.borrow() {
                        return Err(EXTERNAL_CLI_CANCELLED_WHILE_QUEUED_ERROR.to_string());
                    }
                    return Err("external CLI queue cancellation channel closed".to_string());
                }
                _ = async {
                    match timeout_sleep.as_mut() {
                        Some(timer) => timer.await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    let secs = timeout.map(|d| d.as_secs()).unwrap_or_default();
                    return Err(format!("external CLI queue timed out after {secs} seconds"));
                }
                _ = async {
                    match notice_sleep.as_mut() {
                        Some(timer) if !notice_sent => timer.await,
                        _ => std::future::pending::<()>().await,
                    }
                } => {
                    notice_sent = true;
                    notice_sleep = None;
                    if let Some(tx) = progress_tx {
                        let ahead = self.ahead_count().unwrap_or(0);
                        let snapshot = self.pool_snapshot();
                        let waited_secs = started.elapsed().as_secs().max(1);
                        let event = build_queue_waiting_progress_event(
                            self.pool.kind,
                            self.priority,
                            ahead,
                            snapshot.active_total,
                            snapshot.max_concurrency,
                            waited_secs,
                        );
                        let _ = tx.try_send(event);
                    }
                }
            }
        }
    }
}

impl Drop for PendingPoolTicket {
    fn drop(&mut self) {
        if !self.completed {
            self.pool.cancel_waiter(self.waiter_id);
        }
    }
}

pub enum PoolAcquireStart {
    Acquired(ExternalCliPoolPermit),
    Queued(PendingPoolTicket),
}

impl ExternalCliConcurrencyPool {
    pub fn new(
        kind: ExternalCliPoolKind,
        max_concurrency: usize,
        reserved_owner_slots: usize,
        max_queue_size: usize,
    ) -> Arc<Self> {
        Arc::new(Self {
            kind,
            state: Mutex::new(PoolState {
                max_concurrency: max_concurrency.max(1),
                reserved_owner_slots,
                max_queue_size: max_queue_size.clamp(
                    MIN_EXTERNAL_CLI_MAX_QUEUE_SIZE,
                    MAX_EXTERNAL_CLI_MAX_QUEUE_SIZE,
                ),
                active_total: 0,
                active_non_owner: 0,
                next_waiter_id: 1,
                next_seq: 1,
                waiters: Vec::new(),
            }),
        })
    }

    pub fn kind(&self) -> ExternalCliPoolKind {
        self.kind
    }

    pub fn snapshot(&self) -> ExternalCliPoolSnapshot {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        ExternalCliPoolSnapshot {
            active_total: state.active_total,
            active_non_owner: state.active_non_owner,
            max_concurrency: state.max_concurrency,
            effective_reserved_owner_slots: state.effective_reserved_owner_slots(),
            queued_len: state.waiters.len(),
            max_queue_size: state.max_queue_size,
        }
    }

    pub fn available_permits(&self) -> usize {
        self.snapshot().available_permits()
    }

    pub fn set_max_concurrency(self: &Arc<Self>, new_limit: usize) {
        let new_limit = new_limit.max(1);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.max_concurrency == new_limit {
            return;
        }
        state.max_concurrency = new_limit;
        self.dispatch_waiters_locked(&mut state);
    }

    pub fn set_reserved_owner_slots(self: &Arc<Self>, reserved: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.reserved_owner_slots == reserved {
            return;
        }
        state.reserved_owner_slots = reserved;
        self.dispatch_waiters_locked(&mut state);
    }

    pub fn set_max_queue_size(&self, max_queue_size: usize) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.max_queue_size = max_queue_size.clamp(
            MIN_EXTERNAL_CLI_MAX_QUEUE_SIZE,
            MAX_EXTERNAL_CLI_MAX_QUEUE_SIZE,
        );
    }

    pub fn try_acquire_or_enqueue(
        self: &Arc<Self>,
        priority: ExternalCliQueuePriority,
        session_key: Option<String>,
    ) -> Result<PoolAcquireStart, String> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // If there are already higher-or-equal priority eligible waiters queued,
        // avoid bypassing FIFO order; otherwise admit immediately when capacity permits.
        let has_higher_waiter = state
            .waiters
            .iter()
            .any(|waiter| waiter.priority >= priority);
        if !has_higher_waiter && state.can_admit(priority) {
            state.record_acquire(priority);
            return Ok(PoolAcquireStart::Acquired(ExternalCliPoolPermit::new(
                Arc::clone(self),
                priority,
            )));
        }
        if state.waiters.len() >= state.max_queue_size {
            return Err(format!(
                "external CLI {} queue is full ({}/{}); please wait for active runs to finish",
                self.kind.as_str(),
                state.waiters.len(),
                state.max_queue_size
            ));
        }
        let waiter_id = state.next_waiter_id;
        state.next_waiter_id = state.next_waiter_id.wrapping_add(1);
        let seq = state.next_seq;
        state.next_seq = state.next_seq.wrapping_add(1);
        let (grant_tx, grant_rx) = oneshot::channel();
        state.waiters.push(QueueWaiter {
            waiter_id,
            priority,
            seq,
            session_key,
            grant_tx,
        });
        Ok(PoolAcquireStart::Queued(PendingPoolTicket {
            pool: Arc::clone(self),
            waiter_id,
            priority,
            grant_rx,
            completed: false,
        }))
    }

    fn ahead_count(&self, waiter_id: u64) -> Option<usize> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.ahead_count(waiter_id)
    }

    fn cancel_waiter(&self, waiter_id: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.waiters.retain(|waiter| waiter.waiter_id != waiter_id);
    }

    fn release(self: &Arc<Self>, priority: ExternalCliQueuePriority) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.record_release(priority);
        self.dispatch_waiters_locked(&mut state);
    }

    fn dispatch_waiters_locked(self: &Arc<Self>, state: &mut PoolState) {
        while let Some(idx) = state.next_eligible_waiter_index() {
            let waiter = state.waiters.remove(idx);
            state.record_acquire(waiter.priority);
            let permit = ExternalCliPoolPermit::new(Arc::clone(self), waiter.priority);
            if let Err(returned_permit) = waiter.grant_tx.send(permit) {
                // Waiter receiver was already dropped; disarm without re-locking
                // and immediately pass the slot to the next eligible waiter.
                returned_permit.disarm();
                state.record_release(waiter.priority);
            }
        }
    }
}

pub fn build_queue_waiting_progress_event(
    pool: ExternalCliPoolKind,
    priority: ExternalCliQueuePriority,
    ahead: usize,
    active: usize,
    max_concurrency: usize,
    waited_secs: u64,
) -> ExternalCliProgressEvent {
    let content = if ahead == 0 {
        format!("当前并发已满（{active}/{max_concurrency}），正在排队等待空闲槽位，马上轮到处理")
    } else {
        format!(
            "当前并发已满（{active}/{max_concurrency}），正在排队等待执行（前方还有 {ahead} 个任务）"
        )
    };
    ExternalCliProgressEvent {
        event_type: ExternalCliProgressEventType::Status,
        content,
        title: Some("queued".to_string()),
        raw: serde_json::json!({
            "type": "queue_waiting",
            "pool": pool.as_str(),
            "priority": priority.as_str(),
            "ahead": ahead,
            "position": ahead.saturating_add(1),
            "active": active,
            "maxConcurrency": max_concurrency,
            "waitedSecs": waited_secs,
        }),
    }
}

pub fn parse_queue_waiting_event(
    event: &ExternalCliProgressEvent,
) -> Option<ExternalCliQueueWaitingInfo> {
    if event.event_type != ExternalCliProgressEventType::Status {
        return None;
    }
    if event.raw.get("type").and_then(serde_json::Value::as_str) != Some("queue_waiting") {
        return None;
    }
    let pool = event
        .raw
        .get("pool")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("chat")
        .to_string();
    let priority = event
        .raw
        .get("priority")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("group_interactive")
        .to_string();
    let ahead = event
        .raw
        .get("ahead")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as usize;
    let position = event
        .raw
        .get("position")
        .and_then(serde_json::Value::as_u64)
        .map(|v| v as usize)
        .unwrap_or_else(|| ahead.saturating_add(1));
    let active = event
        .raw
        .get("active")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as usize;
    let max_concurrency = event
        .raw
        .get("maxConcurrency")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0) as usize;
    let waited_secs = event
        .raw
        .get("waitedSecs")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(0);
    Some(ExternalCliQueueWaitingInfo {
        pool,
        priority,
        ahead,
        position,
        active,
        max_concurrency,
        waited_secs,
    })
}

pub(super) fn parse_max_concurrency_value(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .map(|value| value.min(MAX_EXTERNAL_CLI_CHAT_CONCURRENCY))
        .unwrap_or(DEFAULT_EXTERNAL_CLI_MAX_CONCURRENCY)
}

pub(super) fn parse_worker_max_concurrency_value(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .map(|value| value.min(MAX_EXTERNAL_CLI_WORKER_CONCURRENCY))
        .unwrap_or(DEFAULT_EXTERNAL_CLI_WORKER_MAX_CONCURRENCY)
}

pub(super) fn parse_max_queue_size_value(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .map(|value| {
            value.clamp(
                MIN_EXTERNAL_CLI_MAX_QUEUE_SIZE,
                MAX_EXTERNAL_CLI_MAX_QUEUE_SIZE,
            )
        })
        .unwrap_or(DEFAULT_EXTERNAL_CLI_MAX_QUEUE_SIZE)
}

pub(super) fn parse_owner_reserved_slots_value(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .map(|value| value.min(4))
        .unwrap_or(DEFAULT_EXTERNAL_CLI_OWNER_RESERVED_SLOTS)
}

pub(super) fn parse_queue_timeout_value(raw: Option<&str>) -> Option<Duration> {
    raw.and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|value| *value > 0)
        .map(|value| Duration::from_secs(value.min(MAX_EXTERNAL_CLI_QUEUE_TIMEOUT_SECS)))
}

pub(super) fn parse_queue_notice_delay_value(raw: Option<&str>) -> Option<Duration> {
    match raw {
        Some(value) => value
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|value| *value > 0)
            .map(Duration::from_secs),
        None => Some(Duration::from_secs(
            DEFAULT_EXTERNAL_CLI_QUEUE_NOTICE_DELAY_SECS,
        )),
    }
}

pub(super) fn external_cli_max_concurrency() -> usize {
    parse_max_concurrency_value(
        std::env::var("BIFROST_EXTERNAL_CLI_MAX_CONCURRENCY")
            .ok()
            .as_deref(),
    )
}

pub(super) fn external_cli_worker_max_concurrency() -> usize {
    parse_worker_max_concurrency_value(
        std::env::var("BIFROST_EXTERNAL_CLI_WORKER_MAX_CONCURRENCY")
            .ok()
            .as_deref(),
    )
}

pub(super) fn external_cli_max_queue_size() -> usize {
    parse_max_queue_size_value(
        std::env::var("BIFROST_EXTERNAL_CLI_MAX_QUEUE_SIZE")
            .ok()
            .as_deref(),
    )
}

pub(super) fn external_cli_owner_reserved_slots() -> usize {
    parse_owner_reserved_slots_value(
        std::env::var("BIFROST_EXTERNAL_CLI_OWNER_RESERVED_SLOTS")
            .ok()
            .as_deref(),
    )
}

/// Optional queue timeout. Defaults to `None` so queued requests wait cleanly in
/// the bounded priority queue instead of failing after 30 seconds. Setting
/// `BIFROST_EXTERNAL_CLI_QUEUE_TIMEOUT_SECS=<positive int>` explicitly re-enables
/// a hard wait timeout for backward compatibility and tests.
pub(super) fn external_cli_queue_timeout() -> Option<Duration> {
    parse_queue_timeout_value(
        std::env::var("BIFROST_EXTERNAL_CLI_QUEUE_TIMEOUT_SECS")
            .ok()
            .as_deref(),
    )
}

pub(super) fn external_cli_queue_notice_delay() -> Option<Duration> {
    parse_queue_notice_delay_value(
        std::env::var("BIFROST_EXTERNAL_CLI_QUEUE_NOTICE_DELAY_SECS")
            .ok()
            .as_deref(),
    )
}

static EXTERNAL_CLI_CHAT_POOL: once_cell::sync::Lazy<Arc<ExternalCliConcurrencyPool>> =
    once_cell::sync::Lazy::new(|| {
        ExternalCliConcurrencyPool::new(
            ExternalCliPoolKind::Chat,
            external_cli_max_concurrency(),
            external_cli_owner_reserved_slots(),
            external_cli_max_queue_size(),
        )
    });

static EXTERNAL_CLI_WORKER_POOL: once_cell::sync::Lazy<Arc<ExternalCliConcurrencyPool>> =
    once_cell::sync::Lazy::new(|| {
        ExternalCliConcurrencyPool::new(
            ExternalCliPoolKind::Worker,
            external_cli_worker_max_concurrency(),
            0,
            external_cli_max_queue_size(),
        )
    });

static PROVIDER_CHAT_CONCURRENCY_OVERRIDES: once_cell::sync::Lazy<dashmap::DashMap<String, usize>> =
    once_cell::sync::Lazy::new(dashmap::DashMap::new);

pub fn external_cli_pool_kind_for_session(session_key: &str) -> ExternalCliPoolKind {
    if session_key.starts_with("mgr-worker:") {
        ExternalCliPoolKind::Worker
    } else {
        ExternalCliPoolKind::Chat
    }
}

pub fn external_cli_pool_for_session(
    session_key: &str,
) -> &'static Arc<ExternalCliConcurrencyPool> {
    match external_cli_pool_kind_for_session(session_key) {
        ExternalCliPoolKind::Worker => &EXTERNAL_CLI_WORKER_POOL,
        ExternalCliPoolKind::Chat => &EXTERNAL_CLI_CHAT_POOL,
    }
}

pub fn sync_provider_chat_max_concurrency(provider_id: &str, chat_max_concurrency: Option<usize>) {
    let provider_id = provider_id.trim();
    if !provider_id.is_empty() {
        match chat_max_concurrency {
            Some(limit) => {
                let clamped = limit.clamp(1, MAX_EXTERNAL_CLI_CHAT_CONCURRENCY);
                PROVIDER_CHAT_CONCURRENCY_OVERRIDES.insert(provider_id.to_string(), clamped);
            }
            None => {
                PROVIDER_CHAT_CONCURRENCY_OVERRIDES.remove(provider_id);
            }
        }
    }
    let effective = PROVIDER_CHAT_CONCURRENCY_OVERRIDES
        .iter()
        .map(|entry| *entry.value())
        .max()
        .unwrap_or_else(external_cli_max_concurrency);
    EXTERNAL_CLI_CHAT_POOL.set_max_concurrency(effective);
}

pub fn set_external_cli_queue_priority(
    request: &mut ExternalCliRunRequest,
    priority: ExternalCliQueuePriority,
) {
    if !request.params.is_object() {
        request.params = serde_json::json!({});
    }
    if let Some(params) = request.params.as_object_mut() {
        params.insert(
            PARAM_QUEUE_PRIORITY.to_string(),
            serde_json::Value::String(priority.as_str().to_string()),
        );
    }
}

pub fn set_external_cli_chat_max_concurrency(
    request: &mut ExternalCliRunRequest,
    chat_max_concurrency: Option<usize>,
) {
    let Some(limit) = chat_max_concurrency else {
        return;
    };
    let clamped = limit.clamp(1, MAX_EXTERNAL_CLI_CHAT_CONCURRENCY);
    if !request.params.is_object() {
        request.params = serde_json::json!({});
    }
    if let Some(params) = request.params.as_object_mut() {
        params.insert(
            PARAM_CHAT_MAX_CONCURRENCY.to_string(),
            serde_json::json!(clamped),
        );
    }
}

pub fn external_cli_chat_max_concurrency_hint(request: &ExternalCliRunRequest) -> Option<usize> {
    request
        .params
        .get(PARAM_CHAT_MAX_CONCURRENCY)
        .and_then(serde_json::Value::as_u64)
        .map(|v| (v as usize).clamp(1, MAX_EXTERNAL_CLI_CHAT_CONCURRENCY))
}

pub fn external_cli_queue_priority_for_request(
    request: &ExternalCliRunRequest,
) -> ExternalCliQueuePriority {
    if let Some(explicit) = request
        .params
        .get(PARAM_QUEUE_PRIORITY)
        .and_then(serde_json::Value::as_str)
        .and_then(ExternalCliQueuePriority::parse)
    {
        return explicit;
    }
    let session_key = request.session_key.as_deref().unwrap_or_default().trim();
    infer_queue_priority_from_session_key(session_key)
}

pub fn infer_queue_priority_from_session_key(session_key: &str) -> ExternalCliQueuePriority {
    let key = session_key.trim();
    if key.is_empty() {
        return ExternalCliQueuePriority::GroupInteractive;
    }
    if key.starts_with("mgr-schedule:") || key.contains(":schedule:") {
        return ExternalCliQueuePriority::Background;
    }
    if key.starts_with("mgr-worker:")
        || key.contains(":group:")
        || key.contains(":doc:")
        || key.starts_with("web:")
    {
        return ExternalCliQueuePriority::GroupInteractive;
    }
    ExternalCliQueuePriority::OwnerP2p
}

pub(super) fn apply_request_pool_concurrency_hint(request: &ExternalCliRunRequest) {
    let session_key = request.session_key.as_deref().unwrap_or_default();
    if external_cli_pool_kind_for_session(session_key) != ExternalCliPoolKind::Chat {
        return;
    }
    if let Some(limit) = external_cli_chat_max_concurrency_hint(request) {
        if let Some(provider_id) = request
            .provider_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            sync_provider_chat_max_concurrency(provider_id, Some(limit));
        } else {
            EXTERNAL_CLI_CHAT_POOL.set_max_concurrency(limit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_request(session_key: Option<&str>) -> ExternalCliRunRequest {
        ExternalCliRunRequest {
            message: "hello".to_string(),
            images: Vec::new(),
            files: Vec::new(),
            operation: "chat".to_string(),
            params: serde_json::Value::Null,
            provider_id: Some("feishu-main".to_string()),
            runner_id: Some("codex".to_string()),
            session_key: session_key.map(ToString::to_string),
            runtime: "external_cli".to_string(),
            adapter: "codex".to_string(),
            work_dir: None,
            instructions: None,
            adapter_config: Default::default(),
            allow_work_dirs: Vec::new(),
            inject_bifrost_tools: false,
            skill_paths: Vec::new(),
        }
    }

    #[tokio::test]
    async fn chat_pool_reserves_owner_p2p_slot_while_group_chats_fill_general_slots() {
        let pool = ExternalCliConcurrencyPool::new(ExternalCliPoolKind::Chat, 4, 1, 16);

        // 3 group chats acquire immediately (non-owner cap = 4 - 1 = 3).
        let g1 = match pool
            .try_acquire_or_enqueue(
                ExternalCliQueuePriority::GroupInteractive,
                Some("im:p:group:g1".to_string()),
            )
            .unwrap()
        {
            PoolAcquireStart::Acquired(p) => p,
            PoolAcquireStart::Queued(_) => panic!("g1 should acquire immediately"),
        };
        let g2 = match pool
            .try_acquire_or_enqueue(
                ExternalCliQueuePriority::GroupInteractive,
                Some("im:p:group:g2".to_string()),
            )
            .unwrap()
        {
            PoolAcquireStart::Acquired(p) => p,
            PoolAcquireStart::Queued(_) => panic!("g2 should acquire immediately"),
        };
        let g3 = match pool
            .try_acquire_or_enqueue(
                ExternalCliQueuePriority::GroupInteractive,
                Some("im:p:group:g3".to_string()),
            )
            .unwrap()
        {
            PoolAcquireStart::Acquired(p) => p,
            PoolAcquireStart::Queued(_) => panic!("g3 should acquire immediately"),
        };

        // 4th group chat queues instead of consuming the Owner P2P reserved slot.
        let g4_ticket = match pool
            .try_acquire_or_enqueue(
                ExternalCliQueuePriority::GroupInteractive,
                Some("im:p:group:g4".to_string()),
            )
            .unwrap()
        {
            PoolAcquireStart::Queued(ticket) => ticket,
            PoolAcquireStart::Acquired(_) => panic!("g4 must wait to preserve Owner P2P slot"),
        };
        assert_eq!(g4_ticket.ahead_count(), Some(0));
        assert_eq!(pool.snapshot().queued_len, 1);

        // Owner P2P acquires the reserved 4th slot immediately with zero wait!
        let owner_permit = match pool
            .try_acquire_or_enqueue(
                ExternalCliQueuePriority::OwnerP2p,
                Some("feishu-main:ou_owner".to_string()),
            )
            .unwrap()
        {
            PoolAcquireStart::Acquired(p) => p,
            PoolAcquireStart::Queued(_) => {
                panic!("Owner P2P must acquire reserved slot immediately")
            }
        };
        assert_eq!(owner_permit.priority(), ExternalCliQueuePriority::OwnerP2p);
        assert_eq!(pool.snapshot().active_total, 4);
        assert_eq!(pool.snapshot().active_non_owner, 3);

        // Releasing Owner P2P keeps g4 queued (still 3 non-owner active), preserving the reserved slot.
        drop(owner_permit);
        assert_eq!(pool.snapshot().active_total, 3);
        assert_eq!(pool.snapshot().queued_len, 1);

        // Releasing one group chat immediately grants g4!
        drop(g1);
        let (_cancel_tx, mut cancel_rx) = watch::channel(false);
        let g4_permit = g4_ticket
            .wait(&mut cancel_rx, Some(Duration::from_secs(1)), None, None)
            .await
            .expect("g4 should acquire after g1 drops");
        assert_eq!(pool.snapshot().active_total, 3);
        assert_eq!(pool.snapshot().queued_len, 0);

        drop((g2, g3, g4_permit));
        assert_eq!(pool.snapshot().active_total, 0);
        assert_eq!(pool.snapshot().active_non_owner, 0);
    }

    #[tokio::test]
    async fn priority_dequeue_orders_owner_then_group_then_background_with_fifo_tiebreak() {
        let pool = ExternalCliConcurrencyPool::new(ExternalCliPoolKind::Chat, 1, 1, 16);
        // max_concurrency = 1 => effective reserved = 0 so group chats can run too.
        assert_eq!(pool.snapshot().effective_reserved_owner_slots, 0);

        let holder = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::GroupInteractive, None)
            .unwrap()
        {
            PoolAcquireStart::Acquired(p) => p,
            PoolAcquireStart::Queued(_) => panic!("holder should acquire immediately"),
        };

        let bg1 = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::Background, Some("bg1".into()))
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("bg1 should queue"),
        };
        let grp1 = match pool
            .try_acquire_or_enqueue(
                ExternalCliQueuePriority::GroupInteractive,
                Some("grp1".into()),
            )
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("grp1 should queue"),
        };
        let owner1 = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::OwnerP2p, Some("owner1".into()))
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("owner1 should queue"),
        };
        let owner2 = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::OwnerP2p, Some("owner2".into()))
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("owner2 should queue"),
        };
        let grp2 = match pool
            .try_acquire_or_enqueue(
                ExternalCliQueuePriority::GroupInteractive,
                Some("grp2".into()),
            )
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("grp2 should queue"),
        };

        // Check ahead counts reflect priority order: owner1(0), owner2(1), grp1(2), grp2(3), bg1(4).
        assert_eq!(owner1.ahead_count(), Some(0));
        assert_eq!(owner2.ahead_count(), Some(1));
        assert_eq!(grp1.ahead_count(), Some(2));
        assert_eq!(grp2.ahead_count(), Some(3));
        assert_eq!(bg1.ahead_count(), Some(4));

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let spawn_waiter = |label: &'static str,
                            ticket: PendingPoolTicket,
                            order: Arc<Mutex<Vec<&'static str>>>| {
            tokio::spawn(async move {
                let (_tx, mut rx) = watch::channel(false);
                let permit = ticket.wait(&mut rx, None, None, None).await.unwrap();
                order.lock().unwrap().push(label);
                tokio::task::yield_now().await;
                drop(permit);
            })
        };

        let t_bg1 = spawn_waiter("bg1", bg1, Arc::clone(&order));
        let t_grp1 = spawn_waiter("grp1", grp1, Arc::clone(&order));
        let t_owner1 = spawn_waiter("owner1", owner1, Arc::clone(&order));
        let t_owner2 = spawn_waiter("owner2", owner2, Arc::clone(&order));
        let t_grp2 = spawn_waiter("grp2", grp2, Arc::clone(&order));

        tokio::task::yield_now().await;
        drop(holder);

        for handle in [t_bg1, t_grp1, t_owner1, t_owner2, t_grp2] {
            handle.await.unwrap();
        }
        assert_eq!(
            *order.lock().unwrap(),
            vec!["owner1", "owner2", "grp1", "grp2", "bg1"]
        );
        assert_eq!(pool.snapshot().active_total, 0);
        assert_eq!(pool.snapshot().queued_len, 0);
    }

    #[tokio::test]
    async fn pool_enforces_bounded_queue_capacity_and_frees_on_cancel() {
        let pool = ExternalCliConcurrencyPool::new(ExternalCliPoolKind::Chat, 1, 0, 2);
        let holder = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::GroupInteractive, None)
            .unwrap()
        {
            PoolAcquireStart::Acquired(p) => p,
            _ => panic!("holder"),
        };

        let w1 = match pool
            .try_acquire_or_enqueue(
                ExternalCliQueuePriority::GroupInteractive,
                Some("w1".into()),
            )
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("w1 queued"),
        };
        let w2 = match pool
            .try_acquire_or_enqueue(
                ExternalCliQueuePriority::GroupInteractive,
                Some("w2".into()),
            )
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("w2 queued"),
        };

        let full_err = pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::OwnerP2p, Some("w3".into()))
            .err()
            .expect("3rd waiter must be rejected when max_queue_size=2");
        assert!(full_err.contains("queue is full (2/2)"), "{full_err}");

        // Cancel w1 via watch channel and confirm queue slot is freed immediately.
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let w1_task = tokio::spawn(async move { w1.wait(&mut cancel_rx, None, None, None).await });
        tokio::task::yield_now().await;
        cancel_tx.send(true).unwrap();
        let w1_err = w1_task.await.unwrap().err().expect("w1 cancelled");
        assert_eq!(w1_err, EXTERNAL_CLI_CANCELLED_WHILE_QUEUED_ERROR);
        assert_eq!(pool.snapshot().queued_len, 1);

        // Now a new waiter fits cleanly.
        let w3 = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::OwnerP2p, Some("w3".into()))
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("w3 should fit after w1 cancelled"),
        };
        assert_eq!(pool.snapshot().queued_len, 2);

        // Drop holder -> w3 (higher priority) gets the slot, then w2.
        drop(holder);
        let (_tx3, mut rx3) = watch::channel(false);
        let p3 = w3
            .wait(&mut rx3, Some(Duration::from_secs(1)), None, None)
            .await
            .unwrap();
        assert_eq!(pool.snapshot().active_total, 1);
        drop(p3);

        let (_tx2, mut rx2) = watch::channel(false);
        let p2 = w2
            .wait(&mut rx2, Some(Duration::from_secs(1)), None, None)
            .await
            .unwrap();
        drop(p2);
        assert_eq!(pool.snapshot().active_total, 0);
        assert_eq!(pool.snapshot().queued_len, 0);
    }

    #[tokio::test]
    async fn pool_wait_emits_queue_notice_once_and_respects_explicit_timeout() {
        let pool = ExternalCliConcurrencyPool::new(ExternalCliPoolKind::Chat, 1, 0, 8);
        let holder = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::GroupInteractive, None)
            .unwrap()
        {
            PoolAcquireStart::Acquired(p) => p,
            _ => panic!("holder"),
        };
        let ticket = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::GroupInteractive, Some("q".into()))
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("queued"),
        };

        let (progress_tx, mut progress_rx) = mpsc::channel(8);
        let (_cancel_tx, mut cancel_rx) = watch::channel(false);
        let err = ticket
            .wait(
                &mut cancel_rx,
                Some(Duration::from_millis(120)),
                Some(Duration::from_millis(30)),
                Some(&progress_tx),
            )
            .await
            .err()
            .expect("explicit timeout should trigger");
        assert!(err.contains("external CLI queue timed out"), "{err}");

        let event = progress_rx
            .try_recv()
            .expect("queue waiting status event should be emitted");
        let parsed = parse_queue_waiting_event(&event).expect("parse queue_waiting event");
        assert_eq!(parsed.pool, "chat");
        assert_eq!(parsed.priority, "group_interactive");
        assert_eq!(parsed.ahead, 0);
        assert_eq!(parsed.position, 1);
        assert_eq!(parsed.active, 1);
        assert_eq!(parsed.max_concurrency, 1);
        assert!(
            progress_rx.try_recv().is_err(),
            "notice must be emitted at most once"
        );

        drop(holder);
        assert_eq!(pool.snapshot().active_total, 0);
        assert_eq!(pool.snapshot().queued_len, 0);
    }

    #[tokio::test]
    async fn pool_dynamic_max_concurrency_increase_wakes_queued_waiters() {
        let pool = ExternalCliConcurrencyPool::new(ExternalCliPoolKind::Chat, 1, 0, 8);
        let holder = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::GroupInteractive, None)
            .unwrap()
        {
            PoolAcquireStart::Acquired(p) => p,
            _ => panic!("holder"),
        };
        let ticket = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::GroupInteractive, None)
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("queued"),
        };

        // Increasing max_concurrency from 1 -> 2 immediately dispatches the queued waiter!
        pool.set_max_concurrency(2);
        let (_tx, mut rx) = watch::channel(false);
        let permit = ticket
            .wait(&mut rx, Some(Duration::from_secs(1)), None, None)
            .await
            .expect("queued waiter should wake when max_concurrency increases");
        assert_eq!(pool.snapshot().active_total, 2);

        drop((holder, permit));
        assert_eq!(pool.snapshot().active_total, 0);
    }

    #[tokio::test]
    async fn pool_dropping_ticket_after_grant_does_not_leak_slot() {
        let pool = ExternalCliConcurrencyPool::new(ExternalCliPoolKind::Chat, 1, 0, 8);
        let holder = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::GroupInteractive, None)
            .unwrap()
        {
            PoolAcquireStart::Acquired(p) => p,
            _ => panic!("holder"),
        };
        let abandoned = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::OwnerP2p, Some("abandoned".into()))
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("abandoned queued"),
        };
        let survivor = match pool
            .try_acquire_or_enqueue(
                ExternalCliQueuePriority::GroupInteractive,
                Some("survivor".into()),
            )
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("survivor queued"),
        };

        // Release holder -> permit is sent into abandoned's oneshot channel.
        drop(holder);
        // Drop abandoned without polling -> permit inside oneshot drops and hands off to survivor!
        drop(abandoned);

        let (_tx, mut rx) = watch::channel(false);
        let permit = survivor
            .wait(&mut rx, Some(Duration::from_secs(1)), None, None)
            .await
            .expect("survivor must receive permit after abandoned ticket drops");
        assert_eq!(pool.snapshot().active_total, 1);
        drop(permit);
        assert_eq!(pool.snapshot().active_total, 0);
    }

    #[test]
    fn queue_priority_inference_and_explicit_params_work_as_expected() {
        assert_eq!(
            infer_queue_priority_from_session_key("feishu-main:ou_owner"),
            ExternalCliQueuePriority::OwnerP2p
        );
        assert_eq!(
            infer_queue_priority_from_session_key("im:feishu-main:group:oc_1:thread:omt_1"),
            ExternalCliQueuePriority::GroupInteractive
        );
        assert_eq!(
            infer_queue_priority_from_session_key("im:feishu-main:doc:docx:tok:c1"),
            ExternalCliQueuePriority::GroupInteractive
        );
        assert_eq!(
            infer_queue_priority_from_session_key("mgr-schedule:feishu-main:sched_1"),
            ExternalCliQueuePriority::Background
        );
        assert_eq!(
            infer_queue_priority_from_session_key(""),
            ExternalCliQueuePriority::GroupInteractive
        );

        let mut req = sample_request(Some("feishu-main:ou_owner"));
        assert_eq!(
            external_cli_queue_priority_for_request(&req),
            ExternalCliQueuePriority::OwnerP2p
        );
        set_external_cli_queue_priority(&mut req, ExternalCliQueuePriority::Background);
        assert_eq!(
            external_cli_queue_priority_for_request(&req),
            ExternalCliQueuePriority::Background
        );

        set_external_cli_chat_max_concurrency(&mut req, Some(8));
        assert_eq!(external_cli_chat_max_concurrency_hint(&req), Some(8));
        set_external_cli_chat_max_concurrency(&mut req, Some(99));
        assert_eq!(external_cli_chat_max_concurrency_hint(&req), Some(16));
    }

    #[test]
    fn default_queue_timeout_is_none_and_explicit_env_is_honored() {
        assert_eq!(parse_queue_timeout_value(None), None);
        assert_eq!(parse_queue_timeout_value(Some("0")), None);
        assert_eq!(parse_queue_timeout_value(Some("invalid")), None);
        assert_eq!(
            parse_queue_timeout_value(Some("45")),
            Some(Duration::from_secs(45))
        );
        assert_eq!(
            parse_queue_timeout_value(Some("999999")),
            Some(Duration::from_secs(MAX_EXTERNAL_CLI_QUEUE_TIMEOUT_SECS))
        );
        let _ = external_cli_queue_timeout();
        let _ = external_cli_queue_notice_delay();
        let _ = external_cli_max_concurrency();
        let _ = external_cli_worker_max_concurrency();
        let _ = external_cli_max_queue_size();
        let _ = external_cli_owner_reserved_slots();
    }

    #[test]
    fn chat_and_worker_pools_are_isolated() {
        let chat = external_cli_pool_for_session("feishu-main:ou_owner");
        let worker = external_cli_pool_for_session("mgr-worker:feishu-main:wt_1");
        assert!(!Arc::ptr_eq(chat, worker));
        assert_eq!(chat.kind(), ExternalCliPoolKind::Chat);
        assert_eq!(worker.kind(), ExternalCliPoolKind::Worker);
    }

    #[test]
    fn priority_parse_and_queue_waiting_event_cover_all_branches() {
        assert_eq!(
            ExternalCliQueuePriority::parse("owner_p2p"),
            Some(ExternalCliQueuePriority::OwnerP2p)
        );
        assert_eq!(
            ExternalCliQueuePriority::parse("HIGH"),
            Some(ExternalCliQueuePriority::OwnerP2p)
        );
        assert_eq!(
            ExternalCliQueuePriority::parse("group_interactive"),
            Some(ExternalCliQueuePriority::GroupInteractive)
        );
        assert_eq!(
            ExternalCliQueuePriority::parse("normal"),
            Some(ExternalCliQueuePriority::GroupInteractive)
        );
        assert_eq!(
            ExternalCliQueuePriority::parse("background"),
            Some(ExternalCliQueuePriority::Background)
        );
        assert_eq!(
            ExternalCliQueuePriority::parse("isolated"),
            Some(ExternalCliQueuePriority::Background)
        );
        assert_eq!(ExternalCliQueuePriority::parse("unknown"), None);

        assert_eq!(ExternalCliQueuePriority::OwnerP2p.as_str(), "owner_p2p");
        assert_eq!(
            ExternalCliQueuePriority::GroupInteractive.as_str(),
            "group_interactive"
        );
        assert_eq!(ExternalCliQueuePriority::Background.as_str(), "background");

        let ev_zero = build_queue_waiting_progress_event(
            ExternalCliPoolKind::Chat,
            ExternalCliQueuePriority::OwnerP2p,
            0,
            4,
            4,
            6,
        );
        assert!(ev_zero.content.contains("马上轮到处理"));
        let parsed_zero = parse_queue_waiting_event(&ev_zero).unwrap();
        assert_eq!(parsed_zero.ahead, 0);
        assert_eq!(parsed_zero.position, 1);
        assert_eq!(parsed_zero.waited_secs, 6);

        let ev_ahead = build_queue_waiting_progress_event(
            ExternalCliPoolKind::Worker,
            ExternalCliQueuePriority::GroupInteractive,
            3,
            16,
            16,
            10,
        );
        assert!(ev_ahead.content.contains("前方还有 3 个任务"));
        let parsed_ahead = parse_queue_waiting_event(&ev_ahead).unwrap();
        assert_eq!(parsed_ahead.pool, "worker");
        assert_eq!(parsed_ahead.ahead, 3);
        assert_eq!(parsed_ahead.position, 4);

        let non_status = ExternalCliProgressEvent {
            event_type: ExternalCliProgressEventType::RunStarted,
            content: "started".to_string(),
            title: None,
            raw: serde_json::json!({"type": "queue_waiting"}),
        };
        assert!(parse_queue_waiting_event(&non_status).is_none());

        let other_status = ExternalCliProgressEvent {
            event_type: ExternalCliProgressEventType::Status,
            content: "thinking".to_string(),
            title: None,
            raw: serde_json::json!({"type": "other"}),
        };
        assert!(parse_queue_waiting_event(&other_status).is_none());
    }

    #[tokio::test]
    async fn env_parsers_and_provider_chat_concurrency_sync_work() {
        let _guard = super::super::external_cli_test_env_lock().await;
        assert_eq!(parse_max_concurrency_value(Some("7")), 7);
        assert_eq!(
            parse_max_concurrency_value(None),
            DEFAULT_EXTERNAL_CLI_MAX_CONCURRENCY
        );
        assert_eq!(parse_worker_max_concurrency_value(Some("20")), 20);
        assert_eq!(
            parse_worker_max_concurrency_value(None),
            DEFAULT_EXTERNAL_CLI_WORKER_MAX_CONCURRENCY
        );
        assert_eq!(parse_max_queue_size_value(Some("128")), 128);
        assert_eq!(
            parse_max_queue_size_value(None),
            DEFAULT_EXTERNAL_CLI_MAX_QUEUE_SIZE
        );
        assert_eq!(parse_owner_reserved_slots_value(Some("2")), 2);
        assert_eq!(
            parse_owner_reserved_slots_value(None),
            DEFAULT_EXTERNAL_CLI_OWNER_RESERVED_SLOTS
        );
        assert_eq!(
            parse_queue_notice_delay_value(Some("9")),
            Some(Duration::from_secs(9))
        );
        assert_eq!(parse_queue_notice_delay_value(Some("0")), None);
        assert_eq!(
            parse_queue_notice_delay_value(None),
            Some(Duration::from_secs(
                DEFAULT_EXTERNAL_CLI_QUEUE_NOTICE_DELAY_SECS
            ))
        );

        // Test sync_provider_chat_max_concurrency & cleanup
        let p1 = format!("test-sync-p1-{}", uuid::Uuid::new_v4());
        let p2 = format!("test-sync-p2-{}", uuid::Uuid::new_v4());
        sync_provider_chat_max_concurrency(&p1, Some(6));
        assert!(EXTERNAL_CLI_CHAT_POOL.snapshot().max_concurrency >= 6);
        sync_provider_chat_max_concurrency(&p2, Some(10));
        assert!(EXTERNAL_CLI_CHAT_POOL.snapshot().max_concurrency >= 10);

        let mut req = sample_request(Some("feishu-main:ou_owner"));
        req.provider_id = Some(p1.clone());
        set_external_cli_chat_max_concurrency(&mut req, Some(12));
        apply_request_pool_concurrency_hint(&req);
        assert!(EXTERNAL_CLI_CHAT_POOL.snapshot().max_concurrency >= 12);

        // Worker request hint is ignored for chat pool
        let mut worker_req = sample_request(Some("mgr-worker:feishu-main:wt_1"));
        set_external_cli_chat_max_concurrency(&mut worker_req, Some(2));
        apply_request_pool_concurrency_hint(&worker_req);
        assert!(EXTERNAL_CLI_CHAT_POOL.snapshot().max_concurrency >= 12);

        sync_provider_chat_max_concurrency(&p1, None);
        sync_provider_chat_max_concurrency(&p2, None);
    }

    #[tokio::test]
    async fn pool_handles_reserved_slot_reconfiguration_and_pre_cancelled_wait() {
        let pool = ExternalCliConcurrencyPool::new(ExternalCliPoolKind::Chat, 2, 1, 4);
        let g1 = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::GroupInteractive, None)
            .unwrap()
        {
            PoolAcquireStart::Acquired(p) => p,
            _ => panic!("g1"),
        };
        let g2_ticket = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::GroupInteractive, None)
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("g2 should wait because 1 slot is reserved for OwnerP2p"),
        };
        assert_eq!(pool.snapshot().effective_reserved_owner_slots, 1);

        // Reducing reserved_owner_slots to 0 wakes g2 immediately!
        pool.set_reserved_owner_slots(0);
        assert_eq!(pool.snapshot().effective_reserved_owner_slots, 0);
        let (_tx, mut rx) = watch::channel(false);
        let g2 = g2_ticket
            .wait(&mut rx, Some(Duration::from_secs(1)), None, None)
            .await
            .unwrap();

        // Pre-cancelled watch channel immediately aborts wait
        let g3_ticket = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::Background, None)
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("g3"),
        };
        let (_pre_tx, mut pre_rx) = watch::channel(true);
        let pre_err = g3_ticket
            .wait(&mut pre_rx, None, None, None)
            .await
            .err()
            .unwrap();
        assert_eq!(pre_err, EXTERNAL_CLI_CANCELLED_WHILE_QUEUED_ERROR);
        assert_eq!(pool.snapshot().queued_len, 0);

        // Closed cancel_tx returns cancellation channel closed error
        let g4_ticket = match pool
            .try_acquire_or_enqueue(ExternalCliQueuePriority::Background, None)
            .unwrap()
        {
            PoolAcquireStart::Queued(t) => t,
            _ => panic!("g4"),
        };
        let (closed_tx, mut closed_rx) = watch::channel(false);
        drop(closed_tx);
        let closed_err = g4_ticket
            .wait(&mut closed_rx, None, None, None)
            .await
            .err()
            .unwrap();
        assert!(
            closed_err.contains("cancellation channel closed"),
            "{closed_err}"
        );
        assert_eq!(pool.snapshot().queued_len, 0);

        pool.set_max_queue_size(8);
        assert_eq!(pool.snapshot().max_queue_size, 8);

        drop((g1, g2));
        assert_eq!(pool.snapshot().active_total, 0);
    }
}
