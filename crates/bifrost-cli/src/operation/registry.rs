//! Canonical paths only. Never authorize an open-ended prefix or infer a
//! permission from free-form arguments, tool descriptions or action names.
use bifrost_command::operation::Operation::{self, *};

pub(super) fn command(path: &[&str]) -> Operation {
    match path {
        [] | ["auxiliary-worker" | "start" | "stop" | "restart"] => Restart,
        ["plugin"] => Help,
        ["plugin", "dev" | "help"] => Help,
        ["plugin", "dev", "guide"] => Help,
        ["plugin", "dev", "components"] => Components,
        ["plugin", "dev", "new"] => ProjectNew,
        ["plugin", "dev", "check"] => ProjectCheck,
        ["plugin", "dev", "test"] => ProjectTest,
        ["plugin", "view"] => PluginView,
        ["plugin", "init" | "credential"] => Credential,
        ["plugin", "credential", "rotate" | "recover"] => Credential,
        ["plugin", "release", "keygen"] => Credential,
        ["device", "rotate"] => Credential,
        ["account" | "login"] => Credential,
        ["account", "certificates" | "list" | "add" | "update" | "remove" | "enable" | "disable"
        | "set-loopback-auth"] => Credential,
        ["admin", "passwd"] => Credential,
        ["sync", "login" | "logout"] => Credential,
        ["setting", "ssh-key"] => Credential,
        ["setting", "ssh-key", "create" | "export" | "status" | "revoke"] => Credential,
        ["client", "target", "add" | "login" | "logout"] => Credential,
        ["plugin", "release" | "install"] => PluginInstall,
        ["plugin", "release", "install"] => PluginInstall,
        ["plugin", "release", "pack" | "publish"] => Export,
        ["plugin", "backup"] => Export,
        ["app-icon-worker" | "sync" | "export"] => Export,
        ["rule", "share"] => Export,
        ["device", "export"] => Export,
        ["config", "export"] => Export,
        ["traffic", "export"] => Export,
        ["browser", "print-pdf"] => Export,
        ["sync", "run" | "config"] => Export,
        ["export", "rules" | "values" | "scripts"] => Export,
        ["remote", "file", "download"] => Export,
        ["remote", "browser", "print-pdf"] => Export,
        ["plugin", "release", "list"] => SensitiveRead,
        ["plugin", "history" | "records" | "audit"] => SensitiveRead,
        ["plugin", "jobs", "list" | "preview" | "show"] => SensitiveRead,
        ["plugin", "events", "list"] => SensitiveRead,
        ["device", "list" | "services" | "show" | "acl"] => SensitiveRead,
        ["device", "acl", "list"] => SensitiveRead,
        ["value", "list" | "show"] => SensitiveRead,
        ["script", "list" | "show"] => SensitiveRead,
        ["config", "show" | "get" | "connections" | "memory"] => SensitiveRead,
        ["admin", "remote", "status"] => SensitiveRead,
        ["admin", "audit"] => SensitiveRead,
        ["traffic", "auth-status"] => SensitiveRead,
        ["devtools" | "diagnostics" | "metrics"] => SensitiveRead,
        ["devtools", "status" | "doctor" | "pages" | "page" | "diagnose" | "snapshot" | "dom" | "console"
        | "storage" | "audit" | "wait" | "watch" | "cdp"] => SensitiveRead,
        ["devtools", "dom", "tree" | "query" | "get" | "html" | "styles" | "highlight" | "hide-highlight"
        | "inspect"] => SensitiveRead,
        ["devtools", "console", "list" | "errors" | "tail"] => SensitiveRead,
        ["devtools", "storage", "list" | "get"] => SensitiveRead,
        ["devtools", "wait", "page" | "console" | "network" | "dom"] => SensitiveRead,
        ["devtools", "cdp", "list"] => SensitiveRead,
        ["replay", "group", "list"] => SensitiveRead,
        ["replay", "request", "list" | "get"] => SensitiveRead,
        ["replay", "history", "list"] => SensitiveRead,
        ["replay", "stats"] => SensitiveRead,
        ["workers", "list" | "modes" | "status"] => SensitiveRead,
        ["workers", "jobs", "list" | "get" | "events" | "artifacts" | "artifact"] => SensitiveRead,
        ["notify", "list" | "unread"] => SensitiveRead,
        ["diagnostics", "all" | "process-resolver" | "workers"] => SensitiveRead,
        ["browser", "tabs" | "extract-content" | "storage" | "screenshot" | "profiles" | "history"
        | "state" | "downloads" | "cookies" | "console" | "network" | "network-detail"
        | "inspect-style"] => SensitiveRead,
        ["computer", "apps" | "windows" | "state" | "screenshot" | "clipboard-get"] => {
            SensitiveRead
        }
        ["metrics", "summary" | "apps" | "hosts" | "history"] => SensitiveRead,
        ["sync", "status"] => SensitiveRead,
        ["agent", "list" | "status" | "result" | "logs" | "wait" | "sessions" | "devices" | "workspaces"] => {
            SensitiveRead
        }
        ["agent", "sessions", "read"] => SensitiveRead,
        ["agent", "schedule", "list" | "get" | "logs"] => SensitiveRead,
        ["agent", "followups", "recommend"] => SensitiveRead,
        ["agent", "mailbox" | "report"] => Mailbox,
        ["agent", "skills", "list" | "get"] => SensitiveRead,
        ["client", "target", "list" | "show"] => SensitiveRead,
        ["plugin", "rollback" | "restore"] => Restore,
        ["import"] => Restore,
        ["plugin", "list"] => PluginList,
        ["plugin", "space" | "mount" | "unmount" | "jobs" | "events"] => Permission,
        ["plugin", "space", "list" | "role" | "unrole" | "assign" | "remove" | "bind" | "confirm" | "unbind"
        | "override"] => Permission,
        ["plugin", "jobs", "grant" | "revoke" | "approve" | "undelegate"] => Permission,
        ["plugin", "events", "subscribe" | "unsubscribe"] => Permission,
        ["device" | "policy" | "whitelist" | "admin" | "setting"] => Permission,
        ["device", "advertise" | "bonjour" | "add" | "update" | "enable" | "disable" | "delete" | "allow"
        | "revoke"] => Permission,
        ["policy", "private-network" | "stats" | "show" | "history" | "validate" | "diff" | "publish"
        | "rollback" | "explain" | "put"] => Permission,
        ["policy", "private-network", "show" | "apply" | "enable" | "disable"] => Permission,
        ["whitelist", "list" | "add" | "remove" | "allow-lan" | "status" | "mode" | "pending" | "approve"
        | "reject" | "clear-pending" | "add-temporary" | "remove-temporary"] => Permission,
        ["admin", "remote" | "revoke-all"] => Permission,
        ["admin", "remote", "enable" | "disable"] => Permission,
        ["notify", "client-trust"] => Permission,
        ["computer", "approve-app" | "deny-app" | "clear-app-approval"] => Permission,
        ["setting", "shell" | "grant"] => Permission,
        ["setting", "shell", "list" | "show" | "apply" | "profile" | "policy"] => Permission,
        ["setting", "shell", "profile", "add" | "delete" | "enable" | "disable"] => Permission,
        ["setting", "shell", "policy", "add" | "update" | "delete" | "enable" | "disable"] => {
            Permission
        }
        ["setting", "grant", "list" | "update" | "revoke"] => Permission,
        ["remote", "computer", "approve-app" | "deny-app" | "clear-app-approval"] => Permission,
        ["agent", "security"] => Permission,
        ["agent", "security", "status" | "configure" | "bind" | "revoke" | "pending" | "approve" | "reject" | "audit"] => {
            Permission
        }
        ["plugin", "skills"] => PluginSkills,
        ["plugin", "describe"] => PluginDescribe,
        ["plugin", "create" | "enable" | "disable"] => Config,
        ["port" | "value" | "config" | "install-skill" | "install-mcp" | "keep-awake"] => Config,
        ["port", "bind" | "list" | "show" | "active" | "update"] => Config,
        ["value", "add" | "update" | "import"] => Config,
        ["config", "set" | "add" | "remove" | "disconnect" | "disconnect-by-app" | "performance"
        | "websocket"] => Config,
        ["keep-awake", "status" | "on" | "off" | "mode"] => Config,
        ["keep-awake", "mode", "set" | "get"] => Config,
        ["agent", "skills"] => Config,
        ["agent", "skills", "add" | "update" | "validate"] => Config,
        ["client", "target"] => Config,
        ["client", "target", "rename"] => Config,
        ["plugin", "uninstall"] => PluginUninstall,
        ["plugin", "approval"] => PluginApproval,
        ["plugin", "approval", "preview" | "request" | "list" | "approve" | "reject" | "cancel" | "execute" | "undo"] => {
            PluginApproval
        }
        ["plugin", "jobs", "cancel"] => TaskManage,
        ["workers" | "agent"] => TaskManage,
        ["workers", "start" | "restart" | "jobs"] => TaskManage,
        ["workers", "jobs", "cancel"] => TaskManage,
        ["agent", "guide" | "archive" | "adopt" | "followups"] => TaskManage,
        ["agent", "followups", "set"] => TaskManage,
        ["plugin", "run"] => PluginRun,
        ["status" | "completions" | "version-check"] => AdminRead,
        ["browser", "status"] => AdminRead,
        ["computer", "status"] => AdminRead,
        ["rule" | "group"] => Rules,
        ["rule", "list" | "active" | "add" | "update" | "enable" | "disable" | "show" | "verify"
        | "sync" | "rename" | "reorder" | "validate" | "share-env"] => Rules,
        ["rule", "share-env", "status" | "exit"] => Rules,
        ["group", "list" | "show" | "rule"] => Rules,
        ["group", "rule", "list" | "show" | "add" | "update" | "enable" | "disable"] => Rules,
        ["devtools", "rules"] => Rules,
        ["devtools", "rules", "list" | "check" | "enable" | "disable"] => Rules,
        ["rule", "delete"] => Delete,
        ["group", "rule", "delete"] => Delete,
        ["port", "destroy"] => Delete,
        ["value", "delete"] => Delete,
        ["script", "delete"] => Delete,
        ["config", "reset" | "clear-cache"] => Delete,
        ["devtools", "storage", "delete"] => Delete,
        ["replay", "group", "delete"] => Delete,
        ["replay", "request", "delete"] => Delete,
        ["replay", "history", "delete" | "clear"] => Delete,
        ["agent", "delete"] => Delete,
        ["agent", "schedule", "delete"] => Delete,
        ["agent", "skills", "delete"] => Delete,
        ["client", "target", "remove"] => Delete,
        ["rule", "test"] => Script,
        ["script" | "repl"] => Script,
        ["script", "add" | "update" | "run" | "rename"] => Script,
        ["devtools", "eval"] => Script,
        ["browser", "eval"] => Script,
        ["remote", "browser", "eval"] => Script,
        ["remote", "repl"] => Script,
        ["vpn"] => Vpn,
        ["vpn", "manage" | "open" | "pair" | "list" | "remove" | "state" | "save" | "start" | "switch"
        | "service" | "check" | "import" | "probe" | "connect" | "preview" | "rules" | "status"
        | "metrics" | "peers" | "services" | "dashboard" | "reconnect" | "disconnect"] => Vpn,
        ["vpn", "rules", "status" | "refresh" | "rule" | "node" | "select" | "test"] => Vpn,
        ["ca"] => Ca,
        ["ca", "install" | "generate" | "export" | "info" | "trust-probe" | "mobile-devices"] => Ca,
        ["ca", "trust-probe", "list" | "create" | "get"] => Ca,
        ["ca", "mobile-devices", "list" | "session"] => Ca,
        ["cli-proxy" | "system-proxy"] => Proxy,
        ["cli-proxy", "enable" | "disable"] => Proxy,
        ["system-proxy", "status" | "doctor" | "recovery-policy" | "enable" | "disable" | "launchd"
        | "lifecycle-helper" | "cleanup" | "repair-lock" | "cleanup-daemon"] => Proxy,
        ["system-proxy", "launchd", "status" | "install" | "uninstall"] => Proxy,
        ["upgrade" | "app" | "self-update" | "windows-upgrade-handoff"] => Upgrade,
        ["app", "install" | "uninstall" | "upgrade"] => Upgrade,
        ["client" | "browser" | "computer" | "remote"] => RemoteExec,
        ["traffic", "replay"] => RemoteExec,
        ["devtools", "network", "replay"] => RemoteExec,
        ["devtools", "storage", "set"] => RemoteExec,
        ["devtools", "cdp", "call"] => RemoteExec,
        ["replay", "exec"] => RemoteExec,
        ["replay", "request", "run"] => RemoteExec,
        ["browser", "claim-tab" | "release-tab" | "close-tab" | "set-value" | "select-text"
        | "select-option" | "batch" | "cdp" | "launch" | "finalize-tabs" | "open-tab"
        | "activate-tab" | "navigate" | "back" | "forward" | "reload" | "set-viewport"
        | "click" | "type-text" | "hover" | "drag" | "upload-file" | "handle-dialog"
        | "wait-for" | "wait-for-response" | "press-key" | "scroll" | "diagnose" | "perf"
        | "emulate"] => RemoteExec,
        ["computer", "activate"
        | "launch-app"
        | "mouse-move"
        | "window-manage"
        | "click"
        | "set-value"
        | "perform-action"
        | "perform-secondary-action"
        | "select-text"
        | "type-text"
        | "press-key"
        | "key-down"
        | "key-up"
        | "scroll"
        | "drag"
        | "drag-start"
        | "drag-move"
        | "drag-end"
        | "clipboard-set"
        | "paste"
        | "batch"
        | "abort"] => RemoteExec,
        ["remote", "conn" | "file" | "traffic" | "exec" | "run" | "job" | "keep-awake" | "computer"
        | "browser" | "setup" | "doctor" | "browser-host"] => RemoteExec,
        ["remote", "conn", "up" | "down" | "status"] => RemoteExec,
        ["remote", "file", "read" | "read-many" | "scratch-dir" | "list" | "stat" | "glob" | "find" | "hash"
        | "outline" | "write" | "edit" | "mkdir" | "move" | "delete" | "patch" | "upload"] => {
            RemoteExec
        }
        ["remote", "traffic", "list" | "get" | "search"] => RemoteExec,
        ["remote", "job", "list" | "status" | "logs" | "watch"] => RemoteExec,
        ["remote", "keep-awake", "status" | "on" | "off" | "mode"] => RemoteExec,
        ["remote", "keep-awake", "mode", "set" | "get"] => RemoteExec,
        ["remote", "computer", "status"
        | "apps"
        | "windows"
        | "state"
        | "screenshot"
        | "activate"
        | "launch-app"
        | "mouse-move"
        | "window-manage"
        | "click"
        | "set-value"
        | "perform-action"
        | "perform-secondary-action"
        | "select-text"
        | "type-text"
        | "press-key"
        | "key-down"
        | "key-up"
        | "scroll"
        | "drag"
        | "drag-start"
        | "drag-move"
        | "drag-end"
        | "clipboard-get"
        | "clipboard-set"
        | "paste"
        | "batch"
        | "abort"] => RemoteExec,
        ["remote", "browser", "status" | "tabs" | "claim-tab" | "release-tab" | "close-tab" | "extract-content"
        | "storage" | "screenshot" | "set-value" | "select-text" | "select-option" | "batch"
        | "cdp" | "launch" | "profiles" | "finalize-tabs" | "open-tab" | "activate-tab"
        | "navigate" | "back" | "forward" | "history" | "reload" | "set-viewport" | "state"
        | "downloads" | "cookies" | "click" | "type-text" | "hover" | "drag" | "upload-file"
        | "handle-dialog" | "wait-for" | "wait-for-response" | "press-key" | "scroll"
        | "console" | "network" | "network-detail" | "inspect-style" | "diagnose" | "perf"
        | "emulate"] => RemoteExec,
        ["agent", "run" | "spawn" | "retry" | "external-runner-worker"] => RemoteExec,
        ["agent", "skills", "test"] => RemoteExec,
        ["traffic"] => TrafficList,
        ["traffic", "list"] => TrafficList,
        ["traffic", "get" | "frames"] => TrafficContent,
        ["capture" | "breakpoint"] => TrafficContent,
        ["capture", "wait"] => TrafficContent,
        ["devtools", "network"] => TrafficContent,
        ["devtools", "network", "list" | "get" | "tail"] => TrafficContent,
        ["breakpoint", "status" | "enable" | "disable" | "config" | "pending" | "wait" | "resume"] => {
            TrafficContent
        }
        ["traffic", "search"] => Search,
        ["search"] => Search,
        ["traffic", "clear"] => TrafficClear,
        ["replay" | "notify"] => AdminWrite,
        ["replay", "import-curl" | "group" | "request" | "history"] => AdminWrite,
        ["replay", "group", "add" | "rename"] => AdminWrite,
        ["replay", "request", "save"] => AdminWrite,
        ["notify", "read" | "read-all"] => AdminWrite,
        ["workers", "stop"] => TaskStop,
        ["agent", "stop"] => TaskStop,
        ["mcp"] => Mcp,
        ["remote", "mcp"] => Mcp,
        ["im"] => Provider,
        ["agent", "send" | "ask" | "answer"] => MessageSend,
        ["agent", "mailbox", "list" | "read" | "send" | "ack"] => Mailbox,
        ["agent", "schedule"] => Schedule,
        ["agent", "schedule", "preview" | "add" | "update" | "pause" | "resume" | "run"] => {
            Schedule
        }
        _ => Unknown,
    }
}

pub(crate) fn tool(name: &str) -> Operation {
    match name {
        "list_devices"
        | "computer_apps"
        | "computer_windows"
        | "computer_state"
        | "computer_screenshot"
        | "computer_clipboard_get"
        | "browser_tabs"
        | "browser_profiles"
        | "browser_history"
        | "browser_state"
        | "browser_extract_content"
        | "browser_downloads"
        | "browser_cookies"
        | "browser_storage"
        | "browser_screenshot"
        | "browser_console"
        | "browser_network"
        | "browser_network_detail"
        | "browser_inspect_style" => SensitiveRead,
        "automation_repl" | "browser_eval" => Script,
        "automation_docs" | "computer_status" | "browser_status" => AdminRead,
        "remote_file"
        | "remote_exec"
        | "remote_job"
        | "computer_activate"
        | "computer_launch_app"
        | "computer_mouse_move"
        | "computer_window_manage"
        | "computer_click"
        | "computer_set_value"
        | "computer_perform_action"
        | "computer_perform_secondary_action"
        | "computer_select_text"
        | "computer_type_text"
        | "computer_press_key"
        | "computer_key_down"
        | "computer_key_up"
        | "computer_scroll"
        | "computer_drag"
        | "computer_drag_start"
        | "computer_drag_move"
        | "computer_drag_end"
        | "computer_clipboard_set"
        | "computer_paste"
        | "computer_batch"
        | "computer_abort"
        | "browser_launch"
        | "browser_claim_tab"
        | "browser_release_tab"
        | "browser_finalize_tabs"
        | "browser_open_tab"
        | "browser_close_tab"
        | "browser_activate_tab"
        | "browser_navigate"
        | "browser_back"
        | "browser_forward"
        | "browser_reload"
        | "browser_set_viewport"
        | "browser_click"
        | "browser_type_text"
        | "browser_select_text"
        | "browser_set_value"
        | "browser_hover"
        | "browser_drag"
        | "browser_select_option"
        | "browser_upload_file"
        | "browser_handle_dialog"
        | "browser_wait_for"
        | "browser_wait_for_response"
        | "browser_diagnose"
        | "browser_perf"
        | "browser_emulate"
        | "browser_press_key"
        | "browser_scroll"
        | "browser_batch"
        | "browser_cdp" => RemoteExec,
        "computer_approve_app" | "computer_deny_app" | "computer_clear_app_approval" => Permission,
        "browser_print_pdf" => Export,
        _ => Unknown,
    }
}
