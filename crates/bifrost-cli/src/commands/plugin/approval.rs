use super::*;

#[derive(Debug, Subcommand)]
pub(super) enum Approval {
    /// Simulate a protected write without committing business data
    Preview(Draft),
    /// Request an independent decision, optionally binding a preview digest
    Request(Draft),
    /// Browse visible requests, newest first (up to 50)
    List {
        instance: String,
        #[arg(long)]
        before: Option<String>,
    },
    /// Approve another member's request without executing it
    Approve(Selection),
    Reject(Selection),
    /// Cancel your pending or approved request
    Cancel(Selection),
    /// Commit your approved action with your current permissions
    Execute(Selection),
    /// Append a compensating entry for a completed local action
    Undo(Selection),
}
#[derive(Debug, Args)]
pub(super) struct Selection {
    instance: String,
    id: String,
}
#[derive(Debug, Args)]
pub(super) struct Draft {
    instance: String,
    action: String,
    #[arg(long, default_value = "{}")]
    input: String,
    #[arg(long)]
    key: String,
    #[arg(long)]
    revision: Option<i64>,
    #[arg(long)]
    generation: Option<String>,
    #[arg(long)]
    digest: Option<String>,
}
impl Approval {
    pub(super) fn body(self) -> Result<Value> {
        use Approval::*;
        let command = match &self {
            Preview(_) => "preview",
            Request(_) => "request",
            List { .. } => "list",
            Approve(_) => "approve",
            Reject(_) => "reject",
            Cancel(_) => "cancel",
            Execute(_) => "execute",
            Undo(_) => "undo",
        };
        let mut v = match self {
            Preview(d) | Request(d) => {
                let input: Value = serde_json::from_str(&d.input)
                    .map_err(|e| BifrostError::Parse(e.to_string()))?;
                json!({"instance":d.instance,"action":d.action,"input":input,"key":d.key,"generation":d.generation,"revision":d.revision,"digest":d.digest})
            }
            List { instance, before } => json!({"instance":instance,"before":before}),
            Approve(s) | Reject(s) | Cancel(s) | Execute(s) | Undo(s) => {
                json!({"instance":s.instance,"id":s.id})
            }
        };
        v["op"] = json!("approval");
        v["command"] = json!(command);
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[derive(Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: Approval,
    }
    #[test]
    fn approval_bodies_match_mcp() {
        for cmd in [
            "preview", "request", "approve", "reject", "cancel", "execute", "undo", "list",
        ] {
            let mut args = vec!["test", cmd, "home"];
            if matches!(cmd, "preview" | "request") {
                args.extend(["debit", "--key", "k", "--input", r#"{"units":2}"#]);
            } else if cmd != "list" {
                args.push("one");
            }
            let v = TestCli::try_parse_from(args)
                .unwrap()
                .command
                .body()
                .unwrap();
            assert_eq!(v["command"], cmd);
            assert_eq!(v["op"], "approval");
            assert!(schema()["inputSchema"]["properties"]["command"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!(cmd)));
        }
    }
}
