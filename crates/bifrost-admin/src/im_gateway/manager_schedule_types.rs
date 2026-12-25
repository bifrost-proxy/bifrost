use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::types::{
    ImSchedule, ScheduleConversationRef, ScheduleTaskType, ScheduleTrigger, TaskScript,
};

pub const DEFAULT_MANAGER_SCHEDULE_MAX_FAILURES: u32 = 5;
pub const DEFAULT_MANAGER_SCHEDULE_MIN_INTERVAL_MS: u64 = 60_000;
pub const DEFAULT_MANAGER_SCHEDULE_MAX_PER_PROVIDER: usize = 30;
pub const DEFAULT_MISFIRE_GRACE_MS: u64 = 3_600_000;
pub const DEFAULT_ONCE_MISFIRE_GRACE_MS: u64 = 86_400_000;
pub const DEFAULT_SCHEDULER_MAX_CONCURRENT_RUNS: usize = 2;
pub const DEFAULT_PREFLIGHT_CHECK_TIMEOUT_MS: u64 = 60_000;
pub const MAX_PREFLIGHT_CHECK_TIMEOUT_MS: u64 = 600_000;
pub const DEFAULT_PREFLIGHT_MAX_OUTPUT_BYTES: u64 = 65_536;
pub const DELIVERY_STATUS_PREFLIGHT_NO_CHANGE: &str = "preflight_no_change";
pub const DELIVERY_STATUS_SILENT_ON_SUCCESS: &str = "silent_on_success";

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
    /// Stay silent on successful runs regardless of output; only send IM alert when the run fails or times out.
    OnFailureOnly,
    /// Record run history silently without automatically posting Manager's response to IM.
    Silent,
}

impl ManagerScheduleDeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Always => "always",
            Self::OnFailureOnly => "on_failure_only",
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

/// Optional zero-token preflight check executed via the OS shell before waking
/// any LLM runner for a Manager schedule.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SchedulePreflightCheck {
    /// Inline shell command executed before waking any LLM runner.
    #[serde(default, alias = "scriptText", skip_serializing_if = "Option::is_none")]
    pub script_text: Option<String>,
    /// Path to a script file executed before waking any LLM runner.
    #[serde(default, alias = "scriptFile", skip_serializing_if = "Option::is_none")]
    pub script_file: Option<String>,
    /// Optional working directory override (defaults to Manager work_dir or Manager Workspace).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Optional extra environment variables passed to the preflight script.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Optional preflight timeout in milliseconds (defaults to 60_000ms).
    #[serde(default, alias = "timeoutMs", skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Optional stdout/stderr capture limit in bytes (defaults to 65_536 bytes).
    #[serde(
        default,
        alias = "maxOutputBytes",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_output_bytes: Option<u64>,
}

impl SchedulePreflightCheck {
    pub fn is_empty(&self) -> bool {
        self.script_text
            .as_deref()
            .is_none_or(|value| value.trim().is_empty())
            && self
                .script_file
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
    }

    pub fn normalize(&mut self) {
        self.script_text = self
            .script_text
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.script_file = self
            .script_file
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        self.cwd = self
            .cwd
            .take()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
    }

    pub fn validate(&self) -> Result<(), String> {
        let has_text = self
            .script_text
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        let has_file = self
            .script_file
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        if !has_text && !has_file {
            return Err("manager.preflight requires script_text or script_file".to_string());
        }
        if has_text && has_file {
            return Err(
                "manager.preflight cannot specify both script_text and script_file".to_string(),
            );
        }
        if let Some(timeout_ms) = self.timeout_ms {
            if timeout_ms == 0 {
                return Err("manager.preflight.timeout_ms must be greater than 0".to_string());
            }
            if timeout_ms > MAX_PREFLIGHT_CHECK_TIMEOUT_MS {
                return Err(format!(
                    "manager.preflight.timeout_ms cannot exceed {MAX_PREFLIGHT_CHECK_TIMEOUT_MS}"
                ));
            }
        }
        if let Some(max_output_bytes) = self.max_output_bytes {
            if max_output_bytes == 0 {
                return Err("manager.preflight.max_output_bytes must be greater than 0".to_string());
            }
        }
        Ok(())
    }

    pub fn effective_timeout_ms(&self) -> u64 {
        self.timeout_ms
            .unwrap_or(DEFAULT_PREFLIGHT_CHECK_TIMEOUT_MS)
            .clamp(1, MAX_PREFLIGHT_CHECK_TIMEOUT_MS)
    }

    pub fn effective_max_output_bytes(&self, schedule_max: u64) -> u64 {
        self.max_output_bytes
            .unwrap_or_else(|| schedule_max.clamp(4096, DEFAULT_PREFLIGHT_MAX_OUTPUT_BYTES))
    }

    pub fn to_task_script(&self, default_cwd: Option<String>) -> TaskScript {
        TaskScript {
            script_text: self.script_text.clone(),
            script_file: self.script_file.clone(),
            cwd: self.cwd.clone().or(default_cwd),
            env: self.env.clone(),
            delivery_mode: None,
        }
    }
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
    /// Optional zero-token preflight check executed before waking any LLM runner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight: Option<SchedulePreflightCheck>,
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
            preflight: None,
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
                if let Some(preflight) = self
                    .manager
                    .as_ref()
                    .and_then(|manager| manager.preflight.as_ref())
                {
                    preflight.validate()?;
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
        assert_eq!(
            ManagerScheduleDeliveryMode::OnFailureOnly.as_str(),
            "on_failure_only"
        );
        assert_eq!(ManagerScheduleDeliveryMode::Silent.as_str(), "silent");
        let parsed_on_failure: ManagerScheduleDeliveryMode =
            serde_json::from_str("\"on_failure_only\"").unwrap();
        assert_eq!(
            parsed_on_failure,
            ManagerScheduleDeliveryMode::OnFailureOnly
        );
        assert_eq!(
            serde_json::to_string(&ManagerScheduleDeliveryMode::OnFailureOnly).unwrap(),
            "\"on_failure_only\""
        );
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
        assert!(default_task.preflight.is_none());
    }

    #[test]
    fn preflight_check_validation_normalization_and_backward_compat_json() {
        // Legacy persisted JSON without preflight deserializes cleanly and omits preflight on re-serialize.
        let legacy: ScheduleManagerTask = serde_json::from_value(serde_json::json!({
            "prompt": "Check CI status"
        }))
        .unwrap();
        assert!(legacy.preflight.is_none());
        let serialized = serde_json::to_value(&legacy).unwrap();
        assert!(serialized.get("preflight").is_none());

        // CamelCase alias deserialization works.
        let mut camel: SchedulePreflightCheck = serde_json::from_value(serde_json::json!({
            "scriptText": "  echo NO_ACTION  ",
            "cwd": "   ",
            "timeoutMs": 30000,
            "maxOutputBytes": 8192
        }))
        .unwrap();
        camel.normalize();
        assert_eq!(camel.script_text.as_deref(), Some("echo NO_ACTION"));
        assert!(camel.cwd.is_none());
        assert_eq!(camel.effective_timeout_ms(), 30_000);
        assert_eq!(camel.effective_max_output_bytes(65_536), 8192);
        camel.validate().unwrap();

        let task_script = camel.to_task_script(Some("/workspace".to_string()));
        assert_eq!(task_script.script_text.as_deref(), Some("echo NO_ACTION"));
        assert_eq!(task_script.cwd.as_deref(), Some("/workspace"));
        assert!(task_script.delivery_mode.is_none());

        // Defaults when optional fields omitted.
        let minimal = SchedulePreflightCheck {
            script_file: Some("/tmp/check.sh".to_string()),
            ..Default::default()
        };
        assert_eq!(
            minimal.effective_timeout_ms(),
            DEFAULT_PREFLIGHT_CHECK_TIMEOUT_MS
        );
        assert_eq!(minimal.effective_max_output_bytes(1024), 4096);
        minimal.validate().unwrap();

        // Validation error branches.
        assert!(SchedulePreflightCheck::default().validate().is_err());
        assert!(SchedulePreflightCheck {
            script_text: Some("echo ok".to_string()),
            script_file: Some("/tmp/check.sh".to_string()),
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(SchedulePreflightCheck {
            script_text: Some("echo ok".to_string()),
            timeout_ms: Some(0),
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(SchedulePreflightCheck {
            script_text: Some("echo ok".to_string()),
            timeout_ms: Some(MAX_PREFLIGHT_CHECK_TIMEOUT_MS + 1),
            ..Default::default()
        }
        .validate()
        .is_err());
        assert!(SchedulePreflightCheck {
            script_text: Some("echo ok".to_string()),
            max_output_bytes: Some(0),
            ..Default::default()
        }
        .validate()
        .is_err());

        // Legacy TaskScript JSON without delivery_mode remains compatible.
        let legacy_script: TaskScript = serde_json::from_value(serde_json::json!({
            "script_text": "echo hi"
        }))
        .unwrap();
        assert!(legacy_script.delivery_mode.is_none());
        let serialized_script = serde_json::to_value(&legacy_script).unwrap();
        assert!(serialized_script.get("delivery_mode").is_none());
    }
}
