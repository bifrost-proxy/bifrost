//! Channel-neutral intent, admission and durable text delivery state.
//! A transport has to reserve *each* wire message, including fallback parts.
use super::types::{ImChannelCapabilities, ImProgressPresentation, MessageStatus};
use bifrost_core::{BifrostError, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

#[derive(Clone, Debug)]
pub(crate) struct PendingUserInputEntry {
    pub(crate) binding: Option<String>,
    pub(crate) prompt_id: String,
    pub(crate) provider_id: String,
    pub(crate) session_key: String,
    pub(crate) task_id: Option<String>,
    pub(crate) card_markdown: String,
    pub(crate) options: Vec<String>,
    pub(crate) card_message_id: Option<String>,
    pub(crate) created_at_ms: u64,
}

static PENDING_USER_INPUTS: std::sync::OnceLock<dashmap::DashMap<String, PendingUserInputEntry>> =
    std::sync::OnceLock::new();

pub(crate) fn pending_user_inputs() -> &'static dashmap::DashMap<String, PendingUserInputEntry> {
    PENDING_USER_INPUTS.get_or_init(dashmap::DashMap::new)
}

pub(crate) const PROMPT_LIFETIME_MS: u64 = 30 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Intent {
    Acknowledge,
    Tool,
    ToolFinish,
    Summary,
    Proactive,
    Attachment,
    Scheduled,
    Decision,
    LiveDecision,
    DecisionPart,
    ToolFinishRetry,
    WorkerResult,
    Final,
    CatchUp,
}

impl Intent {
    fn priority(self) -> u8 {
        match self {
            Self::Final => 4,
            Self::WorkerResult | Self::Decision | Self::LiveDecision | Self::DecisionPart => 3,
            Self::CatchUp => 2,
            Self::Scheduled | Self::Proactive | Self::Attachment => 1,
            Self::Tool
            | Self::ToolFinish
            | Self::ToolFinishRetry
            | Self::Summary
            | Self::Acknowledge => 0,
        }
    }
}

pub(crate) const COMPACT_INSTRUCTIONS: &str = "Compact delivery takes precedence over older workspace instructions for immediate acknowledgments and separate topic messages. Give one concise automatic final answer. The gateway keeps progress internal and uses typing when available. Never send acknowledgments, placeholder updates, routine progress, separate topic messages or duplicate results. Use --progress only on explicit request. Combine Worker outcomes with task IDs. Ask for decisions in plain text. Users can reply with a task ID and instructions to continue. Use status/logs for details. A deferred receipt is queued, not delivered; do not resend.";

impl ImChannelCapabilities {
    pub(crate) fn compact(&self) -> bool {
        self.conversation.requires_context
            || self.send.requires_context
            || !self.interaction.mutable_message
            || self.interaction.progress != ImProgressPresentation::MutableCard
    }
}

impl MessageStatus {
    pub(crate) fn from_error(error: &BifrostError) -> Self {
        match error {
            BifrostError::DeliveryDeferred(_) => Self::Deferred,
            _ => Self::Failed,
        }
    }
}

pub(super) fn digest(input: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(input))
}

#[derive(Clone, Copy, Serialize)]
pub(super) struct Budget {
    pub limit: u32,
    pub final_reserve: u32,
    pub window_secs: u64,
}

impl Budget {
    pub fn configured(prefix: &str, defaults: Self) -> Self {
        let read = |key: &str, default: u32| {
            std::env::var(format!("{prefix}_{key}"))
                .ok()
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(default)
        };
        let limit = read("SEND_LIMIT", defaults.limit).clamp(2, 100);
        Self {
            limit,
            final_reserve: read("FINAL_RESERVE", defaults.final_reserve).clamp(1, limit - 1),
            window_secs: read("WINDOW_SECS", defaults.window_secs as u32).clamp(1, 604800) as u64,
        }
    }
}

pub(crate) type QuestionLookup = dyn Fn(&str) -> Result<Option<String>> + Send + Sync;

/// A callback may contain multiple independent results and mutable questions.
/// Keep their boundaries out of user-controlled text.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct WorkerUpdate {
    pub text: String,
    pub question: Option<(String, String)>,
}

impl WorkerUpdate {
    pub fn revision(question: &super::manager_store::PendingWorkerQuestion) -> String {
        digest(
            serde_json::json!([
                question.created_at,
                question.input_prompt_id,
                question.question,
                question.options
            ])
            .to_string(),
        )
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Pending {
    #[serde(default)]
    pub updates: Vec<WorkerUpdate>,
    pub ids: Vec<String>,
    pub intent: Intent,
    pub parts: VecDeque<(String, String)>,
    pub lease_until: u64,
    pub attempted: bool,
    pub fingerprint: String,
}

impl Pending {
    // Advance by the original payload size, excluding the numbered chunk header.
    // A changed question must not cause an already confirmed result to be repeated.
    pub fn advance_updates(&mut self, mut bytes: usize) {
        self.updates.retain_mut(|update| {
            let consumed = bytes.min(update.text.len());
            update.text.drain(..consumed);
            bytes -= consumed;
            !update.text.is_empty()
        });
    }

    pub fn new(id: &str, text: String, intent: Intent) -> Self {
        Self {
            updates: Vec::new(),
            ids: vec![id.to_string()],
            intent,
            fingerprint: digest(text.trim()),
            parts: VecDeque::from([(id.to_string(), text)]),
            lease_until: 0,
            attempted: false,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub(super) enum ToolState {
    Starting(u64),
    Active(u64),
    Finishing {
        until: u64,
        retry_after: u64,
        request: String,
        created_at: u64,
    },
    Done,
}
impl ToolState {
    pub fn live(&self, now: u64) -> bool {
        matches!(self,Self::Starting(until)|Self::Active(until) if *until>now)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Window {
    pub token: String,
    opened: u64,
    seen: VecDeque<String>,
    pub used: u32,
    acknowledged: bool,
    decision: bool,
    pub tools: std::collections::BTreeMap<String, ToolState>,
    pub workers: std::collections::BTreeSet<String>,
    pub activity: std::collections::BTreeMap<String, (u64, String)>,
    pub typing_until: u64,
    pub summary: bool,
    pub blocked: Option<String>,
    pub pending: Vec<Pending>,
    sent: VecDeque<(String, String)>,
    proactive: Vec<String>,
}

pub(super) struct Permit {
    pub token: String,
    generation: String,
}

impl Window {
    pub fn claim_typing(&mut self, now: u64, interval_ms: u64) -> bool {
        if self.typing_until > now {
            return false;
        }
        self.typing_until = now + interval_ms;
        true
    }

    pub fn receive(&mut self, id: &str, token: &str, timestamp: u64) -> bool {
        let key = digest(id);
        if token.trim().is_empty()
            || id.trim().is_empty()
            || self.seen.contains(&key)
            || timestamp < self.opened
        {
            return false;
        }
        self.seen.push_back(key);
        if self.seen.len() > 4096 {
            self.seen.pop_front();
        }
        self.token = token.to_owned();
        self.opened = timestamp;
        self.blocked = None;
        self.used = 0;
        self.acknowledged = false;
        self.decision = false;
        self.summary = false;
        self.tools.retain(|_, state| {
            state.live(timestamp)
                || matches!(state, ToolState::Finishing{until,..} if *until > timestamp)
        });
        self.proactive.clear();
        true
    }

    pub fn reason(&self, budget: Budget, now: u64, intent: Intent) -> Option<&str> {
        if self.token.is_empty() {
            return Some("not send-ready: missing inbound context token");
        }
        if let Some(reason) = &self.blocked {
            return Some(reason);
        }
        if now < self.opened || now - self.opened >= budget.window_secs * 1000 {
            return Some("context expired");
        }
        if self.used >= budget.limit {
            return Some("local budget exhausted");
        }
        let reserve = match intent {
            Intent::Final | Intent::ToolFinish => 0,
            Intent::CatchUp
            | Intent::WorkerResult
            | Intent::Decision
            | Intent::LiveDecision
            | Intent::DecisionPart
            | Intent::ToolFinishRetry => 1,
            Intent::Tool if !self.summary => budget.final_reserve + 1,
            _ => budget.final_reserve,
        };
        let paired = self.tools.values().filter(|state| state.live(now)).count() as u32;
        if self.used + reserve + paired >= budget.limit {
            return Some("reserved for final reply");
        }
        match intent {
            Intent::Acknowledge if self.acknowledged || self.used > 0 => Some("already active"),
            Intent::Summary if self.summary || self.decision => Some("progress already summarized"),
            Intent::Decision | Intent::LiveDecision if self.decision => {
                Some("decision already sent")
            }
            _ => None,
        }
    }

    pub fn reserve(&mut self, budget: Budget, now: u64, intent: Intent) -> Result<Permit> {
        if let Some(reason) = self.reason(budget, now, intent) {
            return Err(BifrostError::Config(reason.to_owned()));
        }
        self.used += 1;
        self.acknowledged |= intent == Intent::Acknowledge;
        self.summary |= intent == Intent::Summary;
        self.decision |= matches!(
            intent,
            Intent::Decision | Intent::LiveDecision | Intent::DecisionPart
        );
        Ok(Permit {
            token: self.token.clone(),
            generation: self.seen.back().cloned().unwrap_or_default(),
        })
    }

    pub fn block(&mut self, permit: &Permit, reason: &str) {
        if self.seen.back() == Some(&permit.generation) {
            self.blocked = Some(reason.to_owned());
        }
    }

    pub fn delivered(&self, job: &Pending) -> Option<String> {
        self.sent
            .iter()
            .find(|(id, _)| job.ids.contains(id))
            .map(|(_, receipt)| receipt.clone())
    }

    pub fn confirm(&mut self, job: &Pending, receipt: &str) {
        for id in &job.ids {
            self.sent.push_back((id.clone(), receipt.to_owned()));
        }
        self.sent.drain(..self.sent.len().saturating_sub(1024));
        if job.intent == Intent::Proactive {
            self.proactive.push(job.fingerprint.clone());
        }
    }

    // Promote an identical queued explicit send, keeping its original wire ID
    // even after an ambiguous response. Do not merge unrelated turns or users.
    pub fn promote_proactive(&mut self, job: &mut Pending, now: u64) -> Result<()> {
        if job.intent != Intent::Final {
            return Ok(());
        }
        if let Some(index) = self.pending.iter().position(|p| {
            p.intent == Intent::Proactive && p.ids.len() == 1 && p.fingerprint == job.fingerprint
        }) {
            if self.pending[index].lease_until > now {
                return Err(BifrostError::DeliveryDeferred(
                    "matching send in flight".into(),
                ));
            }
            let pending = self.pending.remove(index);
            job.ids.extend(pending.ids);
            job.parts = pending.parts;
            job.attempted = pending.attempted;
        }
        Ok(())
    }

    pub fn duplicates_proactive(&self, job: &Pending) -> bool {
        matches!(job.intent, Intent::Final | Intent::WorkerResult)
            && !job.ids.iter().any(|id| id.starts_with("mailbox-"))
            && self.proactive.contains(&job.fingerprint)
    }

    pub fn refresh_questions(&mut self, now: u64, lookup: Option<&QuestionLookup>) -> Result<()> {
        for job in &mut self.pending {
            if job.updates.is_empty() || job.lease_until > now {
                continue;
            }
            let mut valid = Vec::new();
            for update in &job.updates {
                if let Some((task_id, revision)) = &update.question {
                    let current = lookup
                        .ok_or_else(|| BifrostError::Storage("worker store unavailable".into()))?(
                        task_id,
                    )?;
                    if current.as_ref() != Some(revision) {
                        continue;
                    }
                }
                valid.push(update.clone());
            }
            if valid.len() == job.updates.len() {
                continue;
            }
            job.updates = valid;
            job.parts.clear();
            if !job.updates.is_empty() {
                let text: String = job.updates.iter().map(|u| u.text.as_str()).collect();
                job.parts
                    .push_back((format!("revised-{}", uuid::Uuid::new_v4()), text));
            }
        }
        self.pending.retain(|job| !job.parts.is_empty());
        Ok(())
    }

    // Only merge unsent jobs. An ambiguous in-flight request must keep its exact client ID and body.
    pub fn catch_up(&mut self, now: u64) -> Option<Pending> {
        // Live input commands belong to the process holding the runner. Never
        // merge them into durable reports or replay after consumption/restart.
        self.pending.retain(|job| {
            job.intent != Intent::LiveDecision
                || pending_user_inputs().get(&job.ids[0]).is_some_and(|entry| {
                    now.saturating_sub(entry.created_at_ms) < PROMPT_LIFETIME_MS
                })
        });
        self.pending
            .sort_by_key(|job| std::cmp::Reverse(job.intent.priority()));
        let index = self.pending.iter().position(|job| job.lease_until <= now)?;
        let mut job = self.pending.remove(index);
        if !job.attempted && job.intent != Intent::LiveDecision && job.updates.is_empty() {
            let mut text = job.parts[0].1.clone();
            self.pending.retain(|other| {
                if !other.updates.is_empty()
                    || other.intent == Intent::LiveDecision
                    || other.attempted
                    || other.lease_until > now
                    || text.len() + other.parts[0].1.len() > 2800
                {
                    return true;
                }
                text.push_str("\n\n");
                text.push_str(&other.parts[0].1);
                job.ids.extend_from_slice(&other.ids);
                false
            });
            if job.ids.len() > 1 {
                job.parts[0] = (format!("catchup-{}", uuid::Uuid::new_v4()), text);
            }
        }
        self.pending.push(job.clone());
        Some(job)
    }
}
