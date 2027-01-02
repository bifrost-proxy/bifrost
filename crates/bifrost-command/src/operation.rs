//! Shared operation policy. A grant here is a ceiling. Each host must also
//! verify its transport, principal, resource ACLs and exact action arguments.
//! No principal is deserializable from wire data.
use crate::{CanonicalQueryCommand, CommandCapability};
use serde::Deserialize;

pub const DELEGATED_HEADER: &str = "x-bifrost-delegated";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Risk {
    L0,
    L1,
    L2,
    L3,
    L4,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// Existing direct operator control plane, subject to its native authentication.
    Direct,
    /// Separately verified human with an active, bound management session.
    Owner,
    /// Only permission to submit the operation for business authorization.
    Plugin,
    /// Internal to a verified isolated project.
    Project,
    /// Single use, after exact approval and revalidation by the host.
    ApprovedStop,
    /// Transport only. The server must validate the task capability.
    Mailbox,
    Untrusted,
}

impl Caller {
    /// Environment can only restrict the invoking process. This is never
    /// server authentication and must not be used to authorize an MCP client.
    pub fn from_env() -> Self {
        let agent = std::env::var_os("BIFROST_PLUGIN_AGENT_TOKEN");
        let delegated = std::env::vars_os().any(|(key, _)| {
            let k = key.to_string_lossy().to_ascii_uppercase();
            matches!(
                k.as_str(),
                "BIFROST_MANAGER_TASK_ID"
                    | "BIFROST_MANAGER_SESSION"
                    | "BIFROST_MANAGER_PROVIDER"
                    | "BIFROST_MAILBOX_CAPABILITY"
                    | "BIFROST_DELEGATED"
                    | "BIFROST_WORKER_RELAY"
                    | "BIFROST_PLUGIN_AGENT_TOKEN"
            )
        });
        Self::context(agent.as_deref(), delegated)
    }

    fn context(agent: Option<&std::ffi::OsStr>, delegated: bool) -> Self {
        match agent {
            Some(s)
                if s.to_str()
                    .is_some_and(|v| v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit())) =>
            {
                Self::Plugin
            }
            Some(_) => Self::Untrusted,
            None if delegated => Self::Untrusted,
            None => Self::Direct,
        }
    }
}

macro_rules! operations {
    ($($name:ident: $id:literal, $risk:ident, $scope:literal;)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Operation { $($name,)+ }
        impl Operation {
            pub const ALL:&'static [Self]=&[$(Self::$name,)+];
            pub const fn id(self)->&'static str {match self {$(Self::$name=>$id,)+}}
            pub const fn risk(self)->Risk {match self {$(Self::$name=>Risk::$risk,)+}}
            pub const fn scope(self)->&'static str {match self {$(Self::$name=>$scope,)+}}
        }
    }
}

operations! {
    Help:"public.help",L0,"public";
    Version:"public.version",L0,"public";
    Components:"plugin.components",L0,"public";
    Mcp:"mcp.serve",L0,"protocol only";
    PluginList:"plugin.list",L1,"member catalog";
    PluginDescribe:"plugin.describe",L1,"instance";
    PluginView:"plugin.view",L1,"instance/view";
    PluginRun:"plugin.run",L1,"instance/action/record";
    PluginApproval:"plugin.approval",L1,"instance/request";
    PluginProposal:"plugin.proposal",L1,"instance/proposal";
    PluginSkills:"plugin.skills",L1,"instance/guide";
    PluginJobs:"plugin.jobs",L1,"member/job";
    PluginSession:"plugin.session",L1,"application/session";
    ProjectNew:"project.new",L2,"temporary project";
    ProjectRead:"project.read",L2,"temporary project/file";
    ProjectWrite:"project.write",L2,"temporary project/file";
    ProjectCheck:"project.check",L2,"temporary project";
    ProjectTest:"project.test",L2,"temporary project";
    PluginInstall:"plugin.install",L3,"package/digest";
    PluginUninstall:"plugin.uninstall",L3,"package";
    Mailbox:"task.mailbox",L3,"leased task";
    TaskManage:"task.manage",L3,"provider/task";
    TaskStop:"task.stop",L3,"provider/task/run";
    Config:"config.manage",L3,"settings";
    Rules:"rules.manage",L3,"rule";
    Provider:"provider.manage",L3,"connection";
    Schedule:"schedule.manage",L3,"schedule";
    AdminRead:"admin.read",L3,"admin resource";
    AdminWrite:"admin.write",L3,"admin resource";
    TrafficList:"traffic.list",L3,"capture/filter";
    TrafficGet:"traffic.get",L3,"capture/id";
    Search:"search.stream",L3,"capture/filter";
    SensitiveRead:"sensitive.read",L3,"private data";
    MessageSend:"message.send",L3,"provider/recipient";
    TrafficClear:"traffic.clear",L4,"capture/ids";
    TrafficContent:"traffic.content",L4,"capture/headers/body";
    Export:"data.export",L4,"data/destination";
    Delete:"data.delete",L4,"data/ids";
    Restore:"data.restore",L4,"data/digest";
    RemoteExec:"remote.exec",L4,"device/operation";
    Script:"script.exec",L4,"script/arguments";
    Proxy:"system.proxy",L4,"system proxy";
    Vpn:"system.vpn",L4,"system network";
    Ca:"system.ca",L4,"trust store";
    Upgrade:"system.upgrade",L4,"installation";
    Restart:"system.restart",L4,"process";
    Permission:"permission.change",L4,"principal/grant";
    Credential:"credential.manage",L4,"principal/secret";
    Unknown:"unknown",L4,"none";
}

impl Operation {
    pub fn audit(self) -> bool {
        self.risk() != Risk::L0
    }
    pub fn approval(self) -> bool {
        self.risk() == Risk::L4 || self == Self::TaskStop
    }
    pub fn approval_for(self, caller: Caller) -> bool {
        self.approval() && !matches!(caller, Caller::Direct | Caller::Owner)
    }
}

pub fn authorize(caller: Caller, op: Operation) -> Result<(), &'static str> {
    let allowed = op != Operation::Unknown
        && (op.risk() == Risk::L0
            || match caller {
                Caller::Owner | Caller::Direct => true,
                Caller::Mailbox => op == Operation::Mailbox,
                Caller::Untrusted => false,
                Caller::Plugin => op.risk() == Risk::L1,
                Caller::Project => op.risk() <= Risk::L2,
                Caller::ApprovedStop => op == Operation::TaskStop,
            });
    allowed
        .then_some(())
        .ok_or("operation not authorized in this context")
}

/// Classify only the canonical RPC envelope. Never read policy from package
/// metadata or from an action's untrusted input.
pub fn plugin_operation<'de>(body: impl serde::Deserializer<'de>) -> Operation {
    #[derive(Deserialize)]
    struct Envelope {
        op: String,
        command: Option<String>,
        #[serde(default)]
        confirm_permissions: bool,
    }
    let Ok(body) = Envelope::deserialize(body) else {
        return Operation::Unknown;
    };
    use Operation::*;
    match body.op.as_str() {
        "components" => Components,
        "list" => PluginList,
        "describe" => PluginDescribe,
        "view" => PluginView,
        "run" => PluginRun,
        "approval" => PluginApproval,
        "proposal" => PluginProposal,
        "skills" => PluginSkills,
        "install" | "release" if body.confirm_permissions => Permission,
        "install" | "release" => PluginInstall,
        "uninstall" => PluginUninstall,
        "backup" => Export,
        "rollback" | "restore" => Restore,
        "audit" | "history" | "records" => SensitiveRead,
        "mount" | "unmount" | "space" => Permission,
        "enable" | "disable" | "create" => Config,
        "jobs" | "events" => match body.command.as_deref() {
            Some("list" | "show" | "preview") => SensitiveRead,
            Some("cancel") => TaskManage,
            Some("grant" | "revoke" | "approve" | "undelegate" | "subscribe" | "unsubscribe") => {
                Permission
            }
            _ => Unknown,
        },
        _ => Unknown,
    }
}

/// Capability describes protocol transport, not data sensitivity. Header-only
/// and content-search operations also need explicit data authorization.
pub fn query_operation(cmd: &CanonicalQueryCommand) -> Operation {
    use CanonicalQueryCommand::*;
    if cmd.capability() == CommandCapability::SensitiveBody {
        return Operation::TrafficContent;
    }
    match cmd {
        TrafficClear(_) => Operation::TrafficClear,
        TrafficList(_) => Operation::TrafficList,
        TrafficGet(a) if a.request_headers || a.response_headers => Operation::TrafficContent,
        TrafficGet(_) => Operation::TrafficGet,
        Search(a) => {
            let s = &a.scope;
            let i = &a.include;
            if s.all
                || s.request_headers
                || s.response_headers
                || s.request_body
                || s.response_body
                || s.websocket_messages
                || s.sse_events
                || i.request_headers
                || i.response_headers
                || i.request_body
                || i.response_body
            {
                Operation::TrafficContent
            } else {
                Operation::Search
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SearchArgs, TrafficGetArgs};
    use serde_json::json;

    #[test]
    fn exhaustive_matrix_includes_owner_without_tier_prompts() {
        use Caller::*;
        use Operation::*;
        let mut seen = std::collections::HashSet::new();
        for &op in Operation::ALL {
            assert!(seen.insert(op.id()));
            assert!(!op.scope().is_empty());
            for c in [Direct, Owner] {
                assert_eq!(authorize(c, op).is_ok(), op != Unknown);
                assert!(!op.approval_for(c));
            }
            assert_eq!(authorize(Untrusted, op).is_ok(), op.risk() == Risk::L0);
            assert_eq!(authorize(Plugin, op).is_ok(), op.risk() <= Risk::L1);
            assert_eq!(authorize(Project, op).is_ok(), op.risk() <= Risk::L2);
            assert_eq!(
                authorize(ApprovedStop, op).is_ok(),
                !op.audit() || op == TaskStop
            );
            assert_eq!(
                op.approval_for(Plugin),
                op.risk() == Risk::L4 || op == TaskStop
            );
        }
        assert!(authorize(Owner, TrafficClear).is_ok());
        assert!(authorize(ApprovedStop, TrafficClear).is_err());
    }

    #[test]
    fn client_markers_only_narrow() {
        let valid = "c".repeat(64);
        assert_eq!(Caller::context(None, false), Caller::Direct);
        assert_eq!(Caller::context(None, true), Caller::Untrusted);
        assert_eq!(
            Caller::context(Some("Owner".as_ref()), false),
            Caller::Untrusted
        );
        assert_eq!(Caller::context(Some(valid.as_ref()), true), Caller::Plugin);
        for &op in Operation::ALL {
            assert_eq!(
                authorize(Caller::Mailbox, op).is_ok(),
                op == Operation::Mailbox || op.risk() == Risk::L0
            );
        }
        assert_ne!(Caller::from_env(), Caller::Owner);
    }

    #[test]
    fn sensitive_capture_arguments_are_not_public_queries() {
        use CanonicalQueryCommand::*;
        assert_eq!(
            query_operation(&TrafficList(Default::default())),
            Operation::TrafficList
        );
        assert_eq!(
            query_operation(&TrafficGet(Default::default())),
            Operation::TrafficGet
        );
        for args in [
            TrafficGetArgs {
                request_headers: true,
                ..Default::default()
            },
            TrafficGetArgs {
                response_body: true,
                ..Default::default()
            },
        ] {
            assert_eq!(
                query_operation(&TrafficGet(args)),
                Operation::TrafficContent
            );
        }
        let mut s = SearchArgs::default();
        assert_eq!(
            query_operation(&Search(s.clone())),
            Operation::TrafficContent
        );
        s.scope.all = false;
        s.scope.url = true;
        assert_eq!(query_operation(&Search(s.clone())), Operation::Search);
        s.include.response_headers = true;
        assert_eq!(query_operation(&Search(s)), Operation::TrafficContent);
        assert_eq!(
            query_operation(&TrafficClear(Default::default())),
            Operation::TrafficClear
        );
    }

    #[test]
    fn plugin_cannot_pick_its_level() {
        use Operation::*;
        for invalid in [
            json!({}),
            json!({"op":"install","confirm_permissions":"true"}),
            json!({"op":"events","command":[]}),
        ] {
            assert_eq!(plugin_operation(invalid), Unknown);
        }
        for (op, expected) in [
            ("components", Components),
            ("list", PluginList),
            ("describe", PluginDescribe),
            ("view", PluginView),
            ("run", PluginRun),
            ("approval", PluginApproval),
            ("proposal", PluginProposal),
            ("skills", PluginSkills),
            ("release", PluginInstall),
            ("uninstall", PluginUninstall),
            ("backup", Export),
            ("rollback", Restore),
            ("records", SensitiveRead),
            ("mount", Permission),
            ("disable", Config),
            ("future", Unknown),
        ] {
            assert_eq!(
                plugin_operation(json!({"op":op,"risk":"L0","owner":true})),
                expected
            );
        }
        for (cmd, expected) in [
            ("show", SensitiveRead),
            ("approve", Permission),
            ("cancel", TaskManage),
            ("future", Unknown),
        ] {
            assert_eq!(
                plugin_operation(json!({"op":"jobs","command":cmd})),
                expected
            );
        }
        assert_eq!(
            plugin_operation(json!({"op":"install","confirm_permissions":true})),
            Permission
        );
    }
}
