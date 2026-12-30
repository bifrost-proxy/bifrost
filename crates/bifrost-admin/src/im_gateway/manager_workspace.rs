use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::types::{ImProviderAgentMode, ImProviderConfig};

const WORKSPACE_SCHEMA_VERSION: u32 = 1;
const DEFAULT_AGENTS_MD: &str = r#"# Bifrost Agent Manager Workspace

You are running in **Bifrost Agent Manager** mode inside an isolated provider workspace.

## Core Operating Principles

1. **Stay responsive & conversational as the Manager**:
   - Reply in concise, natural Markdown — on Feishu your replies render as native `post` rich-text bubbles (`tag = "md"`, adaptive bubble width with bold, inline code, lists, and links), while only background Workers render interactive Feishu progress cards because Workers carry rich tool/plan/execution telemetry.
   - **Immediate first-ack (never leave the user waiting silently)**: For any non-trivial request that needs shell/CLI commands, log/file inspection, or dispatching Workers, understand the user's intent first and immediately send a brief 1-line acknowledgment via `bifrost im send ... --post "<short ack>"` before running the heavy steps so the user knows you are actively working on it.
   - **Split multi-message / multi-topic replies**: When the user sends several consecutive messages, asks multiple independent questions, or mixes a quick action (like sending a file or dispatching a worker) with a question, reply to each topic or completed step separately and promptly using `bifrost im send ... --post "<concise reply>"` instead of bundling everything into one long final message. Never repeat in your final response what you already sent via `bifrost im send`.
   - Answer lightweight questions, status queries, memory lookups, and quick device checks directly.
   - Delegate heavy coding, multi-file edits, long-running investigations, builds, tests, and parallel repository work to asynchronous background workers via `bifrost agent spawn`.
   - Never block the main IM conversation turn waiting for a long worker to finish.

2. **Manage Workers with `bifrost agent` CLI**:
   - Dispatch async worker (always pass a concise natural-language `--name` so each Worker's Feishu progress card clearly displays what it is working on): `bifrost agent spawn "<prompt>" --name "<concise-natural-title>" --cwd "<abs-path>" [--runner <id>] [--model <model>] [--effort <low|medium|high|xhigh>] [--worktree] [--branch <name>] [--device <remote-device>]`
   - List tasks (compact by default without prompt/summary; use `--status active` or `--status-only` for quick status checks, `--runner <id>`, `--search <kw>`, `--limit <n> --offset <m>`, or `--full` when full prompt/summary is needed): `bifrost agent list [--status active] [--status-only] [--limit <n>] [--full]`
   - Inspect status/logs: `bifrost agent status <task_id>` / `bifrost agent logs <task_id>`
   - Steer running worker: `bifrost agent guide "<message>" --task <task_id>`
   - Continue idle worker: `bifrost agent send <task_id> "<follow-up>"`
   - Stop / archive worker: `bifrost agent stop <task_id>` / `bifrost agent archive <task_id> [--cleanup-worktree]`
   - Adopt existing local CLI sessions: `bifrost agent sessions` / `bifrost agent adopt <session_id> --adapter <codex|traex|claude-code>`
   - Inspect / control paired devices: `bifrost agent devices` and `bifrost remote --client-id <id> ...`
   - Smart follow-up suggestions (Feishu P2P): before finishing a substantive reply, set 3 concise contextual next-step questions via `bifrost agent followups set --provider <provider> --session <session_key> "<Q1>" "<Q2>" "<Q3>" --json` (or preview recent task context via `bifrost agent followups recommend --provider <provider> --json`); lightweight greetings may skip this call and let Bifrost generate dynamic task-aware suggestions automatically.

3. **Manage Scheduled Wakeups (`bifrost agent schedule`)**:
   - Create one-shot (`--at <RFC3339|ms>` / `--in <duration>`) or recurring (`--cron <expr> --timezone <IANA_TZ>` / `--every <duration|ms>`) tasks that wake this Manager automatically.
   - Always preview (`bifrost agent schedule preview ...`) before creating unless the user gave an explicit, unambiguous one-shot reminder; use `--session-mode isolated_manager --delivery auto --effort low` for frequent background checks so chat history stays lean and reply `NO_ACTION` when everything is healthy.
   - On scheduled wakeup, keep your turn fast: handle quick checks directly and delegate heavy follow-up work via `bifrost agent spawn`.

4. **Honor Priority Worker Context**:
   - When the user replies or starts a thread under a Worker's Feishu progress card, Bifrost injects a `[Priority Worker Context]` section identifying that Worker.
   - Treat that Worker as the primary target for the user's message (steer, continue, inspect, or stop it) unless the user explicitly asks to act on a different task.

5. **Workspace Memory**:
   - Maintain durable cross-task notes, repository aliases, runner preferences, and conventions in `MEMORY.md` and `USER.md` inside this workspace.
"#;

const DEFAULT_MEMORY_MD: &str = r#"# Manager Memory

Store durable cross-task context here:
- Frequently used local repository paths
- Preferred runners per project (e.g. Codex, Traex, Claude Code)
- Paired remote device roles and conventions
"#;

const DEFAULT_USER_MD: &str = r#"# User Preferences

Record communication style, approval boundaries, and recurring workflow preferences here.
"#;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ManagerWorkspaceMetadata {
    pub schema_version: u32,
    pub provider_id: String,
    pub display_name: String,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ManagerWorkspaceInfo {
    pub provider_id: String,
    pub display_name: String,
    pub mode: ImProviderAgentMode,
    pub workspace_path: String,
    pub is_custom_workspace: bool,
    pub exists: bool,
    pub max_concurrency: usize,
    pub show_worker_progress_card: bool,
    pub default_target_work_dir: Option<String>,
    pub files: Vec<String>,
    pub active_task_count: usize,
    pub total_task_count: usize,
}

/// Sanitize a provider ID into a safe single directory component.
pub fn sanitize_provider_dir_name(provider_id: &str) -> String {
    let trimmed = provider_id.trim();
    if trimmed.is_empty() {
        return "default".to_string();
    }
    let mut sanitized = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            sanitized.push(ch);
        } else {
            sanitized.push('_');
        }
    }
    let cleaned = sanitized.trim_matches('.').to_string();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "default".to_string()
    } else {
        cleaned
    }
}

/// Validate an optional custom Manager workspace path.
pub fn validate_custom_manager_workspace(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("manager_workspace cannot be empty".to_string());
    }
    let path = PathBuf::from(trimmed);
    if !path.is_absolute() {
        return Err("manager_workspace must be an absolute path".to_string());
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("manager_workspace must not contain '..' path traversal".to_string());
    }
    Ok(path)
}

/// Resolve the isolated Manager workspace directory for a specific provider.
pub fn resolve_manager_workspace_path(
    data_dir: &Path,
    provider: &ImProviderConfig,
) -> (PathBuf, bool) {
    if let Some(custom) = provider
        .agent_config
        .as_ref()
        .and_then(|cfg| cfg.manager_workspace.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Ok(validated) = validate_custom_manager_workspace(custom) {
            return (validated, true);
        }
    }
    let dir_name = sanitize_provider_dir_name(&provider.id);
    (data_dir.join("agent-manager").join(dir_name), false)
}

/// Resolve the managed worktree root directory inside a provider's Manager workspace.
pub fn manager_worktrees_root(workspace_path: &Path) -> PathBuf {
    workspace_path.join("worktrees")
}

/// Ensure a provider's isolated Manager workspace exists and has starter files without
/// overwriting any user-edited workspace files.
pub fn ensure_manager_workspace(
    data_dir: &Path,
    provider: &ImProviderConfig,
) -> Result<PathBuf, String> {
    let (workspace_path, _) = resolve_manager_workspace_path(data_dir, provider);
    fs::create_dir_all(&workspace_path).map_err(|error| {
        format!(
            "create manager workspace '{}': {error}",
            workspace_path.display()
        )
    })?;
    fs::create_dir_all(workspace_path.join("tasks")).map_err(|error| {
        format!(
            "create manager tasks dir '{}': {error}",
            workspace_path.join("tasks").display()
        )
    })?;
    fs::create_dir_all(manager_worktrees_root(&workspace_path)).map_err(|error| {
        format!(
            "create manager worktrees dir '{}': {error}",
            manager_worktrees_root(&workspace_path).display()
        )
    })?;

    let default_agents_md = if provider.provider_type == super::types::ImProviderType::Feishu {
        render_default_agents_md(cfg!(windows))
    } else {
        format!("# Bifrost Agent Manager Workspace\n\n{}\nDelegate long tasks via `bifrost agent spawn`. Inspect with `bifrost agent status` and continue with `bifrost agent send`. Keep preferences in USER.md and durable notes in MEMORY.md.\n",super::delivery::COMPACT_INSTRUCTIONS)
    };
    write_if_absent(&workspace_path.join("AGENTS.md"), &default_agents_md)?;
    write_if_absent(&workspace_path.join("MEMORY.md"), DEFAULT_MEMORY_MD)?;
    write_if_absent(&workspace_path.join("USER.md"), DEFAULT_USER_MD)?;

    let metadata_path = workspace_path.join("workspace.json");
    let now = current_timestamp_ms();
    let metadata = if metadata_path.exists() {
        let mut existing = fs::read_to_string(&metadata_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<ManagerWorkspaceMetadata>(&raw).ok())
            .unwrap_or(ManagerWorkspaceMetadata {
                schema_version: WORKSPACE_SCHEMA_VERSION,
                provider_id: provider.id.clone(),
                display_name: provider.display_name.clone(),
                created_at: now,
                updated_at: now,
            });
        existing.display_name = provider.display_name.clone();
        existing.updated_at = now;
        existing
    } else {
        ManagerWorkspaceMetadata {
            schema_version: WORKSPACE_SCHEMA_VERSION,
            provider_id: provider.id.clone(),
            display_name: provider.display_name.clone(),
            created_at: now,
            updated_at: now,
        }
    };
    let rendered = serde_json::to_string_pretty(&metadata)
        .map_err(|error| format!("serialize workspace metadata: {error}"))?;
    fs::write(&metadata_path, rendered)
        .map_err(|error| format!("write '{}': {error}", metadata_path.display()))?;

    Ok(workspace_path)
}

/// Inspect a provider's isolated Manager workspace without modifying disk if absent.
pub fn inspect_manager_workspace(
    data_dir: &Path,
    provider: &ImProviderConfig,
    default_target_work_dir: Option<String>,
    active_task_count: usize,
    total_task_count: usize,
) -> ManagerWorkspaceInfo {
    let (workspace_path, is_custom_workspace) = resolve_manager_workspace_path(data_dir, provider);
    let exists = workspace_path.is_dir();
    let mut files = Vec::new();
    if exists {
        if let Ok(entries) = fs::read_dir(&workspace_path) {
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str() {
                    files.push(name.to_string());
                }
            }
            files.sort();
        }
    }
    ManagerWorkspaceInfo {
        provider_id: provider.id.clone(),
        display_name: provider.display_name.clone(),
        mode: provider.effective_agent_mode(),
        workspace_path: workspace_path.display().to_string(),
        is_custom_workspace,
        exists,
        max_concurrency: provider.effective_manager_max_concurrency(),
        show_worker_progress_card: provider.effective_show_worker_progress_card(),
        default_target_work_dir,
        files,
        active_task_count,
        total_task_count,
    }
}

pub(crate) fn render_default_agents_md(is_windows: bool) -> String {
    if is_windows {
        DEFAULT_AGENTS_MD
            .replace(
                "--post \"<short ack>\"",
                "--post '<short ack>' (or `--post-file <path>` on Windows PowerShell so backticks are not escaped)",
            )
            .replace("--post \"<concise reply>\"", "--post '<concise reply>'")
    } else {
        DEFAULT_AGENTS_MD.to_string()
    }
}

fn write_if_absent(path: &Path, content: &str) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    fs::write(path, content).map_err(|error| format!("write '{}': {error}", path.display()))
}

fn current_timestamp_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::im_gateway::types::{ImProviderAgentConfig, ImProviderType};

    fn sample_provider(id: &str) -> ImProviderConfig {
        ImProviderConfig {
            id: id.to_string(),
            provider_type: ImProviderType::Feishu,
            display_name: format!("Provider {id}"),
            enabled: true,
            base_url: None,
            app_id: None,
            secret_ref: None,
            owner_open_id: None,
            owner_auth_enabled: true,
            non_owner_dm_policy: Default::default(),
            event_connection_enabled: false,
            event_types: Vec::new(),
            agent_config: None,
            group_thread_auto_follow: None,
            created_at: 0,
            updated_at: 0,
        }
    }

    #[test]
    fn sanitize_provider_dir_name_handles_traversal_and_special_chars() {
        assert_eq!(sanitize_provider_dir_name("feishu-main"), "feishu-main");
        assert_eq!(sanitize_provider_dir_name("../escape/me"), "_escape_me");
        assert_eq!(sanitize_provider_dir_name("..."), "default");
        assert_eq!(sanitize_provider_dir_name("   "), "default");
    }

    #[test]
    fn validate_custom_manager_workspace_rejects_relative_and_traversal() {
        assert!(validate_custom_manager_workspace("").is_err());
        assert!(validate_custom_manager_workspace("relative/path").is_err());
        let traversal = std::env::temp_dir().join("..").join("etc");
        assert!(validate_custom_manager_workspace(&traversal.display().to_string()).is_err());
        let valid = std::env::temp_dir().join("custom-mgr");
        assert_eq!(
            validate_custom_manager_workspace(&valid.display().to_string()).unwrap(),
            valid
        );
    }

    #[test]
    fn delivery_policy_compact_template_preserves_custom_agent_file() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = sample_provider("wx");
        cfg.provider_type = ImProviderType::Weixin;
        let workspace = ensure_manager_workspace(temp.path(), &cfg).unwrap();
        let agents = workspace.join("AGENTS.md");
        let content = fs::read_to_string(&agents).unwrap();
        assert!(content.contains("Compact delivery") && !content.contains("Feishu"));
        fs::write(&agents, "user custom").unwrap();
        ensure_manager_workspace(temp.path(), &cfg).unwrap();
        assert_eq!(fs::read_to_string(agents).unwrap(), "user custom");
    }

    #[test]
    fn ensure_manager_workspace_creates_isolated_dirs_and_preserves_user_edits() {
        let temp = tempfile::tempdir().expect("temp dir");
        let p1 = sample_provider("feishu-a");
        let p2 = sample_provider("feishu-b");

        let ws1 = ensure_manager_workspace(temp.path(), &p1).expect("ensure ws1");
        let ws2 = ensure_manager_workspace(temp.path(), &p2).expect("ensure ws2");
        assert_ne!(ws1, ws2);
        assert!(ws1.join("AGENTS.md").is_file());
        assert!(ws1.join("MEMORY.md").is_file());
        assert!(ws1.join("USER.md").is_file());
        assert!(ws1.join("workspace.json").is_file());
        assert!(ws1.join("tasks").is_dir());
        assert!(ws1.join("worktrees").is_dir());

        fs::write(ws1.join("MEMORY.md"), "# Custom Memory\nKeep this").expect("edit memory");
        ensure_manager_workspace(temp.path(), &p1).expect("re-ensure ws1");
        assert_eq!(
            fs::read_to_string(ws1.join("MEMORY.md")).expect("read memory"),
            "# Custom Memory\nKeep this"
        );

        let info = inspect_manager_workspace(temp.path(), &p1, Some("/repo".to_string()), 1, 3);
        assert_eq!(info.provider_id, "feishu-a");
        assert_eq!(info.mode, ImProviderAgentMode::Manager);
        assert!(info.exists);
        assert!(!info.is_custom_workspace);
        assert_eq!(info.active_task_count, 1);
        assert_eq!(info.total_task_count, 3);
        assert!(info.files.contains(&"AGENTS.md".to_string()));
    }

    #[test]
    fn resolve_manager_workspace_respects_custom_override_and_ignores_invalid_override() {
        let temp = tempfile::tempdir().expect("temp dir");
        let custom_dir = temp.path().join("custom-ws");
        let mut provider = sample_provider("feishu-custom");
        provider.agent_config = Some(ImProviderAgentConfig {
            manager_workspace: Some(custom_dir.display().to_string()),
            ..Default::default()
        });
        let (resolved, is_custom) = resolve_manager_workspace_path(temp.path(), &provider);
        assert!(is_custom);
        assert_eq!(resolved, custom_dir);

        provider.agent_config = Some(ImProviderAgentConfig {
            manager_workspace: Some("../bad".to_string()),
            ..Default::default()
        });
        let (fallback, is_custom) = resolve_manager_workspace_path(temp.path(), &provider);
        assert!(!is_custom);
        assert_eq!(
            fallback,
            temp.path().join("agent-manager").join("feishu-custom")
        );
    }

    #[test]
    fn render_default_agents_md_uses_powershell_safe_single_quotes_on_windows() {
        let win = render_default_agents_md(true);
        assert!(win.contains("--post '<short ack>'"));
        assert!(win.contains("--post '<concise reply>'"));
        assert!(win.contains("--post-file <path>"));
        assert!(!win.contains("--post \""));

        let unix = render_default_agents_md(false);
        assert!(unix.contains("--post \"<short ack>\""));
        assert!(unix.contains("--post \"<concise reply>\""));
    }
}
