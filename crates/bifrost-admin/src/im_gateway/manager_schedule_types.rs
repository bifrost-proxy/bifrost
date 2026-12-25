use serde::{Deserialize, Serialize};

use super::types::{ImSchedule, ScheduleConversationRef, ScheduleTaskType, ScheduleTrigger};

pub const DEFAULT_MANAGER_SCHEDULE_MAX_FAILURES: u32 = 5;
pub const DEFAULT_MANAGER_SCHEDULE_MIN_INTERVAL_MS: u64 = 60_000;
pub const DEFAULT_MANAGER_SCHEDULE_MAX_PER_PROVIDER: usize = 30;
pub const DEFAULT_MISFIRE_GRACE_MS: u64 = 3_600_000;
pub const DEFAULT_ONCE_MISFIRE_GRACE_MS: u64 = 86_400_000;
pub const DEFAULT_SCHEDULER_MAX_CONCURRENT_RUNS: usize = 2;

const MIN_INTERVAL_ENV: &str = "BIFROST_SCHEDULE_MIN_INTERVAL_MS";
const MAX_PER_PROVIDER_ENV: &str = "BIFROST_SCHEDULE_MAX_PER_PROVIDER";
const MAX_CONCURRENT_RUNS_ENV: &str = "BIFROST_SCHEDULER_MAX_CONCURRENT_RUNS";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagerScheduleSessionMode {
    /// Wake the canonical Agent Manager session for this provider & chat route.
    #[default]
    ManagerSession,
    /// Run in an isolated session (`mgr-schedule:<provider>:<schedule_id>`) inside
    /// the provider's Manager workspace so recurring checks never bloat chat history.
    IsolatedManager,
}

impl ManagerScheduleSessionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ManagerSession => "manager_session",
            Self::IsolatedManager => "isolated_manager",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagerScheduleDeliveryMode {
    /// Deliver naturally when Manager produces actionable output; suppress IM message
    /// when output is empty or a `NO_ACTION` sentinel.
    #[default]
    Auto,
    /// Always deliver Manager's response to IM.
    Always,
    /// Record run history silently without automatically posting Manager's response to IM.
    Silent,
}

impl ManagerScheduleDeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::Silent => "silent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleMisfirePolicy {
    /// Skip missed windows after sleep/downtime and advance to the next future tick.
    #[default]
    Skip,
    /// Coalesce missed ticks into at most one catch-up run if within `misfire_grace_ms`.
    CoalesceOne,
}

impl ScheduleMisfirePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Skip => "skip",
            Self::CoalesceOne => "coalesce_one",
        }
    }
}

fn default_reset_session_each_run() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduleManagerTask {
    /// Instructions delivered to the Agent Manager when the schedule fires.
    pub prompt: String,
    /// Optional explicit Manager session key. Derived from provider + message_channel when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_key: Option<String>,
    #[serde(default)]
    pub session_mode: ManagerScheduleSessionMode,
    /// Only applies to `isolated_manager` mode. Defaults to true to keep recurring checks lean.
    #[serde(default = "default_reset_session_each_run")]
    pub reset_session_each_run: bool,
    #[serde(default)]
    pub delivery_mode: ManagerScheduleDeliveryMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Optional default target project directory hint for spawning workers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_dir: Option<String>,
    /// Persisted external thread reference when `isolated_manager` + `reset_session_each_run = false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_ref: Option<ScheduleConversationRef>,
}

impl Default for ScheduleManagerTask {
    fn default() -> Self {
        Self {
            prompt: String::new(),
            parent_session_key: None,
            session_mode: ManagerScheduleSessionMode::ManagerSession,
            reset_session_each_run: true,
            delivery_mode: ManagerScheduleDeliveryMode::Auto,
            runner_id: None,
            model: None,
            reasoning_effort: None,
            work_dir: None,
            conversation_ref: None,
        }
    }
}

pub fn schedule_min_interval_ms() -> u64 {
    std::env::var(MIN_INTERVAL_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_MANAGER_SCHEDULE_MIN_INTERVAL_MS)
}

pub fn schedule_max_per_provider() -> usize {
    std::env::var(MAX_PER_PROVIDER_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_MANAGER_SCHEDULE_MAX_PER_PROVIDER)
}

pub fn scheduler_max_concurrent_runs() -> usize {
    std::env::var(MAX_CONCURRENT_RUNS_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(DEFAULT_SCHEDULER_MAX_CONCURRENT_RUNS)
}

/// Returns true when the Manager's response indicates no user-facing notification is needed.
pub fn is_no_action_response(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    let normalized = trimmed
        .trim_matches(|ch: char| {
            matches!(
                ch,
                '`' | '[' | ']' | '(' | ')' | '*' | '_' | '"' | '\'' | '.' | '!' | '。' | '！'
            ) || ch.is_whitespace()
        })
        .to_ascii_uppercase();
    matches!(
        normalized.as_str(),
        "NO_ACTION" | "NO ACTION" | "NOOP" | "NO_OP" | "SILENT" | "HEARTBEAT_OK"
    )
}

impl ImSchedule {
    pub fn effective_misfire_policy(&self) -> ScheduleMisfirePolicy {
        let default_policy = if matches!(self.trigger, ScheduleTrigger::Once { .. }) {
            ScheduleMisfirePolicy::CoalesceOne
        } else {
            ScheduleMisfirePolicy::Skip
        };
        self.misfire_policy.unwrap_or(default_policy)
    }

    pub fn effective_max_consecutive_failures(&self) -> Option<u32> {
        match self.max_consecutive_failures {
            Some(0) => None,
            Some(limit) => Some(limit),
            None if self.task_type == ScheduleTaskType::Manager => {
                Some(DEFAULT_MANAGER_SCHEDULE_MAX_FAILURES)
            }
            None => None,
        }
    }

    pub fn infer_task_type(&mut self) {
        if self.task_type == ScheduleTaskType::Script && self.script.is_empty() {
            if self
                .manager
                .as_ref()
                .is_some_and(|manager| !manager.prompt.trim().is_empty())
            {
                self.task_type = ScheduleTaskType::Manager;
            } else if self
                .agent
                .as_ref()
                .is_some_and(|agent| !agent.prompt.trim().is_empty())
            {
                self.task_type = ScheduleTaskType::Agent;
            }
        }
    }

    pub fn validate_for_save(&self) -> Result<(), String> {
        if self.name.trim().is_empty() {
            return Err("schedule name cannot be empty".to_string());
        }
        if self
            .idempotency_key
            .as_deref()
            .is_some_and(|key| key.trim().is_empty() || key.len() > 256)
        {
            return Err("schedule idempotency_key must be 1..=256 bytes".to_string());
        }
        if self.retry.max_retries > 10 {
            return Err("schedule retry.max_retries cannot exceed 10".to_string());
        }
        if self.retry.delay_ms > 86_400_000 {
            return Err("schedule retry.delay_ms cannot exceed 86400000".to_string());
        }
        if self.max_runs == Some(0) {
            return Err("schedule max_runs must be greater than 0".to_string());
        }
        match &self.trigger {
            ScheduleTrigger::Cron { expr, .. } if expr.trim().is_empty() => {
                return Err("cron expression cannot be empty".to_string());
            }
            ScheduleTrigger::Interval { every_ms } if *every_ms == 0 => {
                return Err("interval every_ms must be greater than 0".to_string());
            }
            ScheduleTrigger::Once { run_at } if *run_at == 0 => {
                return Err("once trigger run_at must be greater than 0".to_string());
            }
            _ => {}
        }

        match self.task_type {
            ScheduleTaskType::Script => {
                if self.message_channel.is_none() {
                    return Err("script schedules require message_channel".to_string());
                }
                if self.script.is_empty() {
                    return Err(
                        "script schedules require script.script_text or script.script_file"
                            .to_string(),
                    );
                }
            }
            ScheduleTaskType::Agent => {
                if self.message_channel.is_none() {
                    return Err("agent schedules require message_channel".to_string());
                }
                let prompt = self
                    .agent
                    .as_ref()
                    .map(|agent| agent.prompt.trim())
                    .unwrap_or_default();
                if prompt.is_empty() {
                    return Err("agent schedules require agent.prompt".to_string());
                }
            }
            ScheduleTaskType::Manager => {
                if self.message_channel.is_none() {
                    return Err("manager schedules require message_channel".to_string());
                }
                let prompt = self
                    .manager
                    .as_ref()
                    .map(|manager| manager.prompt.trim())
                    .unwrap_or_default();
                if prompt.is_empty() {
                    return Err("manager schedules require manager.prompt".to_string());
                }
            }
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_action_sentinel_matches_clean_markers_and_rejects_substantive_replies() {
        for sentinel in [
            "",
            "   \n\t ",
            "NO_ACTION",
            "[NO_ACTION]",
            "`NO_ACTION`",
            "no_action.",
            "**NOOP**",
            "HEARTBEAT_OK",
        ] {
            assert!(
                is_no_action_response(sentinel),
                "expected sentinel: {sentinel:?}"
            );
        }
        for reply in [
            "CI failed on PR #615, spawned worker wt_123.",
            "NO_ACTION — actually wait, found 2 errors",
            "Checked cluster: 1 alert active",
        ] {
            assert!(
                !is_no_action_response(reply),
                "expected substantive reply: {reply:?}"
            );
        }
    }

    #[test]
    fn manager_schedule_enums_and_defaults_serialize_stably() {
        assert_eq!(
            ManagerScheduleSessionMode::ManagerSession.as_str(),
            "manager_session"
        );
        assert_eq!(
            ManagerScheduleSessionMode::IsolatedManager.as_str(),
            "isolated_manager"
        );
        assert_eq!(ManagerScheduleDeliveryMode::Auto.as_str(), "auto");
        assert_eq!(ManagerScheduleDeliveryMode::Always.as_str(), "always");
        assert_eq!(ManagerScheduleDeliveryMode::Silent.as_str(), "silent");
        assert_eq!(ScheduleMisfirePolicy::Skip.as_str(), "skip");
        assert_eq!(ScheduleMisfirePolicy::CoalesceOne.as_str(), "coalesce_one");

        let default_task = ScheduleManagerTask::default();
        assert!(default_task.reset_session_each_run);
        assert_eq!(
            default_task.session_mode,
            ManagerScheduleSessionMode::ManagerSession
        );
        assert_eq!(
            default_task.delivery_mode,
            ManagerScheduleDeliveryMode::Auto
        );
    }
}
