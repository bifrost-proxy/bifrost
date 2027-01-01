use clap::Subcommand;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Debug, Subcommand, Serialize)]
#[serde(tag = "command", rename_all = "lowercase")]
pub(super) enum Jobs {
    /// Show declared capabilities, grants, jobs and the local notification inbox
    List { instance: String },
    /// Inspect the exact declared resource before granting access
    Preview {
        instance: String,
        capability: String,
        /// Allow each Manager job to outlive its session for this many seconds (1–604800)
        #[arg(long)]
        #[serde(skip_serializing_if = "Option::is_none")]
        delegate_seconds: Option<u32>,
    },
    /// Authorize a declaration using the latest preview code
    Grant {
        instance: String,
        capability: String,
        /// Allow each Manager job to outlive its session for this many seconds (1–604800)
        #[arg(long)]
        #[serde(skip_serializing_if = "Option::is_none")]
        delegate_seconds: Option<u32>,
        #[arg(long)]
        confirm: String,
    },
    /// Revoke a capability and cancel its active jobs
    Revoke {
        instance: String,
        capability: String,
    },
    /// Inspect input and result. Pending jobs return a one-use review code
    Show { instance: String, job: String },
    /// Approve one pending job with the review code from show
    Approve {
        instance: String,
        job: String,
        #[arg(long)]
        confirm: String,
    },
    /// Revoke one Manager delegation and cancel outstanding work including its callback
    Undelegate { instance: String, job: String },
    /// Cancel a pending, queued or running job
    Cancel { instance: String, job: String },
}

#[derive(Debug, Subcommand, Serialize)]
#[serde(tag = "command", rename_all = "lowercase")]
pub(super) enum Events {
    /// List topics, eligible handlers and active subscriptions
    List { instance: String },
    /// Route an exact topic to one write action on this instance
    Subscribe {
        instance: String,
        topic: String,
        action: String,
    },
    /// Remove a subscription and invalidate undelivered events
    Unsubscribe { instance: String, topic: String },
}

pub(super) fn body(op: &str, cmd: impl Serialize) -> Value {
    let mut request = json!(cmd);
    request["op"] = json!(op);
    request
}
