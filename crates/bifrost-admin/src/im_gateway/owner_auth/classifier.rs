use std::path::{Component, Path, PathBuf};

use ring::digest::{digest, SHA256};
use serde::{Deserialize, Serialize};

use super::RiskTier;

const MAX_PREVIEW_CHARS: usize = 360;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionClassificationInput {
    #[serde(default)]
    pub tool_name: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub workspace_roots: Vec<String>,
    #[serde(default)]
    pub is_file_change: bool,
    #[serde(default)]
    pub raw_summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActionClassification {
    pub risk_tier: RiskTier,
    pub reason: String,
    pub action_pattern: String,
    pub redacted_preview: String,
}

/// Automatically classify a tool invocation, shell command, or file change
/// into `PublicRead`, `Write`, `SensitiveRead`, or `CriticalSensitive`.
pub fn classify_action(input: &ActionClassificationInput) -> ActionClassification {
    let tool_lower = input
        .tool_name
        .as_deref()
        .map(str::trim)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let command = input
        .command
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let mut candidate_paths = Vec::<String>::new();
    for path in &input.paths {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            candidate_paths.push(trimmed.to_string());
        }
    }
    if let Some(cmd) = command {
        candidate_paths.extend(extract_path_tokens_from_command(cmd));
    }

    let workspace = WorkspaceBoundary::new(input.cwd.as_deref(), &input.workspace_roots);

    // Expand candidate paths with canonicalized symlink targets so symlinks inside
    // the workspace pointing to `~/.ssh`, `~/.bifrost`, `.env`, etc. are always caught.
    let expanded_paths = expand_candidate_paths_with_canonical(&candidate_paths, &workspace);

    let preview = build_redacted_preview(input);

    // 1. CriticalSensitive checks (highest priority — never downgrade secrets or destructive ops)
    for (raw_path, canonical_path) in &expanded_paths {
        let inside_ws = workspace.is_path_inside(raw_path, canonical_path.as_deref());
        if let Some(reason) = critical_sensitive_path_reason(raw_path, inside_ws) {
            return ActionClassification {
                risk_tier: RiskTier::CriticalSensitive,
                reason,
                action_pattern: format!("critical_path:{}", normalize_pattern_path(raw_path)),
                redacted_preview: preview,
            };
        }
        if let Some(canon) = canonical_path.as_deref() {
            let canon_str = canon.to_string_lossy();
            if let Some(reason) = critical_sensitive_path_reason(&canon_str, inside_ws) {
                return ActionClassification {
                    risk_tier: RiskTier::CriticalSensitive,
                    reason: format!("{reason} (via symlink)"),
                    action_pattern: format!("critical_path:{}", normalize_pattern_path(&canon_str)),
                    redacted_preview: preview,
                };
            }
        }
    }
    if let Some(cmd) = command {
        if let Some(reason) = critical_sensitive_command_reason(cmd) {
            return ActionClassification {
                risk_tier: RiskTier::CriticalSensitive,
                reason,
                action_pattern: format!("critical_cmd:{}", normalize_command_pattern(cmd)),
                redacted_preview: preview,
            };
        }
    }

    if let Some(cmd) = command {
        let words: Vec<_> = cmd.split_whitespace().collect();
        if words
            .windows(3)
            .any(|w| w[0] == "agent" && w[1] == "mailbox" && matches!(w[2], "send" | "ack"))
        {
            return ActionClassification {
                risk_tier: RiskTier::Write,
                reason: "Changing workspace mailbox state".into(),
                action_pattern: "mailbox_write".into(),
                redacted_preview: preview,
            };
        }
    }
    // 2. SensitiveRead checks (personal configs, browser/desktop/env/chat data, out-of-workspace reads)
    if let Some(reason) = sensitive_read_tool_reason(&tool_lower) {
        return ActionClassification {
            risk_tier: RiskTier::SensitiveRead,
            reason,
            action_pattern: format!("sensitive_tool:{tool_lower}"),
            redacted_preview: preview,
        };
    }
    if let Some(cmd) = command {
        if let Some(reason) = sensitive_read_command_reason(cmd) {
            return ActionClassification {
                risk_tier: RiskTier::SensitiveRead,
                reason,
                action_pattern: format!("sensitive_cmd:{}", normalize_command_pattern(cmd)),
                redacted_preview: preview,
            };
        }
    }
    for (raw_path, canonical_path) in &expanded_paths {
        if let Some(reason) = sensitive_read_path_reason(raw_path) {
            return ActionClassification {
                risk_tier: RiskTier::SensitiveRead,
                reason,
                action_pattern: format!("sensitive_path:{}", normalize_pattern_path(raw_path)),
                redacted_preview: preview,
            };
        }
        if let Some(canon) = canonical_path.as_deref() {
            let canon_str = canon.to_string_lossy();
            if let Some(reason) = sensitive_read_path_reason(&canon_str) {
                return ActionClassification {
                    risk_tier: RiskTier::SensitiveRead,
                    reason: format!("{reason} (via symlink)"),
                    action_pattern: format!(
                        "sensitive_path:{}",
                        normalize_pattern_path(&canon_str)
                    ),
                    redacted_preview: preview,
                };
            }
        }
    }

    // 3. Explicit Write / FileChange checks
    if input.is_file_change || is_write_tool(&tool_lower) {
        let pattern = if let Some(first_path) = candidate_paths.first() {
            format!("file_write:{}", normalize_pattern_path(first_path))
        } else if !tool_lower.is_empty() {
            format!("tool_write:{tool_lower}")
        } else {
            "file_write:workspace".to_string()
        };
        return ActionClassification {
            risk_tier: RiskTier::Write,
            reason: "File edit or write operation requires Owner approval".to_string(),
            action_pattern: pattern,
            redacted_preview: preview,
        };
    }

    // 4. Shell command classification (whitelisted pure read-only vs Write)
    if let Some(cmd) = command {
        if is_readonly_whitelisted_command(cmd) {
            if workspace.is_empty() {
                return ActionClassification {
                    risk_tier: RiskTier::SensitiveRead,
                    reason: "Allowed workspace and cwd are unset; read requires Owner approval (fail-closed)".to_string(),
                    action_pattern: format!("sensitive_cmd:{}", normalize_command_pattern(cmd)),
                    redacted_preview: preview,
                };
            }
            if let Some(outside_path) = workspace.first_path_outside(&expanded_paths) {
                return ActionClassification {
                    risk_tier: RiskTier::SensitiveRead,
                    reason: format!(
                        "Read outside allowed workspace requires Owner approval ({outside_path})"
                    ),
                    action_pattern: format!(
                        "sensitive_path:{}",
                        normalize_pattern_path(&outside_path)
                    ),
                    redacted_preview: preview,
                };
            }
            return ActionClassification {
                risk_tier: RiskTier::PublicRead,
                reason: "Whitelisted read-only command on non-sensitive workspace".to_string(),
                action_pattern: format!("read_cmd:{}", normalize_command_pattern(cmd)),
                redacted_preview: preview,
            };
        }
        return ActionClassification {
            risk_tier: RiskTier::Write,
            reason: "Shell command may mutate state or execute arbitrary code".to_string(),
            action_pattern: format!("cmd:{}", normalize_command_pattern(cmd)),
            redacted_preview: preview,
        };
    }

    // 5. Read-only built-in tools (Read / Grep / Glob / LS / Search)
    if is_readonly_tool(&tool_lower) {
        if workspace.is_empty() {
            return ActionClassification {
                risk_tier: RiskTier::SensitiveRead,
                reason: "Allowed workspace and cwd are unset; read requires Owner approval (fail-closed)".to_string(),
                action_pattern: format!("sensitive_tool:{tool_lower}"),
                redacted_preview: preview,
            };
        }
        if let Some(outside_path) = workspace.first_path_outside(&expanded_paths) {
            return ActionClassification {
                risk_tier: RiskTier::SensitiveRead,
                reason: format!(
                    "Reading path outside workspace requires Owner approval ({outside_path})"
                ),
                action_pattern: format!("sensitive_path:{}", normalize_pattern_path(&outside_path)),
                redacted_preview: preview,
            };
        }
        return ActionClassification {
            risk_tier: RiskTier::PublicRead,
            reason: "Non-sensitive workspace read tool".to_string(),
            action_pattern: format!("read_tool:{tool_lower}"),
            redacted_preview: preview,
        };
    }

    // 6. Fail-safe default for unknown tools (MCP or custom tools) -> Write
    let fallback_tool = if tool_lower.is_empty() {
        "unknown".to_string()
    } else {
        tool_lower
    };
    ActionClassification {
        risk_tier: RiskTier::Write,
        reason: format!("Tool '{fallback_tool}' requires Owner approval"),
        action_pattern: format!("tool:{fallback_tool}"),
        redacted_preview: preview,
    }
}

/// Redact secrets, bearer tokens, API keys, credentials, and private key markers
/// from approval card previews before sending to IM.
pub fn redact_sensitive_preview(raw: &str) -> String {
    let mut out = raw.replace(['\r', '\n'], " ");
    out = redact_pem_markers(&out);
    out = redact_url_userinfo(&out);
    out = redact_bearer_or_basic_headers(&out);
    out = redact_key_value_secrets(&out);
    out = redact_known_token_prefixes(&out);
    truncate_chars(out.trim(), MAX_PREVIEW_CHARS)
}

fn build_redacted_preview(input: &ActionClassificationInput) -> String {
    let mut parts = Vec::<String>::new();
    if let Some(tool) = input
        .tool_name
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        parts.push(format!("tool={tool}"));
    }
    if let Some(cmd) = input
        .command
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        parts.push(format!("cmd=`{cmd}`"));
    }
    if !input.paths.is_empty() {
        let joined = input
            .paths
            .iter()
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .take(5)
            .collect::<Vec<_>>()
            .join(", ");
        if !joined.is_empty() {
            parts.push(format!("paths={joined}"));
        }
    }
    if parts.is_empty() {
        if let Some(summary) = input
            .raw_summary
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            parts.push(summary.to_string());
        } else {
            parts.push("action".to_string());
        }
    }
    redact_sensitive_preview(&parts.join(" | "))
}

fn is_regular_source_or_doc_extension(file_name_lower: &str) -> bool {
    const SAFE_EXTENSIONS: &[&str] = &[
        ".rs", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".go", ".py", ".java", ".kt", ".kts",
        ".scala", ".c", ".cc", ".cpp", ".h", ".hpp", ".cs", ".swift", ".rb", ".php", ".md", ".mdx",
        ".rst", ".toml", ".yaml", ".yml", ".proto", ".graphql", ".sql", ".html", ".css", ".scss",
        ".less", ".vue", ".svelte", ".sh",
    ];
    SAFE_EXTENSIONS
        .iter()
        .any(|ext| file_name_lower.ends_with(ext))
}

fn critical_sensitive_path_reason(raw_path: &str, is_inside_workspace: bool) -> Option<String> {
    let normalized = normalize_path_slashes(raw_path);
    let lower = normalized.to_ascii_lowercase();

    for (needle, label) in [
        ("/.ssh/", "~/.ssh credentials"),
        ("~/.ssh", "~/.ssh credentials"),
        ("/.bifrost/", "~/.bifrost runtime/secrets"),
        ("~/.bifrost", "~/.bifrost runtime/secrets"),
        ("/.aws/", "~/.aws credentials"),
        ("~/.aws", "~/.aws credentials"),
        ("/.kube/", "~/.kube config/credentials"),
        ("~/.kube", "~/.kube config/credentials"),
        ("/.gnupg/", "~/.gnupg private keys"),
        ("~/.gnupg", "~/.gnupg private keys"),
        ("/.netrc", "~/.netrc credentials"),
        ("~/.netrc", "~/.netrc credentials"),
        ("/.npmrc", ".npmrc auth token"),
        ("~/.npmrc", ".npmrc auth token"),
        ("/.pypirc", ".pypirc auth token"),
        ("/.docker/config.json", "Docker auth credentials"),
        ("/library/keychains", "macOS Keychain store"),
        ("/etc/shadow", "system password shadow file"),
        ("/etc/sudoers", "system sudoers configuration"),
    ] {
        if lower.contains(needle) || lower == needle.trim_end_matches('/') {
            return Some(format!("Access to high-sensitivity path ({label})"));
        }
    }

    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    if file_name == ".env" || file_name.starts_with(".env.") {
        return Some("Access to .env secrets file".to_string());
    }
    for ext in [".pem", ".key", ".p12", ".pfx", ".jks", ".keystore"] {
        if file_name.ends_with(ext) {
            return Some(format!("Access to private key/certificate file (*{ext})"));
        }
    }
    if matches!(
        file_name,
        "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | "id_dsa"
            | "authorized_keys"
            | ".netrc"
            | ".npmrc"
            | ".pypirc"
    ) {
        return Some(format!(
            "Access to sensitive credential/key file ({file_name})"
        ));
    }

    // Regular source code / documentation files inside the allowed workspace
    // (e.g. `token_parser.rs`, `authToken.ts`, `secret-policy.md`, `cookie.yaml`)
    // should not be false-positived as CriticalSensitive solely for their filename.
    if is_inside_workspace && is_regular_source_or_doc_extension(file_name) {
        return None;
    }

    for keyword in [
        "secret",
        "token",
        "cookie",
        "credential",
        "password",
        "passwd",
        "private_key",
        "keychain",
    ] {
        if file_name.contains(keyword) {
            return Some(format!(
                "Access to file matching high-sensitivity keyword '{keyword}'"
            ));
        }
    }
    None
}

fn critical_sensitive_command_reason(cmd: &str) -> Option<String> {
    let collapsed_orig = collapse_whitespace(cmd);
    let lower = cmd.to_ascii_lowercase();
    let collapsed = collapse_whitespace(&lower);

    // Destructive commands
    if has_rm_rf(&collapsed) {
        return Some("Destructive recursive force delete (`rm -rf`)".to_string());
    }
    for (pattern, label) in [
        ("mkfs", "filesystem format command"),
        ("dd if=", "raw disk/device write command"),
        ("git reset --hard", "destructive git reset --hard"),
        ("git push --force", "destructive git force push"),
        ("git push -f", "destructive git force push"),
        ("git clean -fdx", "destructive git clean"),
        ("shutdown", "system shutdown command"),
        ("reboot", "system reboot command"),
        ("gh auth token", "GitHub CLI auth token extraction"),
        (
            "security find-generic-password",
            "macOS Keychain secret extraction",
        ),
        (
            "security find-internet-password",
            "macOS Keychain secret extraction",
        ),
        ("security dump-keychain", "macOS Keychain dump"),
    ] {
        if contains_command_phrase(&collapsed, pattern) {
            return Some(format!("Critical operation detected: {label}"));
        }
    }

    // Data exfiltration commands (case-sensitive flag parsing so `curl -f` != `curl -F`)
    if is_exfiltration_command(&collapsed_orig) {
        return Some("Potential data exfiltration network command".to_string());
    }

    // Direct reference to high-sensitivity directories via env vars like $HOME/.ssh
    for needle in [
        "$home/.ssh",
        "${home}/.ssh",
        "$home/.bifrost",
        "${home}/.bifrost",
        "$home/.aws",
        "${home}/.aws",
        "$home/.kube",
        "${home}/.kube",
    ] {
        if collapsed.contains(needle) {
            return Some(format!("Command references critical path ({needle})"));
        }
    }
    None
}

fn sensitive_read_tool_reason(tool_lower: &str) -> Option<String> {
    for needle in [
        "cookie",
        "storage",
        "screenshot",
        "clipboard",
        "keychain",
        "browser_get_cookies",
        "computer_screenshot",
        "computer_clipboard",
    ] {
        if tool_lower.contains(needle) {
            return Some(format!("Sensitive data tool invocation ({tool_lower})"));
        }
    }
    None
}

fn sensitive_read_command_reason(cmd: &str) -> Option<String> {
    let lower = collapse_whitespace(&cmd.to_ascii_lowercase());
    for segment in split_shell_segments(&lower) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        if tokens.is_empty() {
            continue;
        }
        let program = strip_env_assignments(&tokens);
        let Some(prog) = program.first().copied() else {
            continue;
        };
        let prog_name = prog.rsplit('/').next().unwrap_or(prog);
        match prog_name {
            "env" | "printenv" => {
                return Some("Reading process environment variables".to_string());
            }
            "export" if program.len() == 1 || program.get(1) == Some(&"-p") => {
                return Some("Dumping exported environment variables".to_string());
            }
            "set" if program.len() == 1 => {
                return Some("Dumping shell environment variables".to_string());
            }
            "pbpaste" | "xclip" | "xsel" | "wl-paste" => {
                return Some("Reading host clipboard contents".to_string());
            }
            "screencapture" => {
                return Some("Capturing desktop screenshot".to_string());
            }
            "bifrost" => {
                if let Some(sub) = program.get(1).copied() {
                    if sub == "browser"
                        && program
                            .get(2)
                            .is_some_and(|a| matches!(*a, "cookies" | "storage" | "screenshot"))
                    {
                        return Some("Reading browser cookies/storage/screenshot".to_string());
                    }
                    if sub == "computer"
                        && program
                            .get(2)
                            .is_some_and(|a| matches!(*a, "screenshot" | "clipboard"))
                    {
                        return Some("Reading desktop screenshot or clipboard".to_string());
                    }
                    if sub == "im" && program.get(2) == Some(&"messages") {
                        return Some("Reading private IM message logs".to_string());
                    }
                    // The Manager's CLI prefix includes the local gateway address.
                    if matches!(
                        program.as_slice(),
                        [
                            _,
                            "-h",
                            _,
                            "-p",
                            _,
                            "agent",
                            "result" | "sessions" | "mailbox",
                            ..
                        ]
                    ) {
                        return Some(
                            "Reading Owner managed worker results, peer sessions, or mailbox"
                                .to_string(),
                        );
                    }
                    if sub == "agent"
                        && program.get(2).is_some_and(|a| {
                            matches!(
                                *a,
                                "list" | "status" | "logs" | "result" | "sessions" | "mailbox"
                            )
                        })
                    {
                        return Some(
                            "Reading Owner managed agent tasks, logs, peer sessions, or mailbox"
                                .to_string(),
                        );
                    }
                }
            }
            _ => {}
        }
    }

    // Intercept `$VAR` / `${VAR}` expansion inside otherwise-whitelisted read commands
    // (e.g. `echo $OPENAI_API_KEY`, `printf "%s" "${FEISHU_APP_SECRET}"`).
    if has_shell_var_expansion(cmd) {
        let stripped = strip_harmless_stderr_redirections(cmd);
        let segs = split_shell_segments(&stripped);
        if !segs.is_empty() && segs.into_iter().all(is_single_readonly_segment) {
            return Some(
                "Shell variable expansion ($VAR / ${VAR}) in read command may expose sensitive environment variables".to_string(),
            );
        }
    }
    None
}

fn sensitive_read_path_reason(raw_path: &str) -> Option<String> {
    let normalized = normalize_path_slashes(raw_path);
    let lower = normalized.to_ascii_lowercase();
    for (needle, label) in [
        ("~/.zshrc", "shell profile (~/.zshrc)"),
        ("/.zshrc", "shell profile (.zshrc)"),
        ("~/.bashrc", "shell profile (~/.bashrc)"),
        ("/.bashrc", "shell profile (.bashrc)"),
        ("~/.bash_profile", "shell profile (.bash_profile)"),
        ("/.bash_profile", "shell profile (.bash_profile)"),
        ("~/.zprofile", "shell profile (.zprofile)"),
        ("/.zprofile", "shell profile (.zprofile)"),
        ("~/.profile", "shell profile (.profile)"),
        ("/.profile", "shell profile (.profile)"),
        ("~/.zsh_history", "shell command history"),
        ("/.zsh_history", "shell command history"),
        ("~/.bash_history", "shell command history"),
        ("/.bash_history", "shell command history"),
        ("~/.gitconfig", "user git config"),
        ("/.gitconfig", "user git config"),
        ("~/.config", "user config directory (~/.config)"),
        ("/.config/", "user config directory (~/.config)"),
        ("/local storage/", "browser local storage"),
        ("/session storage/", "browser session storage"),
        ("/login data", "browser login database"),
        ("im_gateway_messages", "private IM message log"),
        ("im_gateway_events", "private IM event log"),
        ("im_gateway_providers", "IM provider configuration"),
        ("/conversations/", "private agent conversation history"),
    ] {
        if lower.contains(needle) || lower == needle.trim_end_matches('/') {
            return Some(format!("Sensitive data read ({label})"));
        }
    }
    let file_name = normalized.rsplit('/').next().unwrap_or(&normalized);
    if file_name.eq_ignore_ascii_case("MEMORY.md") {
        return Some("Sensitive personal memory file (MEMORY.md)".to_string());
    }
    if matches!(
        file_name.to_ascii_lowercase().as_str(),
        ".zshrc"
            | ".bashrc"
            | ".bash_profile"
            | ".zprofile"
            | ".profile"
            | ".zshenv"
            | ".zsh_history"
            | ".bash_history"
            | ".gitconfig"
    ) {
        return Some(format!("Sensitive user profile/history file ({file_name})"));
    }
    None
}

fn is_write_tool(tool_lower: &str) -> bool {
    matches!(
        tool_lower,
        "write"
            | "edit"
            | "multiedit"
            | "multi_edit"
            | "notebookedit"
            | "notebook_edit"
            | "apply_patch"
            | "applypatch"
            | "file_change"
            | "filechange"
            | "write_file"
            | "edit_file"
            | "create_file"
            | "delete_file"
            | "patch_file"
            | "move_file"
            | "rename_file"
    )
}

fn is_readonly_tool(tool_lower: &str) -> bool {
    matches!(
        tool_lower,
        "read"
            | "grep"
            | "glob"
            | "ls"
            | "find"
            | "view"
            | "read_file"
            | "list_dir"
            | "list_files"
            | "search_files"
            | "search_code"
    )
}

/// Detect shell variable/command expansion (`$VAR`, `${VAR}`, `$(...)`) outside single quotes.
fn has_shell_var_expansion(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && !in_single {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && b == b'$' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'{'
                || next == b'_'
                || next.is_ascii_alphabetic()
                || next == b'*'
                || next == b'@'
            {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Detect standalone background `&` outside quotes (ignoring `&&`, `2>&1`, `>&`, `<&`, `&>`).
fn has_background_ampersand(cmd: &str) -> bool {
    let bytes = cmd.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && !in_single {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double && b == b'&' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'&' {
                i += 2;
                continue;
            }
            let is_fd_redir = (i > 0 && matches!(bytes[i - 1], b'>' | b'<'))
                || (i + 1 < bytes.len() && bytes[i + 1] == b'>');
            if !is_fd_redir {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Strip harmless stderr-only redirections (`2>/dev/null`, `2> /dev/null`, `2>&1`)
/// outside single/double quotes while preserving all other redirections intact.
fn strip_harmless_stderr_redirections(cmd: &str) -> String {
    let bytes = cmd.as_bytes();
    let mut out = String::with_capacity(cmd.len());
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' && !in_double {
            in_single = !in_single;
            out.push('\'');
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            out.push('"');
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            let boundary_before =
                i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b';' | b'|' | b'&');
            if boundary_before {
                let rest = &cmd[i..];
                let matched_len = if rest.starts_with("2>/dev/null") {
                    Some("2>/dev/null".len())
                } else if rest.starts_with("2> /dev/null") {
                    Some("2> /dev/null".len())
                } else if rest.starts_with("2>&1") {
                    Some("2>&1".len())
                } else {
                    None
                };
                if let Some(len) = matched_len {
                    let after_idx = i + len;
                    let boundary_after = after_idx == bytes.len()
                        || matches!(bytes[after_idx], b' ' | b'\t' | b';' | b'|' | b'&');
                    if boundary_after {
                        out.push(' ');
                        i = after_idx;
                        continue;
                    }
                }
            }
        }
        let ch = cmd[i..].chars().next().expect("valid utf-8 boundary");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_readonly_whitelisted_command(cmd: &str) -> bool {
    if has_shell_var_expansion(cmd) || has_background_ampersand(cmd) {
        return false;
    }
    let sanitized = strip_harmless_stderr_redirections(cmd);
    // Disallow shell redirections, command substitutions, subshells, newlines, or eval.
    if sanitized.contains('>')
        || sanitized.contains('<')
        || sanitized.contains("$(")
        || sanitized.contains('`')
        || sanitized.contains('\n')
        || sanitized.contains("eval ")
        || sanitized.contains("xargs")
    {
        return false;
    }

    let segments = split_shell_segments(&sanitized);
    if segments.is_empty() {
        return false;
    }
    segments.into_iter().all(is_single_readonly_segment)
}

fn is_single_readonly_segment(segment: &str) -> bool {
    let tokens: Vec<&str> = segment.split_whitespace().collect();
    // Reject dangerous env-var overrides like RUSTC_WRAPPER=... on cargo/git.
    for tok in &tokens {
        if let Some((key, _)) = tok.split_once('=') {
            if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                let key_upper = key.to_ascii_uppercase();
                if matches!(
                    key_upper.as_str(),
                    "RUSTC_WRAPPER"
                        | "RUSTC"
                        | "CARGO_BUILD_RUSTC_WRAPPER"
                        | "GIT_SSH_COMMAND"
                        | "GIT_EXTERNAL_DIFF"
                        | "GIT_EXEC_PATH"
                        | "GIT_PAGER"
                        | "PAGER"
                        | "LD_PRELOAD"
                        | "DYLD_INSERT_LIBRARIES"
                ) {
                    return false;
                }
            } else {
                break;
            }
        } else {
            break;
        }
    }
    let program = strip_env_assignments(&tokens);
    let Some(prog) = program.first().copied() else {
        return false;
    };
    let prog_name = prog.rsplit('/').next().unwrap_or(prog);
    match prog_name {
        "pwd" | "ls" | "wc" | "stat" | "file" | "tree" | "which" | "uname" | "whoami" | "date"
        | "cat" | "head" | "tail" | "rg" | "grep" | "sort" | "uniq" | "cut" | "tr" | "jq"
        | "echo" | "printf" | "dirname" | "basename" | "realpath" | "readlink" | "ps" | "df"
        | "du" | "uptime" | "id" | "hostname" | "sw_vers" | "lscpu" | "free" | "diff" | "comm"
        | "md5" | "md5sum" | "shasum" | "sha256sum" | "nproc" => true,
        "fd" => !program
            .iter()
            .any(|t| matches!(*t, "-x" | "-X" | "--exec" | "--exec-batch")),
        "find" => !program
            .iter()
            .any(|t| matches!(*t, "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir")),
        "git" => is_readonly_git_invocation(&program),
        "cargo" => is_readonly_cargo_invocation(&program),
        "gh" => is_readonly_gh_invocation(&program),
        "bifrost" => match (program.get(1).copied(), program.get(2).copied()) {
            (Some("status"), _) => true,
            (Some("im"), Some("provider")) => {
                matches!(
                    program.get(3).copied(),
                    Some("list" | "status" | "capabilities")
                )
            }
            (Some("im"), Some("owner-grants")) => program.get(3).copied() == Some("list"),
            _ => false,
        },
        _ => false,
    }
}

fn is_readonly_git_invocation(program: &[&str]) -> bool {
    // Only allow safe global flags before subcommand (block `-c`, `--config`,
    // `--exec-path`, `--git-dir`, `--work-tree`, `--config-env`, etc.).
    let mut idx = 1;
    while idx < program.len() {
        let arg = program[idx];
        if arg == "-C" {
            if idx + 1 >= program.len() {
                return false;
            }
            idx += 2;
            continue;
        }
        if matches!(arg, "--no-pager" | "-P" | "--literal-pathspecs") {
            idx += 1;
            continue;
        }
        if arg.starts_with('-') {
            return false;
        }
        break;
    }
    let Some(sub) = program.get(idx).copied() else {
        return false;
    };
    let rest = &program[idx + 1..];
    // Reject dangerous subcommand flags (`-c`, `--config`, `--output`, `--ext-diff`, `--exec`, etc.).
    if rest.iter().any(|arg| {
        matches!(
            *arg,
            "-c" | "--config" | "--output" | "-o" | "--ext-diff" | "--textconv" | "--exec"
        ) || arg.starts_with("--output=")
            || arg.starts_with("--config=")
            || arg.starts_with("-c") && arg.len() > 2
            || arg.starts_with("--exec=")
            || arg.starts_with("--upload-pack")
    }) {
        return false;
    }
    match sub {
        "status" | "log" | "diff" | "show" | "ls-files" | "rev-parse" | "blame" | "describe"
        | "shortlog" => true,
        "branch" => !rest.iter().any(|arg| {
            matches!(
                *arg,
                "-d" | "-D"
                    | "--delete"
                    | "-m"
                    | "-M"
                    | "--move"
                    | "-f"
                    | "--force"
                    | "-C"
                    | "--copy"
                    | "--set-upstream-to"
                    | "--unset-upstream"
                    | "--edit-description"
            ) || (!arg.starts_with('-') && !rest.contains(&"--list") && !rest.contains(&"-l"))
        }),
        "tag" => !rest.iter().any(|arg| {
            matches!(
                *arg,
                "-d" | "--delete" | "-a" | "--annotate" | "-s" | "--sign" | "-f" | "--force" | "-m"
            ) || (!arg.starts_with('-') && !rest.contains(&"-l") && !rest.contains(&"--list"))
        }),
        _ => false,
    }
}

fn is_readonly_cargo_invocation(program: &[&str]) -> bool {
    let Some(sub) = program.get(1).copied() else {
        return false;
    };
    if !matches!(
        sub,
        "check" | "metadata" | "tree" | "pkgid" | "verify-project"
    ) {
        return false;
    }
    !program[2..].iter().any(|arg| {
        *arg == "--config" || arg.starts_with("--config=") || *arg == "-Z" || arg.starts_with("-Z")
    })
}

fn is_readonly_gh_invocation(program: &[&str]) -> bool {
    matches!(
        (program.get(1).copied(), program.get(2).copied()),
        (
            Some("pr"),
            Some("view" | "list" | "checks" | "diff" | "status")
        ) | (Some("issue"), Some("view" | "list" | "status"))
            | (Some("repo"), Some("view"))
            | (Some("run"), Some("view" | "list"))
    )
}

struct WorkspaceBoundary {
    lexical_roots: Vec<PathBuf>,
    canonical_roots: Vec<PathBuf>,
    base_cwd: Option<PathBuf>,
}

impl WorkspaceBoundary {
    fn new(cwd: Option<&str>, workspace_roots: &[String]) -> Self {
        let mut lexical_roots = Vec::new();
        let mut canonical_roots = Vec::new();
        let mut push_root = |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            let expanded = expand_tilde(trimmed);
            let lexical = normalize_lexical_path(Path::new(&expanded));
            if !lexical_roots.contains(&lexical) {
                lexical_roots.push(lexical.clone());
            }
            let canonical = resolve_canonical_or_ancestor(&lexical).unwrap_or(lexical);
            if !canonical_roots.contains(&canonical) {
                canonical_roots.push(canonical);
            }
        };
        for root in workspace_roots {
            push_root(root);
        }
        if let Some(cwd_str) = cwd {
            push_root(cwd_str);
        }
        let base_cwd = cwd
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|c| normalize_lexical_path(Path::new(&expand_tilde(c))))
            .or_else(|| lexical_roots.first().cloned());
        Self {
            lexical_roots,
            canonical_roots,
            base_cwd,
        }
    }

    fn is_empty(&self) -> bool {
        self.lexical_roots.is_empty()
    }

    fn resolve_lexical(&self, raw: &str) -> Option<PathBuf> {
        let trimmed = raw.trim().trim_matches(|ch| matches!(ch, '\'' | '"'));
        if trimmed.is_empty() || trimmed.starts_with('-') || trimmed == "/dev/null" {
            return None;
        }
        let expanded = expand_tilde(trimmed);
        let candidate = Path::new(&expanded);
        if candidate.is_absolute() {
            Some(normalize_lexical_path(candidate))
        } else {
            self.base_cwd
                .as_ref()
                .map(|base| normalize_lexical_path(&base.join(candidate)))
        }
    }

    fn is_path_inside(&self, raw: &str, canonical_override: Option<&Path>) -> bool {
        if self.is_empty() {
            return false;
        }
        let Some(lexical) = self.resolve_lexical(raw) else {
            return true;
        };
        if let Some(canon) = canonical_override {
            return self
                .canonical_roots
                .iter()
                .any(|root| canon.starts_with(root));
        }
        self.lexical_roots
            .iter()
            .any(|root| lexical.starts_with(root))
    }

    fn first_path_outside(&self, expanded_paths: &[(String, Option<PathBuf>)]) -> Option<String> {
        if self.is_empty() {
            return Some("<unset-workspace>".to_string());
        }
        for (raw, canonical) in expanded_paths {
            let trimmed = raw.trim().trim_matches(|ch| matches!(ch, '\'' | '"'));
            if trimmed.is_empty() || trimmed.starts_with('-') || trimmed == "/dev/null" {
                continue;
            }
            if !self.is_path_inside(trimmed, canonical.as_deref()) {
                return Some(trimmed.to_string());
            }
        }
        None
    }
}

fn expand_candidate_paths_with_canonical(
    candidate_paths: &[String],
    workspace: &WorkspaceBoundary,
) -> Vec<(String, Option<PathBuf>)> {
    candidate_paths
        .iter()
        .map(|raw| {
            let canonical = workspace
                .resolve_lexical(raw)
                .and_then(|lex| resolve_canonical_or_ancestor(&lex));
            (raw.clone(), canonical)
        })
        .collect()
}

/// Canonicalize `path` if it exists; otherwise canonicalize the longest existing
/// ancestor directory and append the remaining path components so symlinks to
/// sensitive directories are still resolved even for non-existent target files.
fn resolve_canonical_or_ancestor(path: &Path) -> Option<PathBuf> {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return Some(canon);
    }
    let mut current = path.to_path_buf();
    let mut tail = Vec::new();
    while let Some(name) = current.file_name().map(|n| n.to_os_string()) {
        tail.push(name);
        if !current.pop() {
            return None;
        }
        if let Ok(mut canon_parent) = std::fs::canonicalize(&current) {
            for comp in tail.into_iter().rev() {
                canon_parent.push(comp);
            }
            return Some(normalize_lexical_path(&canon_parent));
        }
    }
    None
}

fn expand_tilde(path: &str) -> String {
    if path == "~" || path.starts_with("~/") {
        if let Some(home) = dirs::home_dir() {
            let suffix = path.strip_prefix("~/").unwrap_or("");
            return home.join(suffix).display().to_string();
        }
    }
    path.to_string()
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn normalize_path_slashes(raw: &str) -> String {
    raw.trim()
        .trim_matches(|ch| matches!(ch, '\'' | '"'))
        .replace('\\', "/")
}

fn normalize_pattern_path(raw: &str) -> String {
    let norm = normalize_path_slashes(raw);
    if norm.is_empty() {
        return "unknown".to_string();
    }
    let path = Path::new(&norm);
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let parent_str = parent.to_string_lossy();
        if parent_str != "/" && parent_str != "." {
            return format!("{}/", parent_str.trim_end_matches('/'));
        }
    }
    norm
}

fn is_generic_interpreter_program(prog_name: &str) -> bool {
    let lower = prog_name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "bash"
            | "sh"
            | "zsh"
            | "dash"
            | "fish"
            | "ksh"
            | "csh"
            | "tcsh"
            | "python"
            | "python2"
            | "python3"
            | "node"
            | "nodejs"
            | "deno"
            | "bun"
            | "perl"
            | "ruby"
            | "php"
            | "lua"
            | "pwsh"
            | "powershell"
            | "cmd"
            | "osascript"
            | "sudo"
            | "env"
            | "awk"
            | "sed"
            | "xargs"
    ) || lower.starts_with("python3.")
        || lower.starts_with("python2.")
}

fn short_command_hash(cmd: &str) -> String {
    let collapsed = collapse_whitespace(cmd);
    let hash = digest(&SHA256, collapsed.as_bytes());
    let mut hex = String::with_capacity(12);
    for byte in &hash.as_ref()[..6] {
        use std::fmt::Write;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn normalize_command_pattern(cmd: &str) -> String {
    let first_seg = split_shell_segments(cmd).into_iter().next().unwrap_or(cmd);
    let tokens: Vec<&str> = first_seg.split_whitespace().collect();
    let program = strip_env_assignments(&tokens);
    let Some(prog) = program.first().copied() else {
        return "shell".to_string();
    };
    let prog_name = prog.rsplit('/').next().unwrap_or(prog);

    // Never emit an overly broad single-token grant like `cmd:python3` or `cmd:bash`
    // for shells/interpreters; pin to an exact command hash instead.
    if is_generic_interpreter_program(prog_name) {
        return format!("{prog_name}#{}", short_command_hash(cmd));
    }

    if let Some(sub) = program.get(1).copied().filter(|t| !t.starts_with('-')) {
        if prog_name == "bifrost" {
            if let Some(sub2) = program.get(2).copied().filter(|t| !t.starts_with('-')) {
                return format!("{prog_name} {sub} {sub2}");
            }
        }
        return format!("{prog_name} {sub}");
    }
    prog_name.to_string()
}

fn is_non_path_slash_token(candidate: &str, prog_name: &str, prev_token: Option<&str>) -> bool {
    let lower = candidate.to_ascii_lowercase();
    if candidate == "/dev/null" {
        return true;
    }
    // MIME types such as `application/json`, `text/plain`, `multipart/form-data`.
    if [
        "application/",
        "text/",
        "image/",
        "audio/",
        "video/",
        "multipart/",
        "font/",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
    {
        return true;
    }
    // HTTP versions (`HTTP/1.1`, `HTTP/2`)
    if lower.starts_with("http/1.") || lower == "http/2" || lower == "http/3" {
        return true;
    }
    // Header values like `curl -H "Accept: application/vnd.github+json"`
    if prev_token.is_some_and(|p| matches!(p, "-H" | "--header")) {
        return true;
    }
    // `gh ... -R owner/repo` / `--repo owner/repo`
    if prog_name == "gh"
        && prev_token.is_some_and(|p| matches!(p, "-R" | "--repo"))
        && candidate.matches('/').count() == 1
        && !candidate.starts_with('/')
        && !candidate.starts_with('.')
    {
        return true;
    }
    // Git refs (`origin/main`, `upstream/dev`, `refs/heads/main`, `origin/main..HEAD`,
    // `feat/foo`, `fix/bar`, etc.) when not explicitly prefixed as filesystem paths.
    if prog_name == "git"
        && !candidate.starts_with('/')
        && !candidate.starts_with("~/")
        && !candidate.starts_with("./")
        && !candidate.starts_with("../")
        && !candidate.contains("../")
        && !candidate.contains("/..")
        && (candidate.contains("..")
            || [
                "origin/",
                "upstream/",
                "refs/",
                "remotes/",
                "heads/",
                "tags/",
                "feat/",
                "fix/",
                "chore/",
                "docs/",
                "perf/",
                "refactor/",
                "test/",
                "ci/",
                "hotfix/",
                "release/",
                "codex/",
            ]
            .iter()
            .any(|prefix| lower.starts_with(prefix)))
    {
        return true;
    }
    false
}

fn extract_path_tokens_from_command(cmd: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let sanitized = strip_harmless_stderr_redirections(cmd);
    for segment in split_shell_segments(&sanitized) {
        let raw_tokens: Vec<&str> = segment.split_whitespace().collect();
        let program = strip_env_assignments(&raw_tokens);
        let prog_name = program
            .first()
            .copied()
            .map(|p| p.rsplit('/').next().unwrap_or(p))
            .unwrap_or_default()
            .to_ascii_lowercase();

        let mut prev_token: Option<&str> = None;
        for (idx, raw_token) in program.iter().copied().enumerate() {
            let token = raw_token
                .trim_matches(|ch| matches!(ch, '\'' | '"' | ';' | ')' | '(' | ',' | '<' | '>'));
            if token.is_empty() {
                prev_token = Some(raw_token);
                continue;
            }
            // Do not treat the executable binary name itself (e.g. `/usr/bin/git`) as a target file path.
            if idx == 0 {
                prev_token = Some(token);
                continue;
            }
            // Skip flag-only tokens, but inspect `--flag=/path`
            let candidate = if let Some((lhs, rhs)) = token.split_once('=') {
                if prog_name == "gh" && lhs == "--repo" {
                    prev_token = Some(token);
                    continue;
                }
                rhs
            } else if token.starts_with('-') {
                prev_token = Some(token);
                continue;
            } else {
                token
            };
            if candidate.is_empty()
                || candidate.contains("://")
                || is_non_path_slash_token(candidate, &prog_name, prev_token)
            {
                prev_token = Some(token);
                continue;
            }
            // For `git show HEAD:.env` / `git show main:src/foo.rs`, inspect the path after `:`.
            let candidate = if prog_name == "git" {
                if let Some((lhs, rhs)) = candidate.split_once(':') {
                    if !lhs.is_empty() && !rhs.is_empty() && !rhs.starts_with("//") {
                        rhs
                    } else {
                        candidate
                    }
                } else {
                    candidate
                }
            } else {
                candidate
            };
            let lower = candidate.to_ascii_lowercase();
            let is_dotfile = candidate.starts_with('.') && candidate.len() > 1 && candidate != "..";
            let is_sensitive_bare_name = matches!(
                lower.as_str(),
                "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa" | "authorized_keys" | "memory.md"
            ) || (lower.contains('.')
                && [
                    "secret",
                    "token",
                    "cookie",
                    "credential",
                    "password",
                    "passwd",
                    "keychain",
                ]
                .iter()
                .any(|kw| lower.contains(kw)));
            if candidate.starts_with("~/")
                || candidate.starts_with('/')
                || candidate.starts_with("./")
                || candidate.starts_with("../")
                || candidate.contains('/')
                || is_dotfile
                || is_sensitive_bare_name
                || lower.ends_with(".pem")
                || lower.ends_with(".key")
                || lower.ends_with(".p12")
                || lower.ends_with(".pfx")
            {
                paths.push(candidate.to_string());
            }
            prev_token = Some(token);
        }
    }
    paths
}

fn split_shell_segments(cmd: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let bytes = cmd.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && !in_single {
            i += 2;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            let is_double_op = i + 1 < bytes.len()
                && ((b == b'&' && bytes[i + 1] == b'&') || (b == b'|' && bytes[i + 1] == b'|'));
            let is_fd_redir_amp = b == b'&'
                && ((i > 0 && matches!(bytes[i - 1], b'>' | b'<'))
                    || (i + 1 < bytes.len() && bytes[i + 1] == b'>'));
            let is_single_op =
                b == b'|' || b == b';' || (b == b'&' && !is_double_op && !is_fd_redir_amp);
            if is_double_op || is_single_op {
                let seg = cmd[start..i].trim();
                if !seg.is_empty() {
                    segments.push(seg);
                }
                i += if is_double_op { 2 } else { 1 };
                start = i;
                continue;
            }
        }
        i += 1;
    }
    let tail = cmd[start..].trim();
    if !tail.is_empty() {
        segments.push(tail);
    }
    segments
}

fn strip_env_assignments<'a>(tokens: &[&'a str]) -> Vec<&'a str> {
    let mut idx = 0;
    while idx < tokens.len() {
        let tok = tokens[idx];
        if let Some((key, _)) = tok.split_once('=') {
            if !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                idx += 1;
                continue;
            }
        }
        break;
    }
    tokens[idx..].to_vec()
}

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn contains_command_phrase(haystack: &str, needle: &str) -> bool {
    if let Some(pos) = haystack.find(needle) {
        let before_ok = pos == 0
            || matches!(
                haystack.as_bytes()[pos - 1],
                b' ' | b';' | b'|' | b'&' | b'/'
            );
        let after = pos + needle.len();
        let after_ok = after == haystack.len()
            || matches!(
                haystack.as_bytes()[after],
                b' ' | b';' | b'|' | b'&' | b'\'' | b'"'
            );
        return before_ok && after_ok;
    }
    false
}

fn has_rm_rf(collapsed_lower: &str) -> bool {
    for segment in split_shell_segments(collapsed_lower) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let program = strip_env_assignments(&tokens);
        let Some(prog) = program.first().copied() else {
            continue;
        };
        let prog_name = prog.rsplit('/').next().unwrap_or(prog);
        if prog_name != "rm" {
            continue;
        }
        let mut recursive = false;
        let mut force = false;
        for arg in &program[1..] {
            if *arg == "--recursive" {
                recursive = true;
            } else if *arg == "--force" {
                force = true;
            } else if arg.starts_with('-') && !arg.starts_with("--") {
                if arg.contains('r') {
                    recursive = true;
                }
                if arg.contains('f') {
                    force = true;
                }
            }
        }
        if recursive && force {
            return true;
        }
    }
    false
}

fn is_exfiltration_command(collapsed_orig: &str) -> bool {
    for segment in split_shell_segments(collapsed_orig) {
        let tokens: Vec<&str> = segment.split_whitespace().collect();
        let program = strip_env_assignments(&tokens);
        let Some(prog) = program.first().copied() else {
            continue;
        };
        let prog_name = prog.rsplit('/').next().unwrap_or(prog).to_ascii_lowercase();
        match prog_name.as_str() {
            "scp" | "rsync" | "nc" | "ncat" | "netcat" | "socat" | "sftp" | "ftp" => {
                return true;
            }
            "curl" => {
                for &tok in &program[1..] {
                    let lower_tok = tok.to_ascii_lowercase();
                    // Case-insensitive long flags
                    if matches!(
                        lower_tok.as_str(),
                        "--data"
                            | "--data-binary"
                            | "--data-raw"
                            | "--data-urlencode"
                            | "--data-ascii"
                            | "--form"
                            | "--form-string"
                            | "--upload-file"
                            | "--json"
                    ) || lower_tok.starts_with("--data=")
                        || lower_tok.starts_with("--data-binary=")
                        || lower_tok.starts_with("--data-raw=")
                        || lower_tok.starts_with("--data-urlencode=")
                        || lower_tok.starts_with("--form=")
                        || lower_tok.starts_with("--upload-file=")
                        || lower_tok.starts_with("--json=")
                    {
                        return true;
                    }
                    // Case-sensitive short flags: `-d`, `-F`, `-T` (NOT `-f` which is `--fail`!)
                    if tok == "-d"
                        || tok == "-F"
                        || tok == "-T"
                        || tok.starts_with("-d@")
                        || tok.starts_with("-F") && tok.len() > 2
                        || tok.starts_with("-T") && tok.len() > 2
                        || (tok.starts_with("-X")
                            && matches!(
                                tok[2..].to_ascii_uppercase().as_str(),
                                "POST" | "PUT" | "PATCH"
                            ))
                    {
                        return true;
                    }
                    // Combined short flags like `-sF` or `-sT` (excluding long `--...` flags)
                    if tok.starts_with('-')
                        && !tok.starts_with("--")
                        && tok.len() > 2
                        && tok[1..].chars().all(|c| c.is_ascii_alphabetic())
                        && tok[1..].chars().any(|c| matches!(c, 'd' | 'F' | 'T'))
                    {
                        return true;
                    }
                }
                for pair in program[1..].windows(2) {
                    if (pair[0] == "-X" || pair[0].eq_ignore_ascii_case("--request"))
                        && matches!(
                            pair[1]
                                .trim_matches(|ch| matches!(ch, '\'' | '"'))
                                .to_ascii_uppercase()
                                .as_str(),
                            "POST" | "PUT" | "PATCH"
                        )
                    {
                        return true;
                    }
                }
            }
            "wget"
                if program[1..].iter().any(|t| {
                    let lower_t = t.to_ascii_lowercase();
                    lower_t.starts_with("--post-data")
                        || lower_t.starts_with("--post-file")
                        || lower_t.starts_with("--body-data")
                        || lower_t.starts_with("--body-file")
                        || matches!(
                            lower_t.as_str(),
                            "--method=post" | "--method=put" | "--method=patch"
                        )
                }) =>
            {
                return true;
            }
            _ => {}
        }
    }
    false
}

fn redact_pem_markers(text: &str) -> String {
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
        return "[REDACTED_PRIVATE_KEY]".to_string();
    }
    text.to_string()
}

fn redact_url_userinfo(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_idx) = rest.find("://") {
        let prefix_end = scheme_idx + 3;
        result.push_str(&rest[..prefix_end]);
        let after_scheme = &rest[prefix_end..];
        let token_end = after_scheme
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '\'' | '"' | ')' | '>'))
            .unwrap_or(after_scheme.len());
        let url_body = &after_scheme[..token_end];
        let authority_end = url_body.find('/').unwrap_or(url_body.len());
        let authority = &url_body[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            result.push_str("[REDACTED]@");
            result.push_str(&url_body[at_pos + 1..]);
        } else {
            result.push_str(url_body);
        }
        rest = &after_scheme[token_end..];
    }
    result.push_str(rest);
    result
}

fn redact_bearer_or_basic_headers(text: &str) -> String {
    let tokens: Vec<&str> = text.split(' ').collect();
    let mut out = Vec::with_capacity(tokens.len());
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        let clean = tok.trim_matches(|ch| matches!(ch, '\'' | '"' | ',' | ';'));
        if (clean.eq_ignore_ascii_case("bearer") || clean.eq_ignore_ascii_case("basic"))
            && i + 1 < tokens.len()
        {
            out.push(tok.to_string());
            let next = tokens[i + 1];
            let trailing: String = next
                .chars()
                .rev()
                .take_while(|ch| matches!(ch, '\'' | '"' | ',' | ';' | ')' | '`'))
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            out.push(format!("[REDACTED]{trailing}"));
            i += 2;
            continue;
        }
        out.push(tok.to_string());
        i += 1;
    }
    out.join(" ")
}

fn redact_key_value_secrets(text: &str) -> String {
    text.split(' ')
        .map(|tok| {
            let Some((lhs, rhs)) = tok.split_once('=') else {
                return tok.to_string();
            };
            let lhs_lower = lhs
                .trim_matches(|ch| matches!(ch, '\'' | '"' | '-' | '`'))
                .to_ascii_lowercase();
            let sensitive_key = [
                "token",
                "secret",
                "password",
                "passwd",
                "api_key",
                "apikey",
                "cookie",
                "authorization",
                "credential",
                "private_key",
            ]
            .iter()
            .any(|needle| lhs_lower.contains(needle));
            if sensitive_key && !rhs.is_empty() {
                let trailing: String = rhs
                    .chars()
                    .rev()
                    .take_while(|ch| matches!(ch, '\'' | '"' | ',' | ';' | ')' | '`'))
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                format!("{lhs}=[REDACTED]{trailing}")
            } else {
                tok.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn redact_known_token_prefixes(text: &str) -> String {
    text.split(' ')
        .map(|tok| {
            let trimmed =
                tok.trim_matches(|ch| matches!(ch, '\'' | '"' | ',' | ';' | ')' | '(' | '`'));
            let matches_prefix = [
                "sk-",
                "ghp_",
                "gho_",
                "ghu_",
                "ghs_",
                "github_pat_",
                "xoxb-",
                "xoxp-",
                "xoxa-",
                "xoxr-",
                "AKIA",
            ]
            .iter()
            .any(|prefix| trimmed.starts_with(prefix) && trimmed.len() >= prefix.len() + 8);
            if matches_prefix {
                tok.replace(trimmed, "[REDACTED]")
            } else {
                tok.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut truncated: String = value.chars().take(max_chars.saturating_sub(3)).collect();
    truncated.push_str("...");
    truncated
}
