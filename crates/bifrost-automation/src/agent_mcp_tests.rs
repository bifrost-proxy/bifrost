use super::*;
use std::sync::Mutex;
use tempfile::tempdir;

static AGENT_ENV_LOCK: Mutex<()> = Mutex::new(());

struct ScopedEnv {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl ScopedEnv {
    fn set(key: &'static str, value: impl AsRef<OsStr>) -> Self {
        let prev = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, prev }
    }
}

impl Drop for ScopedEnv {
    fn drop(&mut self) {
        if let Some(prev) = &self.prev {
            std::env::set_var(self.key, prev);
        } else {
            std::env::remove_var(self.key);
        }
    }
}

#[test]
fn parses_agent_selectors_and_validates_modes() {
    let (all, explicit) = parse_agent_selectors(&["all".to_string()]).unwrap();
    assert!(explicit);
    assert_eq!(all.len(), AgentKind::ALL.len());

    let (subset, explicit) = parse_agent_selectors(&[
        "codex,traecli".to_string(),
        "claude".to_string(),
        "trae-ide".to_string(),
        "trae-cn".to_string(),
        "cursor".to_string(),
        "open-code".to_string(),
        " , ".to_string(),
    ])
    .unwrap();
    assert!(explicit);
    assert_eq!(subset.len(), AgentKind::ALL.len());

    let (empty, explicit) = parse_agent_selectors(&[]).unwrap();
    assert!(!explicit);
    assert!(empty.is_empty());

    assert!(parse_agent_selectors(&["unknown-agent".to_string()]).is_err());
    assert_eq!(validate_mcp_mode("REPL").unwrap(), "repl");
    assert_eq!(validate_mcp_mode("full").unwrap(), "full");
    assert!(validate_mcp_mode("bogus").is_err());

    assert_eq!(
        serde_json::to_value(AgentKind::OpenCode).unwrap(),
        json!("opencode")
    );
    assert_eq!(
        serde_json::to_value(AgentKind::ClaudeCode).unwrap(),
        json!("claude-code")
    );

    let defaults = AgentMcpApplyOptions::default();
    assert_eq!(defaults.mode, "repl");
    assert!(!defaults.bifrost_bin.is_empty());
}

#[test]
fn toml_install_update_idempotent_and_uninstall_preserve_comments_and_other_servers() {
    let home = tempdir().unwrap();
    let codex_dir = home.path().join(".codex");
    fs::create_dir_all(&codex_dir).unwrap();
    let codex_cfg = codex_dir.join("config.toml");
    let original = r#"# User top comment
model = "gpt-5"

# Keep my existing MCP server!
[mcp_servers.github]
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
"#;
    fs::write(&codex_cfg, original).unwrap();

    let trae_dir = home.path().join(".trae");
    fs::create_dir_all(&trae_dir).unwrap();
    let traex_cfg = trae_dir.join("traecli.toml");
    fs::write(&traex_cfg, "# TraeX config\nprofile = \"default\"\n").unwrap();

    // Dry-run does not modify files.
    let dry_report = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/usr/local/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: true,
        },
    )
    .unwrap();
    assert_eq!(dry_report.results.len(), 2);
    assert!(dry_report
        .results
        .iter()
        .all(|r| r.action == "would_install" && r.changed));
    assert_eq!(fs::read_to_string(&codex_cfg).unwrap(), original);
    assert!(format_agent_mcp_apply_report(&dry_report).contains("[DRY-RUN]"));

    // Actual install merges cleanly into Codex & TraeX.
    let install_report = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/usr/local/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: false,
        },
    )
    .unwrap();
    assert_eq!(install_report.results.len(), 2);
    assert!(install_report
        .results
        .iter()
        .all(|r| r.action == "installed" && r.changed && r.registered));
    assert!(format_agent_mcp_apply_report(&install_report).contains("[OK]"));

    let codex_after = fs::read_to_string(&codex_cfg).unwrap();
    assert!(codex_after.contains("# User top comment"));
    assert!(codex_after.contains("# Keep my existing MCP server!"));
    assert!(codex_after.contains("[mcp_servers.github]"));
    assert!(codex_after.contains("[mcp_servers.bifrost]"));
    assert!(codex_after.contains("command = \"/usr/local/bin/bifrost\""));
    assert!(codex_after.contains("\"repl\""));

    // Second run is strictly idempotent.
    let second = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/usr/local/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(second
        .results
        .iter()
        .all(|r| r.action == "unchanged" && !r.changed));
    assert!(format_agent_mcp_apply_report(&second).contains("[SKIP]"));

    // Dry-run mode switch reports would_update without writing.
    let dry_update = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "full".to_string(),
            bifrost_bin: "/usr/local/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: true,
        },
    )
    .unwrap();
    assert!(dry_update
        .results
        .iter()
        .all(|r| r.action == "would_update" && r.changed));

    // Switching mode updates cleanly.
    let full_report = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "full".to_string(),
            bifrost_bin: "/usr/local/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(full_report
        .results
        .iter()
        .all(|r| r.action == "updated" && r.changed));
    let codex_status = full_report
        .agents
        .iter()
        .find(|a| a.id == AgentKind::Codex)
        .unwrap();
    assert_eq!(codex_status.mode.as_deref(), Some("full"));

    // Uninstall dry-run preserves file; real uninstall removes only bifrost.
    let uninstall_dry = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/usr/local/bin/bifrost".to_string(),
            uninstall: true,
            dry_run: true,
        },
    )
    .unwrap();
    assert!(uninstall_dry
        .results
        .iter()
        .all(|r| r.action == "would_uninstall" && r.changed));
    assert!(format_agent_mcp_apply_report(&uninstall_dry).contains("Dry-run: Uninstall"));

    let uninstalled = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/usr/local/bin/bifrost".to_string(),
            uninstall: true,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(uninstalled
        .results
        .iter()
        .all(|r| r.action == "uninstalled" && r.changed && !r.registered));
    assert!(format_agent_mcp_apply_report(&uninstalled).contains("Uninstall Bifrost MCP"));

    let codex_removed = fs::read_to_string(&codex_cfg).unwrap();
    assert!(codex_removed.contains("# User top comment"));
    assert!(codex_removed.contains("[mcp_servers.github]"));
    assert!(!codex_removed.contains("mcp_servers.bifrost"));

    // Second uninstall is idempotent.
    let uninstall_again = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/usr/local/bin/bifrost".to_string(),
            uninstall: true,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(uninstall_again
        .results
        .iter()
        .all(|r| r.action == "not_registered" && !r.changed));
}

#[test]
fn json_agents_merge_update_uninstall_and_preserve_unrelated_fields() {
    let home = tempdir().unwrap();

    // Seed existing configs for Claude Code, Cursor, TRAE IDE, TRAE CN, and OpenCode.
    fs::write(
        home.path().join(".claude.json"),
        "\u{feff}{\"theme\":\"dark\",\"mcpServers\":{\"keep\":{\"command\":\"node\",\"args\":[\"a.js\"]}}}",
    )
    .unwrap();
    fs::create_dir_all(home.path().join(".cursor")).unwrap();
    fs::write(
        home.path().join(".cursor/mcp.json"),
        r#"{"mcpServers":{"other":{"command":"uvx","args":["mcp-server"]}}}"#,
    )
    .unwrap();
    fs::create_dir_all(home.path().join(".trae")).unwrap();
    fs::write(home.path().join(".trae/mcp.json"), "").unwrap();
    fs::create_dir_all(home.path().join(".trae-cn")).unwrap();
    fs::create_dir_all(home.path().join(".config/opencode")).unwrap();
    fs::write(
        home.path().join(".config/opencode/opencode.json"),
        r#"{"$schema":"https://opencode.ai/config.json","mcp":{"existing":{"type":"local","command":["echo","hi"]}}}"#,
    )
    .unwrap();

    let report = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/opt/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: false,
        },
    )
    .unwrap();

    assert_eq!(report.results.len(), 5);
    assert!(report
        .results
        .iter()
        .all(|r| r.action == "installed" && r.changed && r.registered));

    // Verify Claude Code preserves unrelated keys and sets stdio type.
    let claude_json: Value =
        serde_json::from_str(&fs::read_to_string(home.path().join(".claude.json")).unwrap())
            .unwrap();
    assert_eq!(claude_json["theme"], "dark");
    assert_eq!(claude_json["mcpServers"]["keep"]["command"], "node");
    assert_eq!(claude_json["mcpServers"]["bifrost"]["type"], "stdio");
    assert_eq!(
        claude_json["mcpServers"]["bifrost"]["command"],
        "/opt/bin/bifrost"
    );
    assert_eq!(
        claude_json["mcpServers"]["bifrost"]["args"],
        json!(["mcp", "--mode", "repl"])
    );

    // Verify OpenCode uses `mcp.bifrost` with array command + local type + enabled=true.
    let opencode_json: Value = serde_json::from_str(
        &fs::read_to_string(home.path().join(".config/opencode/opencode.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(opencode_json["$schema"], "https://opencode.ai/config.json");
    assert!(opencode_json["mcp"]["existing"].is_object());
    assert_eq!(opencode_json["mcp"]["bifrost"]["type"], "local");
    assert_eq!(opencode_json["mcp"]["bifrost"]["enabled"], true);
    assert_eq!(
        opencode_json["mcp"]["bifrost"]["command"],
        json!(["/opt/bin/bifrost", "mcp", "--mode", "repl"])
    );

    // Idempotent second pass + mode update on JSON agents.
    let unchanged = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/opt/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(unchanged
        .results
        .iter()
        .all(|r| r.action == "unchanged" && !r.changed));

    let updated = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "full".to_string(),
            bifrost_bin: "/opt/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(updated
        .results
        .iter()
        .all(|r| r.action == "updated" && r.changed));

    // Probe status detects OpenCode & Claude Code cleanly.
    let probed = probe_local_agents_in(home.path(), None);
    let oc = probed.iter().find(|a| a.id == AgentKind::OpenCode).unwrap();
    assert!(oc.detected && oc.registered);
    assert_eq!(oc.command.as_deref(), Some("/opt/bin/bifrost"));
    assert_eq!(oc.args, vec!["mcp", "--mode", "full"]);
    assert_eq!(oc.mode.as_deref(), Some("full"));

    // Uninstall preserves unrelated keys across all JSON configs.
    let uninstalled = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/opt/bin/bifrost".to_string(),
            uninstall: true,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(uninstalled
        .results
        .iter()
        .all(|r| r.action == "uninstalled" && r.changed));

    let claude_after: Value =
        serde_json::from_str(&fs::read_to_string(home.path().join(".claude.json")).unwrap())
            .unwrap();
    assert_eq!(claude_after["theme"], "dark");
    assert!(claude_after["mcpServers"]["keep"].is_object());
    assert!(claude_after["mcpServers"].get("bifrost").is_none());

    let oc_after: Value = serde_json::from_str(
        &fs::read_to_string(home.path().join(".config/opencode/opencode.json")).unwrap(),
    )
    .unwrap();
    assert!(oc_after["mcp"]["existing"].is_object());
    assert!(oc_after["mcp"].get("bifrost").is_none());

    // Second uninstall on JSON configs is idempotent.
    let uninstalled_again = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/opt/bin/bifrost".to_string(),
            uninstall: true,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(uninstalled_again
        .results
        .iter()
        .all(|r| r.action == "not_registered" && !r.changed));
}

#[test]
fn handles_corrupt_configs_type_mismatches_and_env_override() {
    let _guard = AGENT_ENV_LOCK.lock().unwrap();
    let home = tempdir().unwrap();

    // Empty binary path rejected.
    assert!(apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            bifrost_bin: "   ".to_string(),
            ..Default::default()
        }
    )
    .is_err());

    // Empty home: no agents detected; formatting prints helpful tip.
    let empty = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: Vec::new(),
            explicit_selection: false,
            mode: "repl".to_string(),
            bifrost_bin: "/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(empty.results.is_empty());
    let formatted_empty = format_agent_mcp_apply_report(&empty);
    assert!(formatted_empty.contains("No installed local coding agents detected"));

    // Corrupt JSON & TOML configs report per-agent error without overwriting files.
    fs::create_dir_all(home.path().join(".codex")).unwrap();
    fs::write(home.path().join(".codex/config.toml"), "[broken =").unwrap();
    fs::write(home.path().join(".claude.json"), "{not-valid-json").unwrap();
    fs::create_dir_all(home.path().join(".cursor")).unwrap();
    fs::write(
        home.path().join(".cursor/mcp.json"),
        r#"{"mcpServers":"not-an-object"}"#,
    )
    .unwrap();
    fs::create_dir_all(home.path().join(".config/opencode")).unwrap();
    fs::write(
        home.path().join(".config/opencode/opencode.json"),
        r#"{"mcp":{"bifrost":{"command":"/bin/bifrost","args":["mcp","--mode","custom"]}}}"#,
    )
    .unwrap();

    let probed = probe_local_agents_in(home.path(), None);
    assert!(probed
        .iter()
        .find(|a| a.id == AgentKind::Codex)
        .unwrap()
        .error
        .is_some());
    assert!(probed
        .iter()
        .find(|a| a.id == AgentKind::ClaudeCode)
        .unwrap()
        .error
        .is_some());
    let oc = probed.iter().find(|a| a.id == AgentKind::OpenCode).unwrap();
    assert!(oc.registered);
    assert_eq!(oc.mode.as_deref(), Some("custom"));

    let err_report = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: vec![AgentKind::Codex, AgentKind::ClaudeCode, AgentKind::Cursor],
            explicit_selection: true,
            mode: "repl".to_string(),
            bifrost_bin: "/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(err_report
        .results
        .iter()
        .all(|r| r.action == "error" && r.error.is_some()));
    assert_eq!(
        fs::read_to_string(home.path().join(".codex/config.toml")).unwrap(),
        "[broken ="
    );
    assert_eq!(
        fs::read_to_string(home.path().join(".claude.json")).unwrap(),
        "{not-valid-json"
    );
    assert!(format_agent_mcp_apply_report(&err_report).contains("[ERR]"));

    // Uninstall error on corrupt files reports error gracefully.
    let uninstall_err = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: vec![AgentKind::Codex, AgentKind::ClaudeCode],
            explicit_selection: true,
            mode: "repl".to_string(),
            bifrost_bin: "/bin/bifrost".to_string(),
            uninstall: true,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(uninstall_err.results.iter().all(|r| r.action == "error"));

    // Explicit uninstall when config file does not exist returns not_registered cleanly.
    let missing_uninstall = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: vec![AgentKind::TraeCn],
            explicit_selection: true,
            mode: "repl".to_string(),
            bifrost_bin: "/bin/bifrost".to_string(),
            uninstall: true,
            dry_run: false,
        },
    )
    .unwrap();
    assert_eq!(missing_uninstall.results[0].action, "not_registered");
    assert!(!missing_uninstall.results[0].changed);

    // Isolated BIFROST_AGENT_HOME_DIR powers probe_local_agents() and apply_agent_mcp().
    let iso_home = tempdir().unwrap();
    fs::create_dir_all(iso_home.path().join(".codex")).unwrap();
    let _env = ScopedEnv::set(AGENT_HOME_DIR_ENV, iso_home.path().as_os_str());
    assert_eq!(resolve_agent_home_dir().as_deref(), Some(iso_home.path()));
    let via_env = apply_agent_mcp(&AgentMcpApplyOptions {
        agents: Vec::new(),
        explicit_selection: false,
        mode: "repl".to_string(),
        bifrost_bin: "/bin/bifrost".to_string(),
        uninstall: false,
        dry_run: false,
    })
    .unwrap();
    assert_eq!(via_env.results.len(), 1);
    assert_eq!(via_env.results[0].id, AgentKind::Codex);
    assert!(
        probe_local_agents()
            .iter()
            .find(|a| a.id == AgentKind::Codex)
            .unwrap()
            .registered
    );
}

#[test]
fn detects_agents_from_path_env_and_mode_variants() {
    let home = tempdir().unwrap();
    let fake_bin = tempdir().unwrap();
    fs::write(fake_bin.path().join("codex"), "#!/bin/sh\n").unwrap();
    fs::write(fake_bin.path().join("traex"), "#!/bin/sh\n").unwrap();
    fs::write(fake_bin.path().join("opencode"), "#!/bin/sh\n").unwrap();

    let probed = probe_local_agents_in(home.path(), Some(fake_bin.path().as_os_str()));
    assert!(
        probed
            .iter()
            .find(|a| a.id == AgentKind::Codex)
            .unwrap()
            .detected
    );
    assert!(
        probed
            .iter()
            .find(|a| a.id == AgentKind::Traex)
            .unwrap()
            .detected
    );
    assert!(
        probed
            .iter()
            .find(|a| a.id == AgentKind::OpenCode)
            .unwrap()
            .detected
    );
    assert!(
        !probed
            .iter()
            .find(|a| a.id == AgentKind::Cursor)
            .unwrap()
            .detected
    );

    assert_eq!(
        detect_registered_mode(&["mcp".into(), "--mode=repl".into()]),
        "repl"
    );
    assert_eq!(
        detect_registered_mode(&["mcp".into(), "--mode=full".into()]),
        "full"
    );
    assert_eq!(
        detect_registered_mode(&["mcp".into(), "--mode=other".into()]),
        "custom"
    );
    assert_eq!(
        detect_registered_mode(&["mcp".into(), "--mode".into(), "other".into()]),
        "custom"
    );
    assert_eq!(detect_registered_mode(&["mcp".into()]), "full");
}

#[test]
fn handles_bom_toml_strict_toml_args_and_opencode_legacy_migration() {
    let home = tempdir().unwrap();

    // 1. UTF-8 BOM-prefixed TOML installs cleanly with action="installed", changed=true.
    fs::create_dir_all(home.path().join(".codex")).unwrap();
    let codex_cfg = home.path().join(".codex/config.toml");
    fs::write(&codex_cfg, "\u{feff}# BOM header\nmodel = \"o3\"\n").unwrap();

    // 2. Existing TOML with non-string arg must be updated (not misreported as unchanged).
    fs::create_dir_all(home.path().join(".trae")).unwrap();
    let traex_cfg = home.path().join(".trae/traecli.toml");
    fs::write(
        &traex_cfg,
        "[mcp_servers.bifrost]\ncommand = \"/bin/bifrost\"\nargs = [\"mcp\", \"--mode\", \"repl\", 123]\n",
    )
    .unwrap();

    // 3. Legacy OpenCode entry with string command + separate args migrates to array command
    //    and drops stale "args", reporting action="updated", changed=true.
    fs::create_dir_all(home.path().join(".config/opencode")).unwrap();
    let oc_cfg = home.path().join(".config/opencode/opencode.json");
    fs::write(
        &oc_cfg,
        r#"{"mcp":{"bifrost":{"command":"/bin/bifrost","args":["mcp","--mode","repl"]}}}"#,
    )
    .unwrap();

    let report = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: vec![AgentKind::Codex, AgentKind::Traex, AgentKind::OpenCode],
            explicit_selection: true,
            mode: "repl".to_string(),
            bifrost_bin: "/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: false,
        },
    )
    .unwrap();

    let by_id = |k: AgentKind| report.results.iter().find(|r| r.id == k).unwrap();
    assert_eq!(by_id(AgentKind::Codex).action, "installed");
    assert!(by_id(AgentKind::Codex).changed);
    assert_eq!(by_id(AgentKind::Traex).action, "updated");
    assert!(by_id(AgentKind::Traex).changed);
    assert_eq!(by_id(AgentKind::OpenCode).action, "updated");
    assert!(by_id(AgentKind::OpenCode).changed);

    let oc_after: Value = serde_json::from_str(&fs::read_to_string(&oc_cfg).unwrap()).unwrap();
    assert!(oc_after["mcp"]["bifrost"].get("args").is_none());
    assert_eq!(
        oc_after["mcp"]["bifrost"]["command"],
        json!(["/bin/bifrost", "mcp", "--mode", "repl"])
    );

    // Idempotent second run reports unchanged + changed=false for all three.
    let rerun = apply_agent_mcp_in(
        home.path(),
        None,
        &AgentMcpApplyOptions {
            agents: vec![AgentKind::Codex, AgentKind::Traex, AgentKind::OpenCode],
            explicit_selection: true,
            mode: "repl".to_string(),
            bifrost_bin: "/bin/bifrost".to_string(),
            uninstall: false,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(rerun
        .results
        .iter()
        .all(|r| r.action == "unchanged" && !r.changed));
}
