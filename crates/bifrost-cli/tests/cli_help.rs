use bifrost_cli::cli::Cli;
use clap::CommandFactory;

fn run_help(args: &[&str]) -> String {
    let mut argv = Vec::with_capacity(args.len() + 2);
    argv.push("bifrost");
    argv.extend(args.iter().copied());
    argv.push("--help");

    let mut cmd = Cli::command();
    let err = cmd
        .try_get_matches_from_mut(argv)
        .expect_err("--help should short-circuit with rendered help");
    err.render().ansi().to_string()
}

#[test]
fn search_entrypoints_validate_advanced_filters_consistently() {
    for prefix in [
        vec!["search"],
        vec!["traffic", "search"],
        vec!["remote", "traffic", "search"],
    ] {
        for (flag, value, valid) in [
            ("--req-json", "$[0].id=42", true),
            ("--res-json", "$=null", true),
            ("--req-json", "$..id=42", false),
            ("--res-json", "$.id", false),
            ("--req-header-eq", "X-Token=A=B", true),
            ("--res-header-eq", "=bad", false),
            ("--since", "2026-09-11T00:00:00Z", true),
            ("--until", "yesterday", false),
            ("--latest", "1.5h", true),
            ("--latest", "-1s", false),
        ] {
            let mut args = vec!["bifrost"];
            args.extend(prefix.iter().copied());
            args.extend(["needle", flag, value]);
            assert_eq!(
                Cli::command().try_get_matches_from(args).is_ok(),
                valid,
                "{prefix:?} {flag} {value}"
            );
        }
    }
}

#[test]
fn root_help_is_short_and_links_to_docs() {
    let help = run_help(&[]);

    for removed in &[
        "SUBCOMMAND REFERENCE",
        "RULE TEMPLATE VARIABLES",
        "RULES QUICK START",
        "COMMAND SHORTCUTS",
    ] {
        assert!(
            !help.contains(removed),
            "root help should not contain the old long reference section: {removed}"
        );
    }

    for link in &[
        "https://github.com/bifrost-proxy/bifrost/tree/main/docs",
        "https://github.com/bifrost-proxy/bifrost/blob/main/docs/cli-quick-start.md",
        "https://github.com/bifrost-proxy/bifrost/blob/main/docs/cli.md",
        "https://github.com/bifrost-proxy/bifrost/blob/main/docs/getting-started.md",
        "https://github.com/bifrost-proxy/bifrost/blob/main/docs/rule.md",
        "https://github.com/bifrost-proxy/bifrost/blob/main/docs/operation.md",
        "https://github.com/bifrost-proxy/bifrost/blob/main/docs/pattern.md",
        "https://github.com/bifrost-proxy/bifrost/blob/main/docs/rules/README.md",
    ] {
        assert!(help.contains(link), "root help should link to {link}");
    }

    assert!(
        help.contains("Use 'bifrost <command> -h'"),
        "root help should direct users to subcommand help"
    );
}

#[test]
fn agent_guide_help_exposes_live_turn_arguments() {
    let help = run_help(&["agent", "guide"]);

    assert!(help.contains("Guide an active Codex or Traex runner turn"));
    assert!(help.contains("--session"));
    assert!(help.contains("Guidance message to append to the active turn"));
    assert!(help.contains("--json"));
}

#[test]
fn port_help_explains_multi_port_model() {
    let help = run_help(&["port"]);
    for snippet in &[
        "Multi-port model",
        "main proxy port keeps using the normal enabled-rule view",
        "Each temporary port uses the global Default rule plus the refs passed via `bind` or `update`",
        "Bind one or more temporary ports with `port bind`",
        "Replace a port's bound rule refs with `port update`",
        "destroy",
    ] {
        assert!(
            help.contains(snippet),
            "port help should contain '{snippet}'"
        );
    }
}

#[test]
fn port_bind_help_lists_all_rule_sources() {
    let help = run_help(&["port", "bind"]);
    for snippet in &[
        "At least one of the following must be provided",
        "--rule",
        "--group-rule",
        "--rule-file",
        "--rule-text",
        "Use `--port 0` to let Bifrost allocate a free port automatically",
    ] {
        assert!(
            help.contains(snippet),
            "port bind help should contain '{snippet}'"
        );
    }
}

#[test]
fn port_update_help_lists_all_rule_sources() {
    let help = run_help(&["port", "update"]);
    for snippet in &[
        "Replace the explicit rule refs for a temporary proxy port",
        "main proxy process",
        "The main port and other",
        "temporary ports are not affected",
        "--rule, --group-rule, --rule-file, --rule-text",
    ] {
        assert!(
            help.contains(snippet),
            "port update help should contain '{snippet}'"
        );
    }
}

#[test]
fn start_all_options_parse() {
    let help = run_help(&["start"]);
    for opt in &[
        "--port",
        "--host",
        "--socks5-port",
        "--daemon",
        "--skip-cert-check",
        "--access-mode",
        "--whitelist",
        "--allow-lan",
        "--proxy-user",
        "--intercept",
        "--no-intercept",
        "--intercept-exclude",
        "--intercept-include",
        "--app-intercept-exclude",
        "--app-intercept-include",
        "--unsafe-ssl",
        "--no-disconnect-on-config-change",
        "--rules",
        "--rules-file",
        "--system-proxy",
        "--proxy-bypass",
        "--cli-proxy",
        "--cli-proxy-no-proxy",
    ] {
        assert!(help.contains(opt), "start help should contain '{opt}'");
    }
}

#[test]
fn cli_proxy_help_exposes_enable_disable_shell_and_ca_options() {
    let help = run_help(&["cli-proxy"]);
    assert!(help.contains("enable"));
    assert!(help.contains("disable"));

    let enable_help = run_help(&["cli-proxy", "enable"]);
    for option in [
        "--host",
        "--port",
        "--no-proxy",
        "--shell",
        "--ca-file",
        "--ca-dir",
    ] {
        assert!(enable_help.contains(option), "missing {option}");
    }
    for shell in ["bash", "zsh", "fish", "powershell"] {
        assert!(enable_help.contains(shell), "missing shell {shell}");
    }
}

#[test]
fn search_all_options_parse() {
    let help = run_help(&["search"]);
    for opt in &[
        "--interactive",
        "--limit",
        "--format",
        "--url",
        "--headers",
        "--body",
        "--req-header",
        "--res-header",
        "--req-body",
        "--res-body",
        "--status",
        "--method",
        "--host",
        "--path",
        "--protocol",
        "--content-type",
        "--domain",
        "--no-color",
        "--max-scan",
        "--max-results",
    ] {
        assert!(help.contains(opt), "search help should contain '{opt}'");
    }
}

#[test]
fn traffic_list_all_options_parse() {
    let help = run_help(&["traffic", "list"]);
    for opt in &[
        "--limit",
        "--cursor",
        "--direction",
        "--method",
        "--status",
        "--status-min",
        "--status-max",
        "--protocol",
        "--host",
        "--url",
        "--path",
        "--content-type",
        "--client-ip",
        "--client-app",
        "--listener-port",
        "--proxy-port",
        "--has-rule-hit",
        "--is-websocket",
        "--is-sse",
        "--is-tunnel",
        "--format",
        "--no-color",
    ] {
        assert!(
            help.contains(opt),
            "traffic list help should contain '{opt}'"
        );
    }
}

#[test]
fn traffic_search_help_lists_listener_port_filter() {
    let help = run_help(&["traffic", "search"]);
    assert!(
        help.contains("--listener-port"),
        "traffic search help should list listener port filter"
    );
    assert!(
        help.contains("--proxy-port"),
        "traffic search help should list proxy-port alias"
    );
}

#[test]
fn im_help_lists_feishu_p0_p1_subcommands() {
    let help = run_help(&["im"]);
    for sub in &[
        "provider", "send", "recall", "edit", "reaction", "read", "pin", "chat", "media",
        "forward", "history", "messages",
    ] {
        assert!(help.contains(sub), "im help should list '{sub}'");
    }
    assert!(
        help.contains("LOCAL gateway message logs"),
        "im help should distinguish local messages log from remote history"
    );
}

#[test]
fn devtools_help_exposes_agent_subcommands_and_global_flags() {
    let help = run_help(&["devtools"]);
    for expected in [
        "status",
        "doctor",
        "pages",
        "page",
        "rules",
        "diagnose",
        "snapshot",
        "dom",
        "console",
        "network",
        "storage",
        "eval",
        "audit",
        "wait",
        "watch",
        "cdp",
        "--page",
        "--tab",
        "--format",
        "--fresh",
        "--timeout",
    ] {
        assert!(
            help.contains(expected),
            "devtools --help should contain {expected}"
        );
    }
    let alias_help = run_help(&["dt"]);
    assert!(alias_help.contains("diagnose"));
}

#[test]
fn full_cli_suite_exposes_agent_oriented_subcommands_and_device_flag() {
    let root = run_help(&[]);
    assert!(
        root.contains("--device"),
        "root --help should expose --device"
    );

    let bp = run_help(&["breakpoint"]);
    for expected in [
        "status", "enable", "disable", "config", "pending", "wait", "resume", "--device", "--json",
    ] {
        assert!(
            bp.contains(expected),
            "breakpoint --help should contain {expected}"
        );
    }
    assert!(run_help(&["bp"]).contains("pending"));

    let rp = run_help(&["replay"]);
    for expected in [
        "exec",
        "import-curl",
        "group",
        "request",
        "history",
        "stats",
        "--device",
        "--json",
    ] {
        assert!(
            rp.contains(expected),
            "replay --help should contain {expected}"
        );
    }
    assert!(run_help(&["rp"]).contains("import-curl"));

    let workers = run_help(&["workers"]);
    for expected in [
        "list", "modes", "status", "start", "stop", "restart", "jobs", "--device", "--json",
    ] {
        assert!(
            workers.contains(expected),
            "workers --help should contain {expected}"
        );
    }

    let notify = run_help(&["notify"]);
    for expected in [
        "list",
        "unread",
        "client-trust",
        "read",
        "read-all",
        "--device",
        "--json",
    ] {
        assert!(
            notify.contains(expected),
            "notify --help should contain {expected}"
        );
    }
    assert!(run_help(&["notifications"]).contains("client-trust"));

    let diag = run_help(&["diagnostics"]);
    for expected in ["all", "process-resolver", "workers", "--device", "--json"] {
        assert!(
            diag.contains(expected),
            "diagnostics --help should contain {expected}"
        );
    }
    assert!(run_help(&["diag"]).contains("process-resolver"));

    assert!(run_help(&["traffic"]).contains("frames"));
    let frames = run_help(&["traffic", "frames"]);
    for expected in [
        "--frame-id",
        "--after",
        "--limit",
        "--direction",
        "--opcode",
        "--json",
    ] {
        assert!(
            frames.contains(expected),
            "traffic frames --help should contain {expected}"
        );
    }

    let rule_help = run_help(&["rule"]);
    for expected in ["validate", "test", "share-env"] {
        assert!(
            rule_help.contains(expected),
            "rule --help should contain {expected}"
        );
    }
    assert!(run_help(&["rule", "list"]).contains("--json"));
    assert!(run_help(&["rule", "active"]).contains("--json"));
    assert!(run_help(&["rule", "show"]).contains("--json"));

    assert!(run_help(&["value", "list"]).contains("--json"));
    assert!(run_help(&["value", "show"]).contains("--json"));

    assert!(run_help(&["script", "list"]).contains("--json"));
    assert!(run_help(&["script", "show"]).contains("--json"));
    let script_run = run_help(&["script", "run"]);
    for expected in ["--traffic-id", "--input-file", "--json"] {
        assert!(
            script_run.contains(expected),
            "script run --help should contain {expected}"
        );
    }

    assert!(run_help(&["ca"]).contains("trust-probe"));
    assert!(run_help(&["ca"]).contains("mobile-devices"));
    assert!(run_help(&["ca", "info"]).contains("--json"));
    assert!(run_help(&["group", "list"]).contains("--json"));
    assert!(run_help(&["group", "show"]).contains("--json"));
    assert!(run_help(&["group", "rule", "list"]).contains("--json"));
    assert!(run_help(&["group", "rule", "show"]).contains("--json"));
    assert!(run_help(&["port", "list"]).contains("--json"));
    assert!(run_help(&["port", "show"]).contains("--json"));
    assert!(run_help(&["port", "active"]).contains("--json"));
    assert!(run_help(&["agent"]).contains("skills"));
    assert!(run_help(&["devtools", "storage", "list"]).contains("--redact"));
}
