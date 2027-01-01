use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use toml_edit::{Array, DocumentMut, Item, Table};

use crate::config::{AutomationError, Result};

pub const BIFROST_MCP_SERVER_KEY: &str = "bifrost";
pub const DEFAULT_AGENT_MCP_MODE: &str = "repl";
pub const AGENT_HOME_DIR_ENV: &str = "BIFROST_AGENT_HOME_DIR";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentKind {
    Codex,
    Traex,
    Trae,
    TraeCn,
    ClaudeCode,
    Cursor,
    #[serde(rename = "opencode")]
    OpenCode,
}

impl AgentKind {
    pub const ALL: &'static [AgentKind] = &[
        AgentKind::Codex,
        AgentKind::Traex,
        AgentKind::Trae,
        AgentKind::TraeCn,
        AgentKind::ClaudeCode,
        AgentKind::Cursor,
        AgentKind::OpenCode,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Traex => "traex",
            Self::Trae => "trae",
            Self::TraeCn => "trae-cn",
            Self::ClaudeCode => "claude-code",
            Self::Cursor => "cursor",
            Self::OpenCode => "opencode",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Traex => "TraeX",
            Self::Trae => "TRAE IDE",
            Self::TraeCn => "TRAE CN IDE",
            Self::ClaudeCode => "Claude Code",
            Self::Cursor => "Cursor",
            Self::OpenCode => "OpenCode",
        }
    }

    pub fn config_format(self) -> &'static str {
        match self {
            Self::Codex | Self::Traex => "toml",
            Self::Trae | Self::TraeCn | Self::ClaudeCode | Self::Cursor | Self::OpenCode => "json",
        }
    }

    pub fn config_path(self, home: &Path) -> PathBuf {
        match self {
            Self::Codex => home.join(".codex").join("config.toml"),
            Self::Traex => home.join(".trae").join("traecli.toml"),
            Self::Trae => home.join(".trae").join("mcp.json"),
            Self::TraeCn => home.join(".trae-cn").join("mcp.json"),
            Self::ClaudeCode => home.join(".claude.json"),
            Self::Cursor => home.join(".cursor").join("mcp.json"),
            Self::OpenCode => home.join(".config").join("opencode").join("opencode.json"),
        }
    }

    pub fn parse_single(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().replace('_', "-").as_str() {
            "codex" => Ok(Self::Codex),
            "traex" | "traecli" | "trae-cli" => Ok(Self::Traex),
            "trae" | "trae-ide" => Ok(Self::Trae),
            "trae-cn" | "traecn" => Ok(Self::TraeCn),
            "claude-code" | "claude" => Ok(Self::ClaudeCode),
            "cursor" => Ok(Self::Cursor),
            "opencode" | "open-code" => Ok(Self::OpenCode),
            other => Err(AutomationError::InvalidArgument(format!(
                "unknown local coding agent '{other}'. Supported agents: codex, traex, trae, trae-cn, claude-code, cursor, opencode, all"
            ))),
        }
    }

    fn is_detected(self, home: &Path, path_env: Option<&OsStr>) -> bool {
        match self {
            Self::Codex => {
                home.join(".codex").exists()
                    || self.config_path(home).exists()
                    || binary_in_path("codex", path_env)
            }
            Self::Traex => {
                self.config_path(home).exists()
                    || home.join(".trae").join("cli").exists()
                    || binary_in_path("traex", path_env)
                    || binary_in_path("traecli", path_env)
            }
            Self::Trae => {
                let trae_dir = home.join(".trae");
                self.config_path(home).exists()
                    || trae_dir.join("extensions").exists()
                    || trae_dir.join("User").exists()
                    || trae_dir.join("argv.json").exists()
                    || (trae_dir.is_dir() && !trae_dir.join("traecli.toml").exists())
                    || binary_in_path("trae", path_env)
            }
            Self::TraeCn => home.join(".trae-cn").exists() || self.config_path(home).exists(),
            Self::ClaudeCode => {
                self.config_path(home).exists()
                    || home.join(".claude").exists()
                    || binary_in_path("claude", path_env)
            }
            Self::Cursor => {
                home.join(".cursor").exists()
                    || self.config_path(home).exists()
                    || binary_in_path("cursor", path_env)
            }
            Self::OpenCode => {
                home.join(".config").join("opencode").exists()
                    || self.config_path(home).exists()
                    || binary_in_path("opencode", path_env)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMcpStatus {
    pub id: AgentKind,
    pub name: String,
    pub config_path: String,
    pub config_format: String,
    pub detected: bool,
    pub config_exists: bool,
    pub registered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMcpApplyItem {
    pub id: AgentKind,
    pub name: String,
    pub config_path: String,
    pub action: String,
    pub changed: bool,
    pub detected: bool,
    pub registered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMcpApplyReport {
    pub mode: String,
    pub command: String,
    pub args: Vec<String>,
    pub uninstall: bool,
    pub dry_run: bool,
    pub results: Vec<AgentMcpApplyItem>,
    pub agents: Vec<AgentMcpStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMcpApplyOptions {
    pub agents: Vec<AgentKind>,
    pub explicit_selection: bool,
    pub mode: String,
    pub bifrost_bin: String,
    pub uninstall: bool,
    pub dry_run: bool,
}

impl Default for AgentMcpApplyOptions {
    fn default() -> Self {
        Self {
            agents: Vec::new(),
            explicit_selection: false,
            mode: DEFAULT_AGENT_MCP_MODE.to_string(),
            bifrost_bin: default_bifrost_bin(),
            uninstall: false,
            dry_run: false,
        }
    }
}

pub fn resolve_agent_home_dir() -> Option<PathBuf> {
    if let Some(override_home) = std::env::var_os(AGENT_HOME_DIR_ENV) {
        if !override_home.is_empty() {
            return Some(PathBuf::from(override_home));
        }
    }
    dirs::home_dir()
}

#[cfg(any(target_os = "macos", all(test, unix)))]
mod macos;

pub fn default_bifrost_bin() -> String {
    #[cfg(target_os = "macos")]
    if let (Ok(exe), Some(home)) = (std::env::current_exe(), resolve_agent_home_dir()) {
        return macos::registration_path(exe, &home).display().to_string();
    }
    std::env::current_exe()
        .ok()
        .map(|p| p.display().to_string())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "bifrost".to_string())
}

pub fn validate_mcp_mode(mode: &str) -> Result<String> {
    let normalized = mode.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "repl" | "full" => Ok(normalized),
        other => Err(AutomationError::InvalidArgument(format!(
            "invalid MCP mode '{other}': expected 'repl' or 'full'"
        ))),
    }
}

pub fn parse_agent_selectors(raw: &[String]) -> Result<(Vec<AgentKind>, bool)> {
    let mut selected = BTreeSet::new();
    let mut explicit = false;

    for entry in raw {
        for part in entry.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            explicit = true;
            if trimmed.eq_ignore_ascii_case("all") {
                for &kind in AgentKind::ALL {
                    selected.insert(kind);
                }
            } else {
                selected.insert(AgentKind::parse_single(trimmed)?);
            }
        }
    }

    Ok((selected.into_iter().collect(), explicit))
}

pub fn mcp_server_args(mode: &str) -> Vec<String> {
    vec!["mcp".to_string(), "--mode".to_string(), mode.to_string()]
}

pub fn probe_local_agents() -> Vec<AgentMcpStatus> {
    let Some(home) = resolve_agent_home_dir() else {
        return Vec::new();
    };
    let path_env = if std::env::var_os(AGENT_HOME_DIR_ENV).is_some() {
        None
    } else {
        std::env::var_os("PATH")
    };
    probe_local_agents_in(&home, path_env.as_deref())
}

pub fn probe_local_agents_in(home: &Path, path_env: Option<&OsStr>) -> Vec<AgentMcpStatus> {
    AgentKind::ALL
        .iter()
        .copied()
        .map(|kind| probe_single_agent(kind, home, path_env))
        .collect()
}

pub fn apply_agent_mcp(options: &AgentMcpApplyOptions) -> Result<AgentMcpApplyReport> {
    let home = resolve_agent_home_dir().ok_or_else(|| {
        AutomationError::NotFound("could not resolve user home directory".to_string())
    })?;
    let path_env = if std::env::var_os(AGENT_HOME_DIR_ENV).is_some() {
        None
    } else {
        std::env::var_os("PATH")
    };
    apply_agent_mcp_in(&home, path_env.as_deref(), options)
}

pub fn apply_agent_mcp_in(
    home: &Path,
    path_env: Option<&OsStr>,
    options: &AgentMcpApplyOptions,
) -> Result<AgentMcpApplyReport> {
    let mode = validate_mcp_mode(&options.mode)?;
    let command = options.bifrost_bin.trim().to_string();
    if command.is_empty() {
        return Err(AutomationError::InvalidArgument(
            "bifrost binary path must not be empty".to_string(),
        ));
    }
    let args = mcp_server_args(&mode);

    let initial_statuses = probe_local_agents_in(home, path_env);
    let targets: Vec<AgentKind> = if options.explicit_selection {
        options.agents.clone()
    } else {
        initial_statuses
            .iter()
            .filter(|s| s.detected || (options.uninstall && s.registered))
            .map(|s| s.id)
            .collect()
    };

    #[cfg(target_os = "macos")]
    if !targets.is_empty() && !options.uninstall && !options.dry_run {
        if let Ok(exe) = std::env::current_exe() {
            macos::prepare_helper(&exe, home, Path::new(&command)).map_err(|e| {
                AutomationError::InvalidArgument(format!("Cannot install Bifrost MCP helper: {e}"))
            })?;
        }
    }

    let mut results = Vec::with_capacity(targets.len());
    for kind in targets {
        let before = initial_statuses
            .iter()
            .find(|s| s.id == kind)
            .cloned()
            .unwrap_or_else(|| probe_single_agent(kind, home, path_env));
        let item = if options.uninstall {
            uninstall_single_agent(kind, home, &before, options.dry_run)
        } else {
            install_single_agent(kind, home, &before, &command, &args, options.dry_run)
        };
        results.push(item);
    }

    let agents = probe_local_agents_in(home, path_env);
    Ok(AgentMcpApplyReport {
        mode,
        command,
        args,
        uninstall: options.uninstall,
        dry_run: options.dry_run,
        results,
        agents,
    })
}

pub fn format_agent_mcp_apply_report(report: &AgentMcpApplyReport) -> String {
    let mut lines = Vec::new();
    let verb = if report.uninstall {
        if report.dry_run {
            "Dry-run: Uninstall Bifrost MCP from local coding agents"
        } else {
            "Uninstall Bifrost MCP from local coding agents"
        }
    } else if report.dry_run {
        "Dry-run: Register Bifrost MCP into local coding agents"
    } else {
        "Register Bifrost MCP into local coding agents"
    };
    lines.push(verb.to_string());
    if !report.uninstall {
        lines.push(format!(
            "  Server: {} {}",
            report.command,
            report.args.join(" ")
        ));
    }
    lines.push(String::new());

    if report.results.is_empty() {
        lines.push("  No installed local coding agents detected.".to_string());
        lines.push(
            "  Tip: Pass `--agent codex,claude-code,traex,trae,cursor,opencode` or `--agent all` to create configs explicitly."
                .to_string(),
        );
    } else {
        for item in &report.results {
            let badge = match item.action.as_str() {
                "installed" | "updated" | "uninstalled" => "OK",
                "unchanged" | "skipped" | "not_registered" => "SKIP",
                "would_install" | "would_update" | "would_uninstall" => "DRY-RUN",
                _ => "ERR",
            };
            let suffix = item
                .error
                .as_deref()
                .map(|e| format!(" ({e})"))
                .unwrap_or_default();
            lines.push(format!(
                "  [{badge}] {} ({}) -> {} [{}]{}",
                item.name,
                item.id.id(),
                item.config_path,
                item.action,
                suffix
            ));
        }
    }

    lines.push(String::new());
    lines.join("\n")
}

fn binary_in_path(bin_name: &str, path_env: Option<&OsStr>) -> bool {
    let Some(path_env) = path_env else {
        return false;
    };
    for dir in std::env::split_paths(path_env) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(bin_name);
        if candidate.is_file() {
            return true;
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                if dir.join(format!("{bin_name}.{ext}")).is_file() {
                    return true;
                }
            }
        }
    }
    false
}

fn probe_single_agent(kind: AgentKind, home: &Path, path_env: Option<&OsStr>) -> AgentMcpStatus {
    let config_path = kind.config_path(home);
    let config_exists = config_path.is_file();
    let detected = kind.is_detected(home, path_env);

    let mut status = AgentMcpStatus {
        id: kind,
        name: kind.display_name().to_string(),
        config_path: config_path.display().to_string(),
        config_format: kind.config_format().to_string(),
        detected,
        config_exists,
        registered: false,
        command: None,
        args: Vec::new(),
        mode: None,
        error: None,
    };

    if !config_exists {
        return status;
    }

    match read_existing_entry(kind, &config_path) {
        Ok(Some((command, args))) => {
            status.registered = true;
            status.mode = Some(detect_registered_mode(&args));
            status.command = Some(command);
            status.args = args;
        }
        Ok(None) => {}
        Err(err) => {
            status.error = Some(err);
        }
    }
    status
}

fn detect_registered_mode(args: &[String]) -> String {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--mode" {
            if let Some(val) = iter.next() {
                if val.eq_ignore_ascii_case("repl") {
                    return "repl".to_string();
                }
                if val.eq_ignore_ascii_case("full") {
                    return "full".to_string();
                }
                return "custom".to_string();
            }
        } else if let Some(val) = arg.strip_prefix("--mode=") {
            if val.eq_ignore_ascii_case("repl") {
                return "repl".to_string();
            }
            if val.eq_ignore_ascii_case("full") {
                return "full".to_string();
            }
            return "custom".to_string();
        }
    }
    "repl".to_string()
}

fn read_existing_entry(
    kind: AgentKind,
    path: &Path,
) -> std::result::Result<Option<(String, Vec<String>)>, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("failed to read config: {e}"))?;
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    match kind {
        AgentKind::Codex | AgentKind::Traex => {
            let doc = raw
                .trim_start_matches('\u{feff}')
                .parse::<DocumentMut>()
                .map_err(|e| format!("invalid TOML: {e}"))?;
            let Some(table) = doc
                .get("mcp_servers")
                .and_then(Item::as_table_like)
                .and_then(|t| t.get(BIFROST_MCP_SERVER_KEY))
                .and_then(Item::as_table_like)
            else {
                return Ok(None);
            };
            let command = table
                .get("command")
                .and_then(Item::as_str)
                .unwrap_or_default()
                .to_string();
            let args = table
                .get("args")
                .and_then(Item::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            Ok(Some((command, args)))
        }
        AgentKind::OpenCode => {
            let val: Value =
                serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON: {e}"))?;
            let Some(entry) = val
                .get("mcp")
                .and_then(Value::as_object)
                .and_then(|m| m.get(BIFROST_MCP_SERVER_KEY))
                .and_then(Value::as_object)
            else {
                return Ok(None);
            };
            if let Some(arr) = entry.get("command").and_then(Value::as_array) {
                let parts: Vec<String> = arr
                    .iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                let command = parts.first().cloned().unwrap_or_default();
                let args = if parts.len() > 1 {
                    parts[1..].to_vec()
                } else {
                    Vec::new()
                };
                return Ok(Some((command, args)));
            }
            let command = entry
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let args = entry
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            Ok(Some((command, args)))
        }
        AgentKind::Trae | AgentKind::TraeCn | AgentKind::ClaudeCode | AgentKind::Cursor => {
            let val: Value =
                serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON: {e}"))?;
            let Some(entry) = val
                .get("mcpServers")
                .and_then(Value::as_object)
                .and_then(|m| m.get(BIFROST_MCP_SERVER_KEY))
                .and_then(Value::as_object)
            else {
                return Ok(None);
            };
            let command = entry
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let args = entry
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            Ok(Some((command, args)))
        }
    }
}

fn install_single_agent(
    kind: AgentKind,
    home: &Path,
    before: &AgentMcpStatus,
    command: &str,
    args: &[String],
    dry_run: bool,
) -> AgentMcpApplyItem {
    let config_path = kind.config_path(home);
    let outcome = match kind {
        AgentKind::Codex | AgentKind::Traex => {
            upsert_toml_mcp_entry(&config_path, command, args, dry_run)
        }
        AgentKind::OpenCode => upsert_opencode_json_entry(&config_path, command, args, dry_run),
        AgentKind::Trae | AgentKind::TraeCn | AgentKind::ClaudeCode | AgentKind::Cursor => {
            upsert_mcp_servers_json_entry(
                &config_path,
                command,
                args,
                kind == AgentKind::ClaudeCode,
                dry_run,
            )
        }
    };

    match outcome {
        Ok(UpsertOutcome::Unchanged) => AgentMcpApplyItem {
            id: kind,
            name: kind.display_name().to_string(),
            config_path: config_path.display().to_string(),
            action: "unchanged".to_string(),
            changed: false,
            detected: before.detected,
            registered: true,
            error: None,
        },
        Ok(UpsertOutcome::Inserted) => AgentMcpApplyItem {
            id: kind,
            name: kind.display_name().to_string(),
            config_path: config_path.display().to_string(),
            action: if dry_run {
                "would_install".to_string()
            } else {
                "installed".to_string()
            },
            changed: true,
            detected: before.detected,
            registered: !dry_run || before.registered,
            error: None,
        },
        Ok(UpsertOutcome::Updated) => AgentMcpApplyItem {
            id: kind,
            name: kind.display_name().to_string(),
            config_path: config_path.display().to_string(),
            action: if dry_run {
                "would_update".to_string()
            } else {
                "updated".to_string()
            },
            changed: true,
            detected: before.detected,
            registered: true,
            error: None,
        },
        Err(err) => AgentMcpApplyItem {
            id: kind,
            name: kind.display_name().to_string(),
            config_path: config_path.display().to_string(),
            action: "error".to_string(),
            changed: false,
            detected: before.detected,
            registered: before.registered,
            error: Some(err),
        },
    }
}

fn uninstall_single_agent(
    kind: AgentKind,
    home: &Path,
    before: &AgentMcpStatus,
    dry_run: bool,
) -> AgentMcpApplyItem {
    let config_path = kind.config_path(home);
    if !config_path.is_file() {
        return AgentMcpApplyItem {
            id: kind,
            name: kind.display_name().to_string(),
            config_path: config_path.display().to_string(),
            action: "not_registered".to_string(),
            changed: false,
            detected: before.detected,
            registered: false,
            error: None,
        };
    }

    let outcome = match kind {
        AgentKind::Codex | AgentKind::Traex => remove_toml_mcp_entry(&config_path, dry_run),
        AgentKind::OpenCode => remove_json_mcp_entry(&config_path, "mcp", dry_run),
        AgentKind::Trae | AgentKind::TraeCn | AgentKind::ClaudeCode | AgentKind::Cursor => {
            remove_json_mcp_entry(&config_path, "mcpServers", dry_run)
        }
    };

    match outcome {
        Ok(true) => AgentMcpApplyItem {
            id: kind,
            name: kind.display_name().to_string(),
            config_path: config_path.display().to_string(),
            action: if dry_run {
                "would_uninstall".to_string()
            } else {
                "uninstalled".to_string()
            },
            changed: true,
            detected: before.detected,
            registered: dry_run && before.registered,
            error: None,
        },
        Ok(false) => AgentMcpApplyItem {
            id: kind,
            name: kind.display_name().to_string(),
            config_path: config_path.display().to_string(),
            action: "not_registered".to_string(),
            changed: false,
            detected: before.detected,
            registered: false,
            error: None,
        },
        Err(err) => AgentMcpApplyItem {
            id: kind,
            name: kind.display_name().to_string(),
            config_path: config_path.display().to_string(),
            action: "error".to_string(),
            changed: false,
            detected: before.detected,
            registered: before.registered,
            error: Some(err),
        },
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpsertOutcome {
    Inserted,
    Updated,
    Unchanged,
}

fn upsert_toml_mcp_entry(
    path: &Path,
    command: &str,
    args: &[String],
    dry_run: bool,
) -> std::result::Result<UpsertOutcome, String> {
    let raw = if path.exists() {
        fs::read_to_string(path).map_err(|e| format!("failed to read TOML config: {e}"))?
    } else {
        String::new()
    };
    let clean_raw = raw.trim_start_matches('\u{feff}');
    let mut doc = if clean_raw.trim().is_empty() {
        DocumentMut::new()
    } else {
        clean_raw
            .parse::<DocumentMut>()
            .map_err(|e| format!("invalid TOML config: {e}"))?
    };

    if doc.get("mcp_servers").is_none() {
        let mut servers = Table::new();
        servers.set_implicit(true);
        doc["mcp_servers"] = Item::Table(servers);
    }

    let servers_table = doc["mcp_servers"]
        .as_table_like_mut()
        .ok_or_else(|| "'mcp_servers' exists in TOML config and is not a table".to_string())?;

    let existing = servers_table
        .get(BIFROST_MCP_SERVER_KEY)
        .and_then(Item::as_table_like)
        .map(|entry| {
            let prev_cmd = entry.get("command").and_then(Item::as_str);
            let prev_args = entry.get("args").and_then(Item::as_array).and_then(|arr| {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr.iter() {
                    out.push(item.as_str()?.to_string());
                }
                Some(out)
            });
            (prev_cmd.map(str::to_string), prev_args)
        });

    if let Some((Some(ref prev_cmd), Some(ref prev_args))) = existing {
        if prev_cmd == command && prev_args == args {
            return Ok(UpsertOutcome::Unchanged);
        }
    }

    let outcome = if existing.is_some() {
        UpsertOutcome::Updated
    } else {
        UpsertOutcome::Inserted
    };

    let mut args_arr = Array::new();
    for arg in args {
        args_arr.push(arg.as_str());
    }

    if let Some(entry_table) = servers_table
        .get_mut(BIFROST_MCP_SERVER_KEY)
        .and_then(Item::as_table_like_mut)
    {
        entry_table.insert("command", toml_edit::value(command));
        entry_table.insert("args", toml_edit::value(args_arr));
    } else {
        let mut entry_table = Table::new();
        entry_table.insert("command", toml_edit::value(command));
        entry_table.insert("args", toml_edit::value(args_arr));
        servers_table.insert(BIFROST_MCP_SERVER_KEY, Item::Table(entry_table));
    }

    if !dry_run {
        let mut rendered = doc.to_string();
        if !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        atomic_write_string(path, &rendered)?;
    }

    Ok(outcome)
}

fn remove_toml_mcp_entry(path: &Path, dry_run: bool) -> std::result::Result<bool, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("failed to read TOML config: {e}"))?;
    let clean_raw = raw.trim_start_matches('\u{feff}');
    if clean_raw.trim().is_empty() {
        return Ok(false);
    }
    let mut doc = clean_raw
        .parse::<DocumentMut>()
        .map_err(|e| format!("invalid TOML config: {e}"))?;
    let Some(servers_table) = doc.get_mut("mcp_servers").and_then(Item::as_table_like_mut) else {
        return Ok(false);
    };
    if servers_table.remove(BIFROST_MCP_SERVER_KEY).is_none() {
        return Ok(false);
    }

    if !dry_run {
        let mut rendered = doc.to_string();
        if !rendered.is_empty() && !rendered.ends_with('\n') {
            rendered.push('\n');
        }
        atomic_write_string(path, &rendered)?;
    }
    Ok(true)
}

fn load_json_object(path: &Path) -> std::result::Result<Map<String, Value>, String> {
    if !path.exists() {
        return Ok(Map::new());
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("failed to read JSON config: {e}"))?;
    let trimmed = raw.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Ok(Map::new());
    }
    let parsed: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON config: {e}"))?;
    parsed
        .as_object()
        .cloned()
        .ok_or_else(|| "JSON config root must be an object".to_string())
}

fn upsert_mcp_servers_json_entry(
    path: &Path,
    command: &str,
    args: &[String],
    include_stdio_type: bool,
    dry_run: bool,
) -> std::result::Result<UpsertOutcome, String> {
    let mut root = load_json_object(path)?;
    let servers = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| "'mcpServers' exists in JSON config and is not an object".to_string())?;

    let mut desired = if let Some(existing_obj) = servers
        .get(BIFROST_MCP_SERVER_KEY)
        .and_then(Value::as_object)
    {
        existing_obj.clone()
    } else {
        Map::new()
    };
    let had_existing = servers.contains_key(BIFROST_MCP_SERVER_KEY);

    if include_stdio_type {
        desired.insert("type".to_string(), json!("stdio"));
    }
    desired.insert("command".to_string(), json!(command));
    desired.insert("args".to_string(), json!(args));
    let desired_val = Value::Object(desired);

    if servers.get(BIFROST_MCP_SERVER_KEY) == Some(&desired_val) {
        return Ok(UpsertOutcome::Unchanged);
    }

    servers.insert(BIFROST_MCP_SERVER_KEY.to_string(), desired_val);
    if !dry_run {
        let mut rendered = serde_json::to_string_pretty(&Value::Object(root))
            .map_err(|e| format!("failed to serialize JSON config: {e}"))?;
        rendered.push('\n');
        atomic_write_string(path, &rendered)?;
    }
    Ok(if had_existing {
        UpsertOutcome::Updated
    } else {
        UpsertOutcome::Inserted
    })
}

fn upsert_opencode_json_entry(
    path: &Path,
    command: &str,
    args: &[String],
    dry_run: bool,
) -> std::result::Result<UpsertOutcome, String> {
    let mut root = load_json_object(path)?;
    let mcp = root
        .entry("mcp".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| "'mcp' exists in OpenCode config and is not an object".to_string())?;

    let mut desired =
        if let Some(existing_obj) = mcp.get(BIFROST_MCP_SERVER_KEY).and_then(Value::as_object) {
            existing_obj.clone()
        } else {
            Map::new()
        };
    let had_existing = mcp.contains_key(BIFROST_MCP_SERVER_KEY);

    let mut full_cmd = Vec::with_capacity(1 + args.len());
    full_cmd.push(command.to_string());
    full_cmd.extend(args.iter().cloned());

    desired.remove("args");
    desired.insert("type".to_string(), json!("local"));
    desired.insert("command".to_string(), json!(full_cmd));
    desired.insert("enabled".to_string(), json!(true));
    let desired_val = Value::Object(desired);

    if mcp.get(BIFROST_MCP_SERVER_KEY) == Some(&desired_val) {
        return Ok(UpsertOutcome::Unchanged);
    }

    mcp.insert(BIFROST_MCP_SERVER_KEY.to_string(), desired_val);
    if !dry_run {
        let mut rendered = serde_json::to_string_pretty(&Value::Object(root))
            .map_err(|e| format!("failed to serialize OpenCode config: {e}"))?;
        rendered.push('\n');
        atomic_write_string(path, &rendered)?;
    }
    Ok(if had_existing {
        UpsertOutcome::Updated
    } else {
        UpsertOutcome::Inserted
    })
}

fn remove_json_mcp_entry(
    path: &Path,
    container_key: &str,
    dry_run: bool,
) -> std::result::Result<bool, String> {
    let mut root = load_json_object(path)?;
    let Some(container) = root.get_mut(container_key).and_then(Value::as_object_mut) else {
        return Ok(false);
    };
    if container.remove(BIFROST_MCP_SERVER_KEY).is_none() {
        return Ok(false);
    }
    if !dry_run {
        let mut rendered = serde_json::to_string_pretty(&Value::Object(root))
            .map_err(|e| format!("failed to serialize JSON config: {e}"))?;
        rendered.push('\n');
        atomic_write_string(path, &rendered)?;
    }
    Ok(true)
}

fn atomic_write_string(path: &Path, content: &str) -> std::result::Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory '{}': {e}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config");
    let tmp_path = path.with_file_name(format!(
        ".{file_name}.bifrost.{}.{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    fs::write(&tmp_path, content).map_err(|e| {
        format!(
            "failed to write temporary file '{}': {e}",
            tmp_path.display()
        )
    })?;
    if let Err(e) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to replace '{}': {e}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
#[path = "agent_mcp_tests.rs"]
mod tests;
