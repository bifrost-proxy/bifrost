//! Session queue manager for IM guide mode and queue mode.
//!
//! Two messaging modes when a session is busy:
//! - **Queue mode** (default for ordinary IM messages): FIFO queue, processed after current turn
//!   completes
//! - **Guide mode** (`/g <msg>` in IM or Guide selection in WebUI): mid-turn guidance for
//!   runtimes that support it

use dashmap::DashMap;
use serde::Serialize;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use crate::im_gateway::external_cli::ExternalCliFileInput;
use crate::im_gateway::types::{ImDocCommentContext, ImEvent};
use bifrost_agent::session::{GuideChannel, GuideMessageChannel};

/// IM reply and group-turn state that must follow a queued message.
///
/// This state is intentionally not serialized into progress cards. It only
/// exists while the in-memory queue owns the message.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueItemContext {
    pub event_id: String,
    pub message_id: Option<String>,
    pub user_id: Option<String>,
    pub user_name: Option<String>,
    pub group_turn_id: Option<String>,
    pub thread_id: Option<String>,
    pub root_id: Option<String>,
    /// Originating channel / reply-route metadata so queued items from a
    /// different IM surface (P2P vs group vs thread vs Feishu doc comment)
    /// always preserve their exact outbound target when dequeued.
    pub event_type: Option<String>,
    pub chat_id: Option<String>,
    pub chat_type: Option<String>,
    pub sender_type: Option<String>,
    pub parent_id: Option<String>,
    pub raw_type: Option<String>,
    pub doc_comment: Option<ImDocCommentContext>,
}

impl QueueItemContext {
    pub fn from_event(event: &ImEvent, group_turn_id: Option<String>) -> Self {
        Self {
            event_id: event.event_id.clone(),
            message_id: event.source.message_id.clone(),
            user_id: event.source.user_id.clone(),
            user_name: event.source.user_name.clone(),
            group_turn_id,
            thread_id: event
                .message
                .as_ref()
                .and_then(|message| message.thread_id.clone()),
            root_id: event
                .message
                .as_ref()
                .and_then(|message| message.root_id.clone()),
            event_type: Some(event.event_type.clone()),
            chat_id: event.source.chat_id.clone(),
            chat_type: event.source.chat_type.clone(),
            sender_type: event.source.sender_type.clone(),
            parent_id: event
                .message
                .as_ref()
                .and_then(|message| message.parent_id.clone()),
            raw_type: event
                .message
                .as_ref()
                .and_then(|message| message.raw_type.clone()),
            doc_comment: event
                .message
                .as_ref()
                .and_then(|message| message.doc_comment.clone()),
        }
    }
}

/// A queued message with a sequence number.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QueueItem {
    pub seq: u64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<bifrost_agent::ChatImageInput>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ExternalCliFileInput>,
    #[serde(skip)]
    pub context: Option<QueueItemContext>,
}

impl QueueItem {
    /// Queue status only needs ordering and reply context. Omitting attachment
    /// payloads prevents progress snapshots and API responses from cloning the
    /// retained Base64 data after every insertion.
    fn status_snapshot(&self) -> Self {
        Self {
            seq: self.seq,
            message: self.message.clone(),
            images: Vec::new(),
            files: Vec::new(),
            context: self.context.clone(),
        }
    }
}

/// Per-session queue state.
struct SessionQueue {
    /// Generation captured by the active turn that owns this queue. Session
    /// reset increments it so a finishing old turn cannot dequeue new work.
    generation: u64,
    /// Auto-incrementing sequence counter.
    next_seq: u64,
    /// FIFO queue of pending messages.
    items: VecDeque<QueueItem>,
    /// Base64 attachment bytes retained by this queue. This counts the actual
    /// in-memory string payload rather than decoded bytes.
    attachment_bytes: usize,
}

impl Default for SessionQueue {
    fn default() -> Self {
        Self {
            generation: 0,
            next_seq: 1,
            items: VecDeque::new(),
            attachment_bytes: 0,
        }
    }
}

/// Manages guide-mode injection channels and queue-mode FIFO queues per session.
pub struct SessionQueueManager {
    /// Guide message slots: all pending guide messages are kept and merged by
    /// the turn loop at the next guide checkpoint.
    guide_slots: DashMap<String, GuideChannel>,

    /// Guide messages that have been handed to an isolated worker process but
    /// are still part of the current active turn from the main process view.
    handed_off_guides: DashMap<String, VecDeque<String>>,

    /// Persisted group turn IDs accepted as live guides by the active external
    /// runner. They remain nonterminal until that runner reports its outcome.
    live_guide_turns: DashMap<String, VecDeque<String>>,

    /// Queue-mode FIFO: processed sequentially after each turn completes.
    queues: DashMap<String, SessionQueue>,

    /// Base64 attachment bytes retained by all queue-mode sessions. The
    /// per-session limit prevents one sender from monopolizing memory while
    /// this global limit bounds aggregate retention across many senders.
    queued_attachment_bytes: AtomicUsize,

    max_session_attachment_bytes: usize,
    max_global_attachment_bytes: usize,

    /// Companion events merged into the active turn. Completion ownership is
    /// retained until the runner task returns normally.
    pending_turn_events: DashMap<String, Vec<ImEvent>>,

    /// Feishu thread_id (`None` = main chat, `Some(tid)` = specific topic/thread)
    /// belonging to the currently executing turn for each session. Used to prevent
    /// live-steering a follow-up from a different thread into the wrong reply route.
    active_turn_thread_ids: DashMap<String, Option<String>>,

    /// Full originating reply-route key (e.g. `p2p:<chat>`, `group:<chat>`,
    /// `group:<chat>:thread:<tid>`, `doc:<type>:<token>:<comment>`) belonging to
    /// the currently executing turn for each session. Prevents live-steering a
    /// message from a different channel/source into an active Manager turn.
    active_turn_route_keys: DashMap<String, String>,
}

/// Maximum number of queued messages per session.
const MAX_QUEUE_SIZE: usize = 10;
/// Keep one busy sender from retaining multiple large Base64 payloads. A
/// single 30 MiB decoded attachment requires roughly 40 MiB when Base64
/// encoded, so 64 MiB still admits the normal generated-attachment ceiling.
const MAX_SESSION_QUEUE_ATTACHMENT_BYTES: usize = 64 * 1024 * 1024;
/// Bound aggregate queue attachment retention across all active sessions.
const MAX_GLOBAL_QUEUE_ATTACHMENT_BYTES: usize = 256 * 1024 * 1024;

impl SessionQueueManager {
    pub fn new() -> Self {
        Self {
            guide_slots: DashMap::new(),
            handed_off_guides: DashMap::new(),
            live_guide_turns: DashMap::new(),
            queues: DashMap::new(),
            queued_attachment_bytes: AtomicUsize::new(0),
            max_session_attachment_bytes: MAX_SESSION_QUEUE_ATTACHMENT_BYTES,
            max_global_attachment_bytes: MAX_GLOBAL_QUEUE_ATTACHMENT_BYTES,
            pending_turn_events: DashMap::new(),
            active_turn_thread_ids: DashMap::new(),
            active_turn_route_keys: DashMap::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_attachment_limits(
        max_session_attachment_bytes: usize,
        max_global_attachment_bytes: usize,
    ) -> Self {
        Self {
            max_session_attachment_bytes,
            max_global_attachment_bytes,
            ..Self::new()
        }
    }

    // ── Guide mode ───────────────────────────────────────────────────────

    /// Get or create the guide channel for a session.
    /// The returned channel is shared between the event loop
    /// (writer) and the turn loop (reader).
    pub fn get_or_create_guide_channel(&self, session_key: &str) -> GuideChannel {
        self.guide_slots
            .entry(session_key.to_string())
            .or_insert_with(|| Arc::new(GuideMessageChannel::new()))
            .clone()
    }

    /// Inject a guide message for a busy session.
    /// Returns the number of guide messages now waiting to enter the loop.
    pub fn inject_guide(&self, session_key: &str, msg: String) -> usize {
        let channel = self.get_or_create_guide_channel(session_key);
        channel.push_back(msg)
    }

    /// Get pending guide messages without modifying state.
    pub fn guide_status(&self, session_key: &str) -> Vec<String> {
        let mut guides = self
            .guide_slots
            .get(session_key)
            .map(|entry| entry.snapshot())
            .unwrap_or_default();
        if let Some(entry) = self.handed_off_guides.get(session_key) {
            for guide in entry.iter() {
                if !guides.iter().any(|existing| existing == guide) {
                    guides.push(guide.clone());
                }
            }
        }
        guides
    }

    /// Record guide messages handed to an isolated worker so status endpoints
    /// can keep reporting them until the active turn finishes.
    pub fn mark_guides_handed_to_worker(&self, session_key: &str, messages: &[String]) {
        let mut entry = self
            .handed_off_guides
            .entry(session_key.to_string())
            .or_default();
        let handed_off = entry.value_mut();
        for message in messages {
            if !message.trim().is_empty() && !handed_off.iter().any(|existing| existing == message)
            {
                handed_off.push_back(message.clone());
            }
        }
    }

    /// Reconcile the guides handed to a worker against the ones it reported as
    /// actually consumed. Returns the handed-off guides that were NOT consumed
    /// (the lost-race case: a guide reached the worker over the IPC pipe after
    /// the turn-end checkpoint already ran, so it was silently dropped). The
    /// handed-off record for this session is cleared regardless, since the turn
    /// has ended. Each consumed entry is matched at most once so duplicate guide
    /// texts are handled correctly.
    pub fn reconcile_handed_off_guides(
        &self,
        session_key: &str,
        consumed: &[String],
    ) -> Vec<String> {
        let Some((_, handed_off)) = self.handed_off_guides.remove(session_key) else {
            return Vec::new();
        };
        let mut remaining_consumed: Vec<&String> =
            consumed.iter().filter(|m| !m.trim().is_empty()).collect();
        let mut unconsumed = Vec::new();
        for guide in handed_off {
            if guide.trim().is_empty() {
                continue;
            }
            if let Some(pos) = remaining_consumed.iter().position(|c| **c == guide) {
                remaining_consumed.remove(pos);
            } else {
                unconsumed.push(guide);
            }
        }
        unconsumed
    }

    pub fn track_live_guide_turn(&self, session_key: &str, turn_id: String) {
        if turn_id.trim().is_empty() {
            return;
        }
        let mut entry = self
            .live_guide_turns
            .entry(session_key.to_string())
            .or_default();
        if !entry.iter().any(|existing| existing == &turn_id) {
            entry.push_back(turn_id);
        }
    }

    pub fn take_live_guide_turns(&self, session_key: &str) -> Vec<String> {
        self.live_guide_turns
            .remove(session_key)
            .map(|(_, turns)| turns.into_iter().collect())
            .unwrap_or_default()
    }

    // ── Queue mode ───────────────────────────────────────────────────────

    /// Push a message into the queue. Returns the current queue snapshot.
    /// Returns `Err` if the queue is full.
    pub fn push_queue(
        &self,
        session_key: &str,
        msg: String,
    ) -> Result<Vec<QueueItem>, &'static str> {
        self.push_queue_with_attachments(session_key, msg, Vec::new(), Vec::new())
    }

    /// Push a message and its image attachments into the queue.
    /// Returns the current queue snapshot. Returns `Err` if the queue is full.
    pub fn push_queue_with_images(
        &self,
        session_key: &str,
        msg: String,
        images: Vec<bifrost_agent::ChatImageInput>,
    ) -> Result<Vec<QueueItem>, &'static str> {
        self.push_queue_with_attachments(session_key, msg, images, Vec::new())
    }

    /// Push a message and its attachments into the queue.
    /// Returns the current queue snapshot. Returns `Err` if the queue is full.
    pub fn push_queue_with_attachments(
        &self,
        session_key: &str,
        msg: String,
        images: Vec<bifrost_agent::ChatImageInput>,
        files: Vec<ExternalCliFileInput>,
    ) -> Result<Vec<QueueItem>, &'static str> {
        self.push_queue_with_attachments_and_context(session_key, msg, images, files, None)
    }

    /// Push a message, image attachments, and the originating IM reply context.
    pub fn push_queue_with_images_and_context(
        &self,
        session_key: &str,
        msg: String,
        images: Vec<bifrost_agent::ChatImageInput>,
        context: Option<QueueItemContext>,
    ) -> Result<Vec<QueueItem>, &'static str> {
        self.push_queue_with_attachments_and_context(session_key, msg, images, Vec::new(), context)
    }

    /// Push a message, attachments, and the originating IM reply context.
    pub fn push_queue_with_attachments_and_context(
        &self,
        session_key: &str,
        msg: String,
        images: Vec<bifrost_agent::ChatImageInput>,
        files: Vec<ExternalCliFileInput>,
        context: Option<QueueItemContext>,
    ) -> Result<Vec<QueueItem>, &'static str> {
        let attachment_bytes =
            queue_attachment_bytes(&images, &files).ok_or("排队附件大小溢出，请缩小附件后重试")?;
        let mut entry = self.queues.entry(session_key.to_string()).or_default();
        let queue = entry.value_mut();

        if queue.items.len() >= MAX_QUEUE_SIZE {
            return Err("排队已满（最多 10 条），请等待当前消息处理完成");
        }
        if queue
            .attachment_bytes
            .checked_add(attachment_bytes)
            .is_none_or(|total| total > self.max_session_attachment_bytes)
        {
            return Err("排队附件过大（单会话最多保留 64 MiB），请等待当前消息处理完成");
        }
        if !self.reserve_global_attachment_bytes(attachment_bytes) {
            return Err("排队附件总量已达上限，请等待其他消息处理完成");
        }

        let seq = queue.next_seq;
        queue.next_seq += 1;
        queue.attachment_bytes += attachment_bytes;
        queue.items.push_back(QueueItem {
            seq,
            message: msg,
            images,
            files,
            context,
        });

        Ok(queue.items.iter().map(QueueItem::status_snapshot).collect())
    }

    /// Remove a queued message by sequence number.
    /// Returns `true` if found and removed.
    pub fn remove_queue(&self, session_key: &str, seq: u64) -> bool {
        self.remove_queue_item(session_key, seq).is_some()
    }

    /// Remove and return a queued message by sequence number.
    pub fn remove_queue_item(&self, session_key: &str, seq: u64) -> Option<QueueItem> {
        if let Some(mut entry) = self.queues.get_mut(session_key) {
            let queue = entry.value_mut();
            let position = queue.items.iter().position(|item| item.seq == seq)?;
            let item = queue.items.remove(position)?;
            let attachment_bytes = queue_item_attachment_bytes(&item);
            queue.attachment_bytes = queue.attachment_bytes.saturating_sub(attachment_bytes);
            self.release_global_attachment_bytes(attachment_bytes);
            return Some(item);
        }
        None
    }

    /// Pop the next queued message (FIFO).
    pub fn pop_queue(&self, session_key: &str) -> Option<String> {
        let generation = self.session_generation(session_key);
        self.pop_queue_at_generation(session_key, generation)
    }
    /// Return the generation retained while draining a continuation queue.
    pub fn session_generation(&self, session_key: &str) -> u64 {
        self.queues
            .entry(session_key.to_string())
            .or_default()
            .generation
    }

    /// Pop only when the queue still belongs to the captured turn generation.
    pub fn pop_queue_at_generation(&self, session_key: &str, generation: u64) -> Option<String> {
        self.pop_queue_item_at_generation(session_key, generation)
            .map(|item| item.message)
    }

    /// Pop the next queued message with attachments (FIFO).
    pub fn pop_queue_item(&self, session_key: &str) -> Option<QueueItem> {
        let generation = self.session_generation(session_key);
        self.pop_queue_item_at_generation(session_key, generation)
    }
    fn pop_queue_item_at_generation(
        &self,
        session_key: &str,
        generation: u64,
    ) -> Option<QueueItem> {
        if let Some(mut entry) = self.queues.get_mut(session_key) {
            let queue = entry.value_mut();
            if queue.generation != generation {
                return None;
            }
            let item = queue.items.pop_front()?;
            let attachment_bytes = queue_item_attachment_bytes(&item);
            queue.attachment_bytes = queue.attachment_bytes.saturating_sub(attachment_bytes);
            self.release_global_attachment_bytes(attachment_bytes);
            return Some(item);
        }
        None
    }

    /// Get the current queue status for a session.
    pub fn queue_status(&self, session_key: &str) -> Vec<QueueItem> {
        self.queues
            .get(session_key)
            .map(|entry| {
                entry
                    .value()
                    .items
                    .iter()
                    .map(QueueItem::status_snapshot)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Return whether a durable inbound event is still owned by an in-memory
    /// queue item. Such events must not be acknowledged until that item has
    /// actually run.
    pub fn contains_event(&self, event_id: &str) -> bool {
        !event_id.is_empty()
            && self.queues.iter().any(|entry| {
                entry.value().items.iter().any(|item| {
                    item.context
                        .as_ref()
                        .is_some_and(|context| context.event_id == event_id)
                })
            })
    }

    pub fn track_pending_turn_event(&self, session_key: &str, event: ImEvent) {
        let mut events = self
            .pending_turn_events
            .entry(session_key.to_string())
            .or_default();
        if !events.iter().any(|existing| {
            existing.provider_id == event.provider_id && existing.event_id == event.event_id
        }) {
            events.push(event);
        }
    }

    pub fn take_pending_turn_events(&self, session_key: &str) -> Vec<ImEvent> {
        self.pending_turn_events
            .remove(session_key)
            .map(|(_, events)| events)
            .unwrap_or_default()
    }

    pub fn set_active_turn_thread_id(&self, session_key: &str, thread_id: Option<&str>) {
        let normalized = thread_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToString::to_string);
        self.active_turn_thread_ids
            .insert(session_key.to_string(), normalized);
    }

    pub fn clear_active_turn_thread_id(&self, session_key: &str) {
        self.active_turn_thread_ids.remove(session_key);
        self.active_turn_route_keys.remove(session_key);
    }

    #[cfg(test)]
    pub fn active_turn_thread_id(&self, session_key: &str) -> Option<Option<String>> {
        self.active_turn_thread_ids
            .get(session_key)
            .map(|entry| entry.value().clone())
    }

    /// Returns `true` when `session_key` has an active turn whose Feishu
    /// `thread_id` differs from `incoming_thread_id` (e.g. main chat vs
    /// thread B, or thread A vs thread B).
    pub fn is_cross_thread_message(
        &self,
        session_key: &str,
        incoming_thread_id: Option<&str>,
    ) -> bool {
        let Some(active) = self.active_turn_thread_ids.get(session_key) else {
            return false;
        };
        let incoming = incoming_thread_id
            .map(str::trim)
            .filter(|value| !value.is_empty());
        active.value().as_deref() != incoming
    }

    pub fn set_active_turn_route_key(&self, session_key: &str, route_key: impl Into<String>) {
        let normalized = route_key.into();
        let trimmed = normalized.trim();
        if trimmed.is_empty() {
            self.active_turn_route_keys.remove(session_key);
        } else {
            self.active_turn_route_keys
                .insert(session_key.to_string(), trimmed.to_string());
        }
    }

    pub fn clear_active_turn_route_key(&self, session_key: &str) {
        self.active_turn_route_keys.remove(session_key);
    }

    #[cfg(test)]
    pub fn active_turn_route_key(&self, session_key: &str) -> Option<String> {
        self.active_turn_route_keys
            .get(session_key)
            .map(|entry| entry.value().clone())
    }

    /// Returns `true` when `session_key` has an active turn whose originating
    /// channel/reply route differs from `incoming_route_key` (e.g. P2P vs doc
    /// comment, P2P vs group, or doc comment A vs doc comment B).
    pub fn is_cross_route_message(&self, session_key: &str, incoming_route_key: &str) -> bool {
        let Some(active) = self.active_turn_route_keys.get(session_key) else {
            return false;
        };
        let incoming = incoming_route_key.trim();
        if incoming.is_empty() {
            return false;
        }
        active.value().as_str() != incoming
    }

    /// Clear user-visible guide and queue state for a session. Live group-turn
    /// tracking deliberately survives until the active runner reports its
    /// terminal outcome, including when an API request stops/deletes a session.
    pub fn clear_session(&self, session_key: &str) {
        self.guide_slots.remove(session_key);
        self.handed_off_guides.remove(session_key);
        self.active_turn_thread_ids.remove(session_key);
        let mut entry = self.queues.entry(session_key.to_string()).or_default();
        let queue = entry.value_mut();
        self.release_global_attachment_bytes(queue.attachment_bytes);
        queue.items.clear();
        queue.attachment_bytes = 0;
        queue.generation = queue.generation.wrapping_add(1);
        queue.next_seq = 1;
    }

    /// Drop every in-memory delivery artifact owned by a provider that is
    /// being deleted. Provider IDs are client-controlled and reusable, so
    /// retaining these queues would let a replacement account inherit work
    /// from the deleted event pipeline.
    pub fn clear_provider(&self, provider_id: &str) {
        let trimmed_provider_id = provider_id.trim();
        let manager_prefix = format!("{trimmed_provider_id}:");
        let direct_prefix = format!("direct:{trimmed_provider_id}:");
        let im_prefix = format!("im:{trimmed_provider_id}:");
        let belongs_to_provider = |session_key: &str| {
            session_key.starts_with(&manager_prefix)
                || session_key.starts_with(&direct_prefix)
                || session_key.starts_with(&im_prefix)
        };
        self.guide_slots
            .retain(|session_key, _| !belongs_to_provider(session_key));
        self.handed_off_guides
            .retain(|session_key, _| !belongs_to_provider(session_key));
        self.live_guide_turns
            .retain(|session_key, _| !belongs_to_provider(session_key));
        let queue_keys: Vec<String> = self
            .queues
            .iter()
            .filter(|entry| belongs_to_provider(entry.key()))
            .map(|entry| entry.key().clone())
            .collect();
        for session_key in queue_keys {
            self.clear_session(&session_key);
        }
        self.pending_turn_events
            .retain(|session_key, _| !belongs_to_provider(session_key));
        self.active_turn_thread_ids
            .retain(|session_key, _| !belongs_to_provider(session_key));
        self.active_turn_route_keys
            .retain(|session_key, _| !belongs_to_provider(session_key));
    }

    fn reserve_global_attachment_bytes(&self, bytes: usize) -> bool {
        if bytes == 0 {
            return true;
        }
        self.queued_attachment_bytes
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current
                    .checked_add(bytes)
                    .filter(|total| *total <= self.max_global_attachment_bytes)
            })
            .is_ok()
    }

    fn release_global_attachment_bytes(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let _ = self.queued_attachment_bytes.fetch_update(
            Ordering::AcqRel,
            Ordering::Acquire,
            |current| Some(current.saturating_sub(bytes)),
        );
    }
}

fn queue_attachment_bytes(
    images: &[bifrost_agent::ChatImageInput],
    files: &[ExternalCliFileInput],
) -> Option<usize> {
    images
        .iter()
        .map(|image| image.data.len())
        .chain(files.iter().map(|file| file.data.len()))
        .try_fold(0usize, usize::checked_add)
}

fn queue_item_attachment_bytes(item: &QueueItem) -> usize {
    queue_attachment_bytes(&item.images, &item.files)
        .expect("queued attachment bytes were validated before insertion")
}

impl Default for SessionQueueManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_guide_inject_appends() {
        let mgr = SessionQueueManager::new();
        let count = mgr.inject_guide("s1", "msg1".into());
        assert_eq!(count, 1);

        let count = mgr.inject_guide("s1", "msg2".into());
        assert_eq!(count, 2);

        // Consumer reads all pending guides in insertion order.
        let ch = mgr.get_or_create_guide_channel("s1");
        let taken: Vec<String> = ch.lock().unwrap().drain(..).collect();
        assert_eq!(taken, vec!["msg1".to_string(), "msg2".to_string()]);
    }

    #[test]
    fn test_guide_status_is_readonly() {
        let mgr = SessionQueueManager::new();
        mgr.inject_guide("s1", "msg1".into());
        mgr.inject_guide("s1", "msg2".into());

        let status1 = mgr.guide_status("s1");
        let status2 = mgr.guide_status("s1");
        assert_eq!(status1, vec!["msg1".to_string(), "msg2".to_string()]);
        assert_eq!(status2, status1);

        let ch = mgr.get_or_create_guide_channel("s1");
        let taken: Vec<String> = ch.lock().unwrap().drain(..).collect();
        assert_eq!(taken, vec!["msg1".to_string(), "msg2".to_string()]);
    }

    #[test]
    fn test_guide_status_includes_worker_handoff_snapshot() {
        let mgr = SessionQueueManager::new();
        mgr.inject_guide("s1", "guide before handoff".into());
        let ch = mgr.get_or_create_guide_channel("s1");
        let handed_off: Vec<String> = ch.lock().unwrap().drain(..).collect();

        mgr.mark_guides_handed_to_worker("s1", &handed_off);

        assert_eq!(
            mgr.guide_status("s1"),
            vec!["guide before handoff".to_string()]
        );
        mgr.clear_session("s1");
        assert!(mgr.guide_status("s1").is_empty());
    }

    #[test]
    fn test_reconcile_handed_off_guides_returns_unconsumed() {
        let mgr = SessionQueueManager::new();
        // Two guides handed to the worker.
        mgr.mark_guides_handed_to_worker("s1", &["consumed".into(), "lost".into()]);
        // Worker reports it only consumed the first one (the second lost the
        // IPC race against the turn-end checkpoint).
        let unconsumed = mgr.reconcile_handed_off_guides("s1", &["consumed".into()]);
        assert_eq!(unconsumed, vec!["lost".to_string()]);
        // Handoff record is cleared after reconciliation regardless.
        assert!(mgr.guide_status("s1").is_empty());
    }

    #[test]
    fn test_reconcile_handed_off_guides_all_consumed() {
        let mgr = SessionQueueManager::new();
        mgr.mark_guides_handed_to_worker("s1", &["a".into(), "b".into()]);
        let unconsumed = mgr.reconcile_handed_off_guides("s1", &["a".into(), "b".into()]);
        assert!(unconsumed.is_empty());
        assert!(mgr.guide_status("s1").is_empty());
    }

    #[test]
    fn test_reconcile_handed_off_guides_none_handed() {
        let mgr = SessionQueueManager::new();
        let unconsumed = mgr.reconcile_handed_off_guides("s1", &["x".into()]);
        assert!(unconsumed.is_empty());
    }

    #[test]
    fn live_guide_turns_are_deduplicated_and_drained_per_session() {
        let mgr = SessionQueueManager::new();
        mgr.track_live_guide_turn("s1", "turn-1".into());
        mgr.track_live_guide_turn("s1", "turn-1".into());
        mgr.track_live_guide_turn("s1", "turn-2".into());
        mgr.track_live_guide_turn("s2", "turn-other".into());

        assert_eq!(mgr.take_live_guide_turns("s1"), vec!["turn-1", "turn-2"]);
        assert!(mgr.take_live_guide_turns("s1").is_empty());
        mgr.clear_session("s2");
        assert_eq!(mgr.take_live_guide_turns("s2"), vec!["turn-other"]);
    }

    #[test]
    fn test_queue_push_pop() {
        let mgr = SessionQueueManager::new();
        let items = mgr.push_queue("s1", "a".into()).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].seq, 1);

        let items = mgr.push_queue("s1", "b".into()).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].seq, 2);

        assert_eq!(mgr.pop_queue("s1").as_deref(), Some("a"));
        assert_eq!(mgr.pop_queue("s1").as_deref(), Some("b"));
        assert!(mgr.pop_queue("s1").is_none());
    }

    #[test]
    fn clear_generation_fences_old_turn_from_new_queue() {
        let mgr = SessionQueueManager::new();
        let old_generation = mgr.session_generation("reset-race");
        mgr.push_queue("reset-race", "old queued message".into())
            .unwrap();

        mgr.clear_session("reset-race");
        let new_generation = mgr.session_generation("reset-race");
        assert_ne!(old_generation, new_generation);
        mgr.push_queue("reset-race", "new queued message".into())
            .unwrap();

        assert!(mgr
            .pop_queue_at_generation("reset-race", old_generation)
            .is_none());
        assert_eq!(
            mgr.pop_queue_at_generation("reset-race", new_generation)
                .as_deref(),
            Some("new queued message")
        );
    }

    #[test]
    fn test_queue_preserves_image_attachments() {
        let mgr = SessionQueueManager::new();
        mgr.push_queue_with_images(
            "s1",
            "look at this".into(),
            vec![bifrost_agent::ChatImageInput {
                mime_type: "image/png".to_string(),
                data: "aGVsbG8=".to_string(),
            }],
        )
        .unwrap();

        let item = mgr.pop_queue_item("s1").expect("queued item");
        assert_eq!(item.message, "look at this");
        assert_eq!(item.images.len(), 1);
        assert_eq!(item.images[0].mime_type, "image/png");
        assert_eq!(item.images[0].data, "aGVsbG8=");
    }

    #[test]
    fn test_queue_preserves_file_attachments() {
        let mgr = SessionQueueManager::new();
        mgr.push_queue_with_attachments(
            "s1",
            "read this file".into(),
            Vec::new(),
            vec![ExternalCliFileInput {
                mime_type: "text/markdown".to_string(),
                data: "IyBSZXBvcnQ=".to_string(),
                name: Some("report.md".to_string()),
            }],
        )
        .unwrap();

        let item = mgr.pop_queue_item("s1").expect("queued item");
        assert_eq!(item.message, "read this file");
        assert!(item.images.is_empty());
        assert_eq!(item.files.len(), 1);
        assert_eq!(item.files[0].mime_type, "text/markdown");
        assert_eq!(item.files[0].data, "IyBSZXBvcnQ=");
        assert_eq!(item.files[0].name.as_deref(), Some("report.md"));
    }

    #[test]
    fn queue_attachment_budgets_bound_retention_and_release_on_removal() {
        let mgr = SessionQueueManager::with_attachment_limits(8, 12);
        mgr.push_queue_with_images(
            "provider-a:user",
            "first".into(),
            vec![bifrost_agent::ChatImageInput {
                mime_type: "image/png".to_string(),
                data: "12345678".to_string(),
            }],
        )
        .unwrap();

        let status = mgr.queue_status("provider-a:user");
        assert_eq!(status.len(), 1);
        assert!(status[0].images.is_empty());
        assert!(status[0].files.is_empty());
        assert_eq!(mgr.queued_attachment_bytes.load(Ordering::Acquire), 8);

        let session_overflow = mgr.push_queue_with_attachments(
            "provider-a:user",
            "too much for one sender".into(),
            Vec::new(),
            vec![ExternalCliFileInput {
                mime_type: "text/plain".to_string(),
                data: "x".to_string(),
                name: None,
            }],
        );
        assert!(session_overflow.is_err());

        let global_overflow = mgr.push_queue_with_attachments(
            "provider-b:user",
            "too much globally".into(),
            Vec::new(),
            vec![ExternalCliFileInput {
                mime_type: "text/plain".to_string(),
                data: "12345".to_string(),
                name: None,
            }],
        );
        assert!(global_overflow.is_err());

        let removed = mgr
            .remove_queue_item("provider-a:user", 1)
            .expect("remove retained image");
        assert_eq!(removed.images[0].data, "12345678");
        assert_eq!(mgr.queued_attachment_bytes.load(Ordering::Acquire), 0);

        mgr.push_queue_with_attachments(
            "provider-b:user",
            "fits after release".into(),
            Vec::new(),
            vec![ExternalCliFileInput {
                mime_type: "text/plain".to_string(),
                data: "12345".to_string(),
                name: None,
            }],
        )
        .unwrap();
        assert_eq!(mgr.queued_attachment_bytes.load(Ordering::Acquire), 5);
        mgr.clear_provider("provider-b");
        assert_eq!(mgr.queued_attachment_bytes.load(Ordering::Acquire), 0);

        mgr.push_queue_with_attachments(
            "provider-c:user",
            "clear one session".into(),
            Vec::new(),
            vec![ExternalCliFileInput {
                mime_type: "text/plain".to_string(),
                data: "12345".to_string(),
                name: None,
            }],
        )
        .unwrap();
        mgr.clear_session("provider-c:user");
        assert_eq!(mgr.queued_attachment_bytes.load(Ordering::Acquire), 0);
    }

    #[test]
    fn durable_event_ownership_follows_queue_and_active_turn() {
        let mgr = SessionQueueManager::new();
        mgr.push_queue_with_attachments_and_context(
            "s1",
            "queued".into(),
            Vec::new(),
            Vec::new(),
            Some(QueueItemContext {
                event_id: "queued-event".into(),
                ..Default::default()
            }),
        )
        .unwrap();
        assert!(mgr.contains_event("queued-event"));
        assert!(!mgr.contains_event(""));
        mgr.pop_queue_item("s1").unwrap();
        assert!(!mgr.contains_event("queued-event"));

        let pending = ImEvent {
            event_id: "companion-event".into(),
            provider_id: "weixin-main".into(),
            provider_type: crate::im_gateway::types::ImProviderType::Weixin,
            event_type: "message.receive".into(),
            source: crate::im_gateway::types::ImEventSource::default(),
            message: None,
            received_at: 1,
            raw_digest: None,
        };
        mgr.track_pending_turn_event("s1", pending.clone());
        mgr.track_pending_turn_event("s1", pending);
        let pending = mgr.take_pending_turn_events("s1");
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event_id, "companion-event");
        assert!(mgr.take_pending_turn_events("s1").is_empty());
    }

    #[test]
    fn test_queue_remove() {
        let mgr = SessionQueueManager::new();
        mgr.push_queue("s1", "a".into()).unwrap();
        mgr.push_queue("s1", "b".into()).unwrap();
        mgr.push_queue("s1", "c".into()).unwrap();

        assert!(mgr.remove_queue("s1", 2));
        let status = mgr.queue_status("s1");
        assert_eq!(status.len(), 2);
        assert_eq!(status[0].message, "a");
        assert_eq!(status[1].message, "c");
    }

    #[test]
    fn test_queue_max_size() {
        let mgr = SessionQueueManager::new();
        for i in 0..MAX_QUEUE_SIZE {
            mgr.push_queue("s1", format!("msg{i}")).unwrap();
        }
        assert!(mgr.push_queue("s1", "overflow".into()).is_err());
    }

    #[test]
    fn test_clear_session() {
        let mgr = SessionQueueManager::new();
        mgr.inject_guide("s1", "guide".into());
        mgr.push_queue("s1", "queued".into()).unwrap();
        mgr.clear_session("s1");

        let ch = mgr.get_or_create_guide_channel("s1");
        assert!(ch.lock().unwrap().is_empty());
        assert!(mgr.queue_status("s1").is_empty());
    }

    #[test]
    fn queue_generation_fences_old_turn_and_wrappers_pop_current_items() {
        let mgr = SessionQueueManager::new();
        let initial_generation = mgr.session_generation("s1");
        mgr.push_queue("s1", "old".into()).unwrap();
        assert_eq!(
            mgr.pop_queue_at_generation("s1", initial_generation)
                .as_deref(),
            Some("old")
        );

        mgr.push_queue("s1", "must-be-cleared".into()).unwrap();
        mgr.clear_session("s1");
        let reset_generation = mgr.session_generation("s1");
        assert_ne!(reset_generation, initial_generation);
        mgr.push_queue("s1", "new".into()).unwrap();
        assert!(mgr
            .pop_queue_at_generation("s1", initial_generation)
            .is_none());
        assert_eq!(mgr.pop_queue("s1").as_deref(), Some("new"));

        mgr.push_queue("s1", "item".into()).unwrap();
        assert_eq!(mgr.pop_queue_item("s1").unwrap().message, "item");
        assert!(mgr.pop_queue_item("missing").is_none());
    }

    #[test]
    fn clear_provider_preserves_other_provider_sessions() {
        let manager = SessionQueueManager::new();
        manager
            .push_queue("provider-a:user", "direct".to_string())
            .unwrap();
        manager
            .push_queue("im:provider-a:group:chat", "group".to_string())
            .unwrap();
        manager
            .push_queue("provider-b:user", "retained".to_string())
            .unwrap();

        manager.clear_provider("provider-a");

        assert!(manager.queue_status("provider-a:user").is_empty());
        assert!(manager.queue_status("im:provider-a:group:chat").is_empty());
        assert_eq!(manager.queue_status("provider-b:user").len(), 1);
    }

    /// Test the guide channel shared between producer (IM event loop) and
    /// consumer (turn loop). This simulates the real flow:
    /// 1. Event loop injects a guide message
    /// 2. Turn loop polls and consumes it
    /// 3. Channel is empty after consumption
    #[test]
    fn test_guide_channel_producer_consumer_flow() {
        let mgr = Arc::new(SessionQueueManager::new());

        // Simulate the turn loop getting its channel reference
        let channel = mgr.get_or_create_guide_channel("session_1");

        // Nothing initially
        assert!(channel.lock().unwrap().is_empty());

        // Simulate event loop injecting a guide message
        mgr.inject_guide("session_1", "请继续分析日志".into());

        // Turn loop polls: should see the message
        let msg: Vec<String> = channel.lock().unwrap().drain(..).collect();
        assert_eq!(msg, vec!["请继续分析日志".to_string()]);

        // After drain(), channel is empty again
        assert!(channel.lock().unwrap().is_empty());
    }

    /// Test that guide overwrite + queue coexist for the same session.
    /// This simulates: user sends guide, then /q, then another guide.
    #[test]
    fn test_guide_and_queue_coexistence() {
        let mgr = SessionQueueManager::new();

        // Guide inject
        mgr.inject_guide("s1", "guide1".into());

        // Queue push
        mgr.push_queue("s1", "queued1".into()).unwrap();
        mgr.push_queue("s1", "queued2".into()).unwrap();

        // Guide append
        mgr.inject_guide("s1", "guide2".into());

        // Verify guides keep insertion order
        let ch = mgr.get_or_create_guide_channel("s1");
        let guides: Vec<String> = ch.lock().unwrap().drain(..).collect();
        assert_eq!(guides, vec!["guide1".to_string(), "guide2".to_string()]);

        // Verify queue is independent
        assert_eq!(mgr.pop_queue("s1").as_deref(), Some("queued1"));
        assert_eq!(mgr.pop_queue("s1").as_deref(), Some("queued2"));
        assert!(mgr.pop_queue("s1").is_none());
    }

    /// Test queue_status returns correct snapshot without modifying state.
    #[test]
    fn test_queue_status_is_readonly() {
        let mgr = SessionQueueManager::new();
        mgr.push_queue("s1", "a".into()).unwrap();
        mgr.push_queue("s1", "b".into()).unwrap();

        // Call status multiple times — should be consistent
        let status1 = mgr.queue_status("s1");
        let status2 = mgr.queue_status("s1");
        assert_eq!(status1.len(), 2);
        assert_eq!(status2.len(), 2);
        assert_eq!(status1[0].message, "a");
        assert_eq!(status1[1].message, "b");

        // Pop should still return both
        assert_eq!(mgr.pop_queue("s1").as_deref(), Some("a"));
        assert_eq!(mgr.pop_queue("s1").as_deref(), Some("b"));
    }

    /// Test session isolation: operations on one session don't affect another.
    #[test]
    fn test_session_isolation() {
        let mgr = SessionQueueManager::new();

        mgr.inject_guide("s1", "guide-s1".into());
        mgr.inject_guide("s2", "guide-s2".into());
        mgr.push_queue("s1", "q-s1".into()).unwrap();
        mgr.push_queue("s2", "q-s2-a".into()).unwrap();
        mgr.push_queue("s2", "q-s2-b".into()).unwrap();

        // Clear s1 only
        mgr.clear_session("s1");

        // s1 is empty
        let ch1 = mgr.get_or_create_guide_channel("s1");
        assert!(ch1.lock().unwrap().is_empty());
        assert!(mgr.queue_status("s1").is_empty());

        // s2 is untouched
        let ch2 = mgr.get_or_create_guide_channel("s2");
        let guides: Vec<String> = ch2.lock().unwrap().drain(..).collect();
        assert_eq!(guides, vec!["guide-s2".to_string()]);
        assert_eq!(mgr.queue_status("s2").len(), 2);
    }

    /// Test remove with non-existent seq returns false.
    #[test]
    fn test_remove_nonexistent_seq() {
        let mgr = SessionQueueManager::new();
        mgr.push_queue("s1", "a".into()).unwrap();

        assert!(!mgr.remove_queue("s1", 999));
        assert!(!mgr.remove_queue("nonexistent_session", 1));
    }

    #[test]
    fn queued_item_preserves_and_returns_im_context() {
        let mgr = SessionQueueManager::new();
        let context = QueueItemContext {
            event_id: "event-2".to_string(),
            message_id: Some("message-2".to_string()),
            user_id: Some("user-2".to_string()),
            user_name: Some("Bob".to_string()),
            group_turn_id: Some("turn-2".to_string()),
            thread_id: Some("omt_q_1".to_string()),
            root_id: Some("message-1".to_string()),
            ..Default::default()
        };
        mgr.push_queue_with_images_and_context(
            "s1",
            "second".to_string(),
            Vec::new(),
            Some(context.clone()),
        )
        .unwrap();

        let queued = mgr.queue_status("s1");
        assert_eq!(queued[0].context.as_ref(), Some(&context));
        let removed = mgr.remove_queue_item("s1", queued[0].seq).unwrap();
        assert_eq!(removed.context, Some(context));
        assert!(mgr.queue_status("s1").is_empty());
    }

    /// Test fix for guide message loss at turn end:
    /// When a guide message is injected just as the agent turn is finishing
    /// (model returns finish_reason=stop with no tool calls), the guide_channel
    /// was never consumed because the consumption checkpoint only runs after
    /// tool calls. This test verifies the drain-before-clear pattern.
    #[test]
    fn test_guide_drain_before_clear_prevents_loss() {
        let mgr = SessionQueueManager::new();

        // Simulate: turn loop gets channel reference at start
        let channel = mgr.get_or_create_guide_channel("s1");

        // Simulate: user sends a guide message just as turn is finishing
        mgr.inject_guide("s1", "请帮我分析这个问题".into());

        // ── The fix: drain guide_channel BEFORE checking queue/clear ──
        // The external runner event loop drains this queue after each turn completes.
        let unconsumed: Vec<String> = channel.lock().unwrap().drain(..).collect();
        assert_eq!(unconsumed, vec!["请帮我分析这个问题".to_string()]);

        // If we had called clear_session without draining first, the message
        // would have been lost (the old bug).
        // After draining, clear_session is safe:
        assert!(channel.lock().unwrap().is_empty());
        mgr.clear_session("s1");
    }

    /// Test that the drain-then-queue priority works correctly:
    /// Guide messages take priority over queued messages.
    #[test]
    fn test_guide_priority_over_queue_at_turn_end() {
        let mgr = SessionQueueManager::new();
        let channel = mgr.get_or_create_guide_channel("s1");

        // Both guide and queue are pending at turn end
        mgr.inject_guide("s1", "guide_msg".into());
        mgr.push_queue("s1", "queued_msg".into()).unwrap();

        // Fix logic: first drain guide, then check queue
        let guide: Vec<String> = channel.lock().unwrap().drain(..).collect();
        assert_eq!(guide, vec!["guide_msg".to_string()]);

        // Queue remains for the next iteration
        assert_eq!(mgr.pop_queue("s1").as_deref(), Some("queued_msg"));
        assert!(mgr.pop_queue("s1").is_none());
    }

    /// Test concurrent access from multiple threads.
    #[test]
    fn test_concurrent_access() {
        let mgr = Arc::new(SessionQueueManager::new());
        let channel = mgr.get_or_create_guide_channel("s1");

        // Spawn writer thread (simulates event loop)
        let mgr_writer = mgr.clone();
        let writer = std::thread::spawn(move || {
            for i in 0..100 {
                mgr_writer.inject_guide("s1", format!("guide_{i}"));
                mgr_writer.push_queue("s1", format!("queue_{i}")).ok();
            }
        });

        // Spawn reader thread (simulates turn loop)
        let channel_reader = channel.clone();
        let reader = std::thread::spawn(move || {
            let mut guide_count = 0;
            for _ in 0..200 {
                guide_count += channel_reader.lock().unwrap().drain(..).count();
                std::thread::sleep(std::time::Duration::from_micros(50));
            }
            guide_count
        });

        writer.join().unwrap();
        let guide_reads = reader.join().unwrap();

        // At least some guides should have been read
        assert!(guide_reads > 0, "expected some guide reads, got 0");

        // Queue should have some items (up to MAX_QUEUE_SIZE)
        let remaining = mgr.queue_status("s1");
        assert!(remaining.len() <= MAX_QUEUE_SIZE);
    }

    #[test]
    fn active_turn_thread_tracking_isolates_cross_thread_and_clears_cleanly() {
        let mgr = SessionQueueManager::new();
        let sk = "feishu-main:user-1";

        // No active turn recorded -> never cross-thread.
        assert_eq!(mgr.active_turn_thread_id(sk), None);
        assert!(!mgr.is_cross_thread_message(sk, None));
        assert!(!mgr.is_cross_thread_message(sk, Some("omt_B")));

        // Active turn in main chat (None).
        mgr.set_active_turn_thread_id(sk, None);
        assert_eq!(mgr.active_turn_thread_id(sk), Some(None));
        assert!(!mgr.is_cross_thread_message(sk, None));
        assert!(!mgr.is_cross_thread_message(sk, Some("   ")));
        assert!(mgr.is_cross_thread_message(sk, Some("omt_B")));

        // Active turn in thread A (Some("omt_A")).
        mgr.set_active_turn_thread_id(sk, Some(" omt_A "));
        assert_eq!(
            mgr.active_turn_thread_id(sk),
            Some(Some("omt_A".to_string()))
        );
        assert!(!mgr.is_cross_thread_message(sk, Some("omt_A")));
        assert!(mgr.is_cross_thread_message(sk, Some("omt_B")));
        assert!(mgr.is_cross_thread_message(sk, None));

        // clear_session and clear_provider remove tracked active thread IDs.
        mgr.clear_session(sk);
        assert_eq!(mgr.active_turn_thread_id(sk), None);
        assert!(!mgr.is_cross_thread_message(sk, Some("omt_B")));

        mgr.set_active_turn_thread_id(sk, Some("omt_A"));
        mgr.clear_provider("feishu-main");
        assert_eq!(mgr.active_turn_thread_id(sk), None);

        mgr.set_active_turn_thread_id(sk, Some("omt_A"));
        mgr.clear_active_turn_thread_id(sk);
        assert_eq!(mgr.active_turn_thread_id(sk), None);
    }

    #[test]
    fn active_turn_route_tracking_isolates_cross_channel_messages_and_clears_all_namespaces() {
        let mgr = SessionQueueManager::new();
        let sk = "feishu-main:ou_owner";

        assert_eq!(mgr.active_turn_route_key(sk), None);
        assert!(!mgr.is_cross_route_message(sk, "p2p:oc_p2p"));

        mgr.set_active_turn_route_key(sk, "p2p:oc_p2p");
        assert_eq!(mgr.active_turn_route_key(sk).as_deref(), Some("p2p:oc_p2p"));
        assert!(!mgr.is_cross_route_message(sk, "p2p:oc_p2p"));
        assert!(mgr.is_cross_route_message(sk, "doc:docx:tok1:cmt1"));
        assert!(mgr.is_cross_route_message(sk, "group:oc_grp"));
        assert!(!mgr.is_cross_route_message(sk, "   "));

        mgr.set_active_turn_route_key(sk, "doc:docx:tok1:cmt1");
        assert!(!mgr.is_cross_route_message(sk, "doc:docx:tok1:cmt1"));
        assert!(mgr.is_cross_route_message(sk, "doc:docx:tok1:cmt2"));
        assert!(mgr.is_cross_route_message(sk, "p2p:oc_p2p"));

        mgr.clear_active_turn_route_key(sk);
        assert_eq!(mgr.active_turn_route_key(sk), None);

        // clear_provider must also clear `im:{pid}:doc:...` and `direct:{pid}:...` namespaces
        mgr.push_queue("feishu-a:ou_owner", "mgr".into()).unwrap();
        mgr.push_queue("direct:feishu-a:ou_owner", "direct".into())
            .unwrap();
        mgr.push_queue("im:feishu-a:doc:docx:tok:cmt", "doc".into())
            .unwrap();
        mgr.push_queue("feishu-b:ou_owner", "keep".into()).unwrap();
        mgr.set_active_turn_route_key("feishu-a:ou_owner", "p2p:oc_a");
        mgr.set_active_turn_route_key("feishu-b:ou_owner", "p2p:oc_b");

        mgr.clear_provider("feishu-a");
        assert!(mgr.queue_status("feishu-a:ou_owner").is_empty());
        assert!(mgr.queue_status("direct:feishu-a:ou_owner").is_empty());
        assert!(mgr.queue_status("im:feishu-a:doc:docx:tok:cmt").is_empty());
        assert_eq!(mgr.active_turn_route_key("feishu-a:ou_owner"), None);
        assert_eq!(mgr.queue_status("feishu-b:ou_owner").len(), 1);
        assert_eq!(
            mgr.active_turn_route_key("feishu-b:ou_owner").as_deref(),
            Some("p2p:oc_b")
        );
    }

    #[test]
    fn queue_item_context_from_event_preserves_doc_comment_and_channel_route_fields() {
        let doc_event = ImEvent {
            event_id: "ev_doc_ctx".to_string(),
            provider_id: "feishu-main".to_string(),
            provider_type: crate::im_gateway::types::ImProviderType::Feishu,
            event_type: "doc.comment.notice".to_string(),
            source: crate::im_gateway::types::ImEventSource {
                chat_id: Some("doc:docx:tok_a:cmt_1".to_string()),
                chat_type: Some("doc_comment".to_string()),
                user_id: Some("ou_owner".to_string()),
                user_name: Some("Owner".to_string()),
                sender_type: Some("user".to_string()),
                message_id: Some("rep_1".to_string()),
            },
            message: Some(crate::im_gateway::types::ImEventMessage {
                text: "check doc".to_string(),
                raw_type: Some("doc_comment".to_string()),
                doc_comment: Some(ImDocCommentContext {
                    file_token: "tok_a".to_string(),
                    file_type: "docx".to_string(),
                    comment_id: "cmt_1".to_string(),
                    reply_id: Some("rep_1".to_string()),
                    is_mentioned: true,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            received_at: 100,
            raw_digest: None,
        };
        let ctx = QueueItemContext::from_event(&doc_event, None);
        assert_eq!(ctx.event_type.as_deref(), Some("doc.comment.notice"));
        assert_eq!(ctx.chat_id.as_deref(), Some("doc:docx:tok_a:cmt_1"));
        assert_eq!(ctx.chat_type.as_deref(), Some("doc_comment"));
        assert_eq!(ctx.sender_type.as_deref(), Some("user"));
        assert_eq!(ctx.raw_type.as_deref(), Some("doc_comment"));
        assert_eq!(
            ctx.doc_comment.as_ref().map(|d| d.comment_id.as_str()),
            Some("cmt_1")
        );
    }
}
