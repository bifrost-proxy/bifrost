//! Structured logging boundary: callers supply identifiers, command category,
//! measurements and an event type, never an argument, query, or error message.
use super::types::CommandKind;
use tracing::{debug, error, info, warn};

pub(super) enum ExecutorEvent {
    NotAllowlisted,
    Completed {
        duration_ms: u64,
        body_len: usize,
    },
    Failed {
        duration_ms: u64,
        error_bytes: usize,
    },
}

pub(super) fn log_executor(kind: CommandKind, event: ExecutorEvent) {
    let command_kind = kind.as_str();
    match event {
        ExecutorEvent::NotAllowlisted => warn!(
            target: "bifrost_admin::remote_invoke::executor",
            command_kind,
            "remote invoke rejected: command not in whitelist"
        ),
        ExecutorEvent::Completed {
            duration_ms,
            body_len,
        } => debug!(
            target: "bifrost_admin::remote_invoke::executor",
            command_kind,
            duration_ms,
            body_len,
            "remote invoke completed"
        ),
        ExecutorEvent::Failed {
            duration_ms,
            error_bytes,
        } => warn!(
            target: "bifrost_admin::remote_invoke::executor",
            command_kind,
            duration_ms,
            error_bytes,
            "remote invoke failed"
        ),
    }
}

// Session correlation IDs are short ASCII tokens. Preserve normal IDs, but
// don't let an invalid external identifier become arbitrary log content.
fn diagnostic_id(id: &str) -> &str {
    if id.is_empty() || id.len() > 128 {
        return "<redacted>";
    }
    if id
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        id
    } else {
        "<redacted>"
    }
}

pub(super) fn worker_opened(
    call_id: &str,
    kind: CommandKind,
    grant_id: &str,
    args_json_bytes: usize,
    has_query: bool,
) {
    info!(
        target: "bifrost_admin::remote_invoke::worker",
        call_id = %diagnostic_id(call_id),
        grant_id = %diagnostic_id(grant_id),
        command_kind = kind.as_str(),
        args_json_bytes,
        has_query,
        "executing remote command via call_open"
    );
}

pub(super) fn worker_undecodable(call_id: &str, grant_id: &str, kind: CommandKind) {
    warn!(
        target: "bifrost_admin::remote_invoke::worker",
        call_id = %diagnostic_id(call_id),
        grant_id = %diagnostic_id(grant_id),
        command_kind = kind.as_str(),
        "failed to decrypt call_open command payload"
    );
}

pub(super) fn worker_policy_denied(call_id: &str, grant_id: &str, kind: CommandKind) {
    warn!(
        target: "bifrost_admin::remote_invoke::worker",
        call_id = %diagnostic_id(call_id),
        grant_id = %diagnostic_id(grant_id),
        command_kind = kind.as_str(),
        "SECURITY: shell command rejected by grant policy binding"
    );
}

pub(super) fn worker_failed(call_id: &str, kind: CommandKind, duration_ms: u64) {
    error!(
        target: "bifrost_admin::remote_invoke::worker",
        call_id = %diagnostic_id(call_id),
        command_kind = kind.as_str(),
        duration_ms,
        "remote command execution failed"
    );
}
