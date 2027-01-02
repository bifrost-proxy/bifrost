use super::*;

#[derive(Debug, Subcommand)]
pub(super) enum Proposal {
    /// Submit a structured write proposal awaiting explicit user confirmation
    Create(CreateArgs),
    /// List your proposals across instances or for a specific instance
    List { instance: Option<String> },
    /// Confirm and execute a pending write proposal (human/direct credential only)
    Confirm(DecisionArgs),
    /// Cancel a pending write proposal (human/direct credential only)
    Cancel(DecisionArgs),
}

#[derive(Debug, Args)]
pub(super) struct CreateArgs {
    pub(super) instance: String,
    pub(super) action: String,
    #[arg(long, default_value = "{}")]
    pub(super) input: String,
    #[arg(long)]
    pub(super) key: Option<String>,
    #[arg(long)]
    pub(super) revision: Option<i64>,
    #[arg(long)]
    pub(super) summary: Option<String>,
    #[arg(long)]
    pub(super) ttl: Option<i64>,
}

#[derive(Debug, Args)]
pub(super) struct DecisionArgs {
    /// One-time confirmation token returned by proposal creation
    #[arg(long)]
    token: Option<String>,
    /// Proposal ID (optional cross-check for confirm; sufficient for cancel)
    #[arg(long)]
    id: Option<String>,
    /// One-time 12-hex confirmation code
    #[arg(long)]
    code: Option<String>,
}

impl CreateArgs {
    pub(super) fn into_body(self) -> Result<Value> {
        let input: Value =
            serde_json::from_str(&self.input).map_err(|e| BifrostError::Parse(e.to_string()))?;
        Ok(json!({
            "op": "proposal",
            "command": "create",
            "instance": self.instance,
            "action": self.action,
            "input": input,
            "key": self.key,
            "revision": self.revision,
            "summary": self.summary,
            "ttl": self.ttl,
        }))
    }
}

impl Proposal {
    pub(super) fn body(self) -> Result<Value> {
        match self {
            Self::Create(args) => args.into_body(),
            Self::List { instance } => Ok(json!({
                "op": "proposal",
                "command": "list",
                "instance": instance,
            })),
            Self::Confirm(args) => Ok(json!({
                "op": "proposal",
                "command": "confirm",
                "token": args.token,
                "id": args.id,
                "code": args.code,
            })),
            Self::Cancel(args) => Ok(json!({
                "op": "proposal",
                "command": "cancel",
                "token": args.token,
                "id": args.id,
                "code": args.code,
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct TestCli {
        #[command(subcommand)]
        command: Proposal,
    }

    #[test]
    fn proposal_cli_bodies_match_mcp_schema() {
        let create = TestCli::try_parse_from([
            "test",
            "create",
            "a",
            "paint",
            "--input",
            r##"{"name":"Iris","color":"#7766CC"}"##,
            "--summary",
            "Add Iris swatch",
            "--ttl",
            "180",
        ])
        .unwrap()
        .command
        .body()
        .unwrap();
        assert_eq!(create["op"], "proposal");
        assert_eq!(create["command"], "create");
        assert_eq!(create["instance"], "a");
        assert_eq!(create["action"], "paint");
        assert_eq!(create["ttl"], 180);

        let list = TestCli::try_parse_from(["test", "list", "a"])
            .unwrap()
            .command
            .body()
            .unwrap();
        assert_eq!(list["op"], "proposal");
        assert_eq!(list["command"], "list");
        assert_eq!(list["instance"], "a");

        let confirm = TestCli::try_parse_from(["test", "confirm", "--code", "a1b2c3d4e5f6"])
            .unwrap()
            .command
            .body()
            .unwrap();
        assert_eq!(confirm["op"], "proposal");
        assert_eq!(confirm["command"], "confirm");
        assert_eq!(confirm["code"], "a1b2c3d4e5f6");

        let cancel =
            TestCli::try_parse_from(["test", "cancel", "--id", "0123456789abcdef0123456789abcdef"])
                .unwrap()
                .command
                .body()
                .unwrap();
        assert_eq!(cancel["op"], "proposal");
        assert_eq!(cancel["command"], "cancel");

        let props = &schema()["inputSchema"]["properties"];
        for cmd in ["create", "list", "confirm", "cancel"] {
            assert!(props["command"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!(cmd)));
        }
    }
}
