use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use colored::Colorize;
use serde::Deserialize;

use bifrost_core::BifrostError;

include!(concat!(env!("OUT_DIR"), "/embedded_skills.rs"));

const PRIMARY_SKILL_NAME: &str = "bifrost";
const LEGACY_REMOTE_SKILL_NAME: &str = "bifrost-remote";
const SKILLS_TREE_API_URL: &str =
    "https://api.github.com/repos/bifrost-proxy/bifrost/git/trees/main?recursive=1";
const SKILLS_RAW_BASE_URL: &str =
    "https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/skills";

#[derive(Debug, Clone, PartialEq, Eq)]
struct SkillFile {
    skill_name: String,
    rel_path: String,
    content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SkillBundle {
    files: Vec<SkillFile>,
}

impl SkillBundle {
    fn from_embedded() -> Self {
        let files = EMBEDDED_SKILL_FILES
            .iter()
            .map(|entry| SkillFile {
                skill_name: entry.skill_name.to_string(),
                rel_path: entry.rel_path.to_string(),
                content: entry.content.to_string(),
            })
            .collect();
        Self { files }
    }

    fn grouped_by_skill(&self) -> BTreeMap<&str, Vec<&SkillFile>> {
        let mut grouped: BTreeMap<&str, Vec<&SkillFile>> = BTreeMap::new();
        for file in &self.files {
            grouped
                .entry(file.skill_name.as_str())
                .or_default()
                .push(file);
        }
        grouped
    }

    fn contains_skill(&self, skill_name: &str) -> bool {
        self.files.iter().any(|file| file.skill_name == skill_name)
    }

    fn total_bytes(&self) -> usize {
        self.files.iter().map(|file| file.content.len()).sum()
    }
}

#[derive(Debug, Deserialize)]
struct GitTreeResponse {
    #[serde(default)]
    truncated: bool,
    #[serde(default)]
    tree: Vec<GitTreeEntry>,
}

#[derive(Debug, Clone, Deserialize)]
struct GitTreeEntry {
    path: String,
    #[serde(rename = "type")]
    entry_type: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AiTool {
    Universal,
    ClaudeCode,
    Codex,
    Trae,
    Cursor,
    OpenCode,
}

impl AiTool {
    fn all() -> Vec<AiTool> {
        vec![
            AiTool::Universal,
            AiTool::ClaudeCode,
            AiTool::Codex,
            AiTool::Trae,
            AiTool::Cursor,
            AiTool::OpenCode,
        ]
    }

    fn default_global_dirs(&self) -> Vec<PathBuf> {
        let home = bifrost_automation::agent_mcp::resolve_agent_home_dir()
            .unwrap_or_else(|| PathBuf::from("~"));
        match self {
            AiTool::Universal => vec![home.join(".agents").join("skills").join(PRIMARY_SKILL_NAME)],
            AiTool::ClaudeCode => {
                vec![home.join(".claude").join("skills").join(PRIMARY_SKILL_NAME)]
            }
            AiTool::Codex => vec![home.join(".codex").join("skills").join(PRIMARY_SKILL_NAME)],
            AiTool::Trae => vec![home.join(".trae").join("skills").join(PRIMARY_SKILL_NAME)],
            AiTool::Cursor => vec![home.join(".cursor").join("skills").join(PRIMARY_SKILL_NAME)],
            AiTool::OpenCode => vec![home
                .join(".config")
                .join("opencode")
                .join("skills")
                .join(PRIMARY_SKILL_NAME)],
        }
    }

    fn project_local_dirs(&self, base: &Path) -> Vec<PathBuf> {
        match self {
            AiTool::Universal => vec![base.join(".agents").join("skills").join(PRIMARY_SKILL_NAME)],
            AiTool::ClaudeCode => {
                vec![base.join(".claude").join("skills").join(PRIMARY_SKILL_NAME)]
            }
            AiTool::Codex => vec![base.join(".codex").join("skills").join(PRIMARY_SKILL_NAME)],
            AiTool::Trae => vec![base.join(".trae").join("skills").join(PRIMARY_SKILL_NAME)],
            AiTool::Cursor => vec![base.join(".cursor").join("skills").join(PRIMARY_SKILL_NAME)],
            AiTool::OpenCode => {
                vec![base
                    .join(".opencode")
                    .join("skills")
                    .join(PRIMARY_SKILL_NAME)]
            }
        }
    }

    fn wrap_content(&self, raw_content: &str) -> String {
        raw_content.to_string()
    }
}

impl fmt::Display for AiTool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AiTool::Universal => write!(f, "Universal Agent Skills"),
            AiTool::ClaudeCode => write!(f, "Claude Code"),
            AiTool::Codex => write!(f, "Codex"),
            AiTool::Trae => write!(f, "TRAE / TraeX"),
            AiTool::Cursor => write!(f, "Cursor"),
            AiTool::OpenCode => write!(f, "OpenCode"),
        }
    }
}

fn parse_tool(s: &str) -> Result<Vec<AiTool>, BifrostError> {
    match s.to_lowercase().replace(' ', "-").as_str() {
        "all" => Ok(AiTool::all()),
        "universal" | "agent-skills" => Ok(vec![AiTool::Universal]),
        "claude-code" | "claude" => Ok(vec![AiTool::ClaudeCode]),
        "codex" => Ok(vec![AiTool::Codex]),
        "trae" | "traex" | "trae-cli" | "traecli" => Ok(vec![AiTool::Trae]),
        "cursor" => Ok(vec![AiTool::Cursor]),
        "opencode" | "open-code" => Ok(vec![AiTool::OpenCode]),
        _ => Err(BifrostError::Config(format!(
            "Unknown tool: '{}'. Available: universal, claude-code, codex, trae, cursor, opencode, all",
            s
        ))),
    }
}

fn format_io_error(err: &io::Error, path: &Path, operation: &str) -> BifrostError {
    let path_display = path.display();
    match err.kind() {
        io::ErrorKind::PermissionDenied => BifrostError::Io(io::Error::new(
            err.kind(),
            format!(
                "Permission denied: cannot {operation} '{path_display}'. \
                 Try running with sudo or choose a different directory with --dir <path>"
            ),
        )),
        io::ErrorKind::NotFound => BifrostError::Io(io::Error::new(
            err.kind(),
            format!(
                "Path not found: '{path_display}' does not exist and cannot be created. \
                 Verify the path is correct or use --dir <path> to specify a different location."
            ),
        )),
        io::ErrorKind::AlreadyExists => BifrostError::Io(io::Error::new(
            err.kind(),
            format!("Path conflict: '{path_display}' already exists as a different type. ({err})"),
        )),
        _ => {
            let raw = err.raw_os_error();
            let os_hint = raw
                .map(|code| format!(" (OS error {code})"))
                .unwrap_or_default();
            let lower = err.to_string().to_lowercase();
            let hint = if lower.contains("no space") || lower.contains("disk full") {
                " Hint: the disk may be full — free up space and retry."
            } else if lower.contains("name too long") || lower.contains("file name too long") {
                " Hint: the file path is too long — use --dir <path> with a shorter path."
            } else if lower.contains("read-only") {
                " Hint: the filesystem is read-only — choose a writable location with --dir <path>."
            } else {
                ""
            };
            BifrostError::Io(io::Error::new(
                err.kind(),
                format!("Failed to {operation} '{path_display}': {err}{os_hint}.{hint}"),
            ))
        }
    }
}

fn validate_safe_rel_path(rel_path: &str) -> Result<Vec<&str>, String> {
    if rel_path.is_empty()
        || rel_path.starts_with('/')
        || rel_path.ends_with('/')
        || rel_path.contains('\\')
        || rel_path.contains('\0')
        || rel_path.contains(':')
    {
        return Err(format!("Unsafe relative skill path: '{rel_path}'"));
    }

    let mut segments = Vec::new();
    for segment in rel_path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("Unsafe relative skill path: '{rel_path}'"));
        }
        segments.push(segment);
    }

    Ok(segments)
}

fn safe_join_rel_path(base_dir: &Path, rel_path: &str) -> Result<PathBuf, BifrostError> {
    let segments = validate_safe_rel_path(rel_path).map_err(BifrostError::Config)?;
    let mut joined = base_dir.to_path_buf();
    for segment in segments {
        joined.push(segment);
    }
    Ok(joined)
}

fn parse_remote_skill_tree_path(tree_path: &str) -> Result<Option<(String, String)>, String> {
    let Some(rest) = tree_path.strip_prefix("skills/") else {
        return Ok(None);
    };

    let segments = validate_safe_rel_path(rest)?;
    if segments.iter().any(|seg| seg.starts_with('.')) {
        return Ok(None);
    }
    if segments.len() < 2 {
        return Ok(None);
    }

    let skill_name = segments[0].to_string();
    let rel_path = segments[1..].join("/");
    Ok(Some((skill_name, rel_path)))
}

fn extract_remote_skill_entries(resp: &GitTreeResponse) -> Result<Vec<(String, String)>, String> {
    if resp.truncated {
        return Err("GitHub repository tree response was truncated".to_string());
    }

    let mut unique_entries: BTreeSet<(String, String)> = BTreeSet::new();
    let mut skills_seen: BTreeSet<String> = BTreeSet::new();
    let mut skills_with_entry_md: BTreeSet<String> = BTreeSet::new();

    for entry in &resp.tree {
        if entry.entry_type != "blob" {
            continue;
        }
        if let Some((skill_name, rel_path)) = parse_remote_skill_tree_path(&entry.path)? {
            skills_seen.insert(skill_name.clone());
            if rel_path == "SKILL.md" {
                skills_with_entry_md.insert(skill_name.clone());
            }
            unique_entries.insert((skill_name, rel_path));
        }
    }

    if unique_entries.is_empty() || !skills_with_entry_md.contains(PRIMARY_SKILL_NAME) {
        return Err(format!(
            "Remote skills tree does not contain required 'skills/{PRIMARY_SKILL_NAME}/SKILL.md'"
        ));
    }

    for skill_name in &skills_seen {
        if !skills_with_entry_md.contains(skill_name) {
            return Err(format!(
                "Remote skill directory 'skills/{skill_name}' is missing SKILL.md"
            ));
        }
    }

    Ok(unique_entries.into_iter().collect())
}

fn validate_skill_md_frontmatter(skill_name: &str, content: &str) {
    let normalized = content.replace("\r\n", "\n");
    if !normalized.starts_with("---\n") || normalized.matches("---").count() < 2 {
        println!(
            "  {} {}",
            "⚠".bright_yellow(),
            format!(
                "Warning: Downloaded skill '{skill_name}/SKILL.md' does not contain standard YAML frontmatter (---)."
            )
            .bright_yellow()
        );
        println!(
            "    {}",
            "Claude Code and standard .agents/skills consumers require frontmatter with \
             'name' and 'description' fields for skill auto-discovery."
                .dimmed()
        );
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SkillDownloadError {
    RateLimited(String),
    Other(String),
}

fn github_user_agent() -> String {
    format!("bifrost-cli/{}", env!("CARGO_PKG_VERSION"))
}

fn github_api_token_from_env() -> Option<String> {
    for key in ["GITHUB_TOKEN", "GH_TOKEN"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn send_github_tree_request(
    client: &reqwest::blocking::Client,
    tree_url: &str,
    user_agent: &str,
    token: Option<&str>,
) -> Result<reqwest::blocking::Response, SkillDownloadError> {
    let mut req = client
        .get(tree_url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .header(reqwest::header::USER_AGENT, user_agent)
        .header("X-GitHub-Api-Version", "2022-11-28");
    if let Some(tok) = token {
        req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {tok}"));
    }
    req.send().map_err(|e| {
        SkillDownloadError::Other(format!(
            "Network error: {}",
            bifrost_core::format_reqwest_error(&e)
        ))
    })
}

fn fetch_remote_skill_bundle_from(
    tree_url: &str,
    raw_base_url: &str,
    token: Option<&str>,
) -> Result<Vec<SkillFile>, SkillDownloadError> {
    let user_agent = github_user_agent();
    let client = bifrost_core::github_blocking_reqwest_client_builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| {
            SkillDownloadError::Other(format!("Failed to build GitHub HTTP client: {e}"))
        })?;

    let mut tree_response = send_github_tree_request(&client, tree_url, &user_agent, token)?;
    if token.is_some()
        && matches!(
            tree_response.status(),
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        )
    {
        tree_response = send_github_tree_request(&client, tree_url, &user_agent, None)?;
    }

    if !tree_response.status().is_success() {
        let status = tree_response.status();
        let rate_remaining = tree_response
            .headers()
            .get("x-ratelimit-remaining")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if status == reqwest::StatusCode::FORBIDDEN
            || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        {
            let suffix = match rate_remaining.as_deref() {
                Some("0") => " (x-ratelimit-remaining: 0)",
                _ => "",
            };
            return Err(SkillDownloadError::RateLimited(format!(
                "GitHub API returned {status}{suffix}"
            )));
        }
        return Err(SkillDownloadError::Other(format!(
            "HTTP error: {tree_url} returned {status}"
        )));
    }

    let tree: GitTreeResponse = tree_response.json().map_err(|e| {
        SkillDownloadError::Other(format!("Failed to parse GitHub skills tree JSON: {e}"))
    })?;
    let entries = extract_remote_skill_entries(&tree).map_err(SkillDownloadError::Other)?;

    let mut files = Vec::with_capacity(entries.len());
    for (skill_name, rel_path) in entries {
        let raw_url = format!("{raw_base_url}/{skill_name}/{rel_path}");
        let response = client
            .get(&raw_url)
            .header(reqwest::header::USER_AGENT, &user_agent)
            .send()
            .map_err(|e| {
                SkillDownloadError::Other(format!(
                    "Network error fetching '{raw_url}': {}",
                    bifrost_core::format_reqwest_error(&e)
                ))
            })?;

        if !response.status().is_success() {
            return Err(SkillDownloadError::Other(format!(
                "HTTP error: {raw_url} returned {}",
                response.status()
            )));
        }

        let content = response.text().map_err(|e| {
            SkillDownloadError::Other(format!("Failed to read response body for '{raw_url}': {e}"))
        })?;
        if content.trim().is_empty() {
            return Err(SkillDownloadError::Other(format!(
                "Remote skill file '{raw_url}' is empty"
            )));
        }

        files.push(SkillFile {
            skill_name,
            rel_path,
            content,
        });
    }

    Ok(files)
}

fn finish_bundle_download_attempt(
    hard_timeout: Duration,
    attempt: Result<Result<Vec<SkillFile>, SkillDownloadError>, mpsc::RecvTimeoutError>,
) -> Result<SkillBundle, BifrostError> {
    let files = match attempt {
        Ok(Ok(files)) => files,
        Ok(Err(SkillDownloadError::RateLimited(detail))) => {
            println!(
                "  {} {}",
                "ℹ".bright_cyan(),
                format!(
                    "Remote GitHub lookup skipped ({detail}); using built-in embedded skills bundle (v{}).",
                    env!("CARGO_PKG_VERSION")
                )
                .bright_cyan()
            );
            println!(
                "    {}",
                "Tip: set GITHUB_TOKEN for authenticated GitHub API lookup, or BIFROST_INSTALL_SKILL_SOURCE=embedded to use built-in skills directly."
                    .dimmed()
            );
            return Ok(SkillBundle::from_embedded());
        }
        Ok(Err(SkillDownloadError::Other(err_msg))) => {
            println!(
                "  {} {}",
                "⚠".bright_yellow(),
                "Failed to download skills from network; falling back to embedded bundle."
                    .bright_yellow()
            );
            println!("    {}", err_msg.dimmed());
            return Ok(SkillBundle::from_embedded());
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            println!(
                "  {} {}",
                "⚠".bright_yellow(),
                format!(
                    "Download timed out after {}s; falling back to embedded bundle.",
                    hard_timeout.as_secs()
                )
                .bright_yellow()
            );
            return Ok(SkillBundle::from_embedded());
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            println!(
                "  {} {}",
                "⚠".bright_yellow(),
                "Download worker disconnected; falling back to embedded bundle.".bright_yellow()
            );
            return Ok(SkillBundle::from_embedded());
        }
    };

    if files.is_empty() {
        return Err(BifrostError::Parse(
            "Downloaded skill bundle is empty — the remote repository tree may be blank or corrupted."
                .to_string(),
        ));
    }

    for file in &files {
        if file.content.trim().is_empty() {
            return Err(BifrostError::Parse(format!(
                "Downloaded skill file 'skills/{}/{}' is empty — the remote file may be blank or corrupted.",
                file.skill_name, file.rel_path
            )));
        }
        if file.rel_path == "SKILL.md" {
            validate_skill_md_frontmatter(&file.skill_name, &file.content);
        }
    }

    let bundle = SkillBundle { files };
    println!(
        "{}",
        format!(
            "✓ Downloaded {} files ({} bytes)",
            bundle.files.len(),
            bundle.total_bytes()
        )
        .bright_green()
    );

    Ok(bundle)
}

fn download_skill_bundle() -> Result<SkillBundle, BifrostError> {
    if std::env::var("BIFROST_INSTALL_SKILL_SOURCE")
        .ok()
        .map(|v| v.to_lowercase())
        .as_deref()
        == Some("embedded")
    {
        let bundle = SkillBundle::from_embedded();
        println!(
            "{} {}",
            format!(
                "📦 Using embedded skills bundle ({} files):",
                bundle.files.len()
            )
            .bright_cyan(),
            "(compiled in)".dimmed()
        );
        return Ok(bundle);
    }

    println!(
        "{} {}",
        "⬇ Discovering latest skills directory from:".bright_cyan(),
        SKILLS_TREE_API_URL.dimmed()
    );

    // Even with per-socket timeouts, DNS/TLS can hang in some environments.
    // Guard the whole attempt and fall back to the bundle compiled into the CLI.
    let hard_timeout = Duration::from_secs(45);
    let token = github_api_token_from_env();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let attempt = fetch_remote_skill_bundle_from(
            SKILLS_TREE_API_URL,
            SKILLS_RAW_BASE_URL,
            token.as_deref(),
        );
        let _ = tx.send(attempt);
    });

    finish_bundle_download_attempt(hard_timeout, rx.recv_timeout(hard_timeout))
}

fn prompt_confirm(message: &str) -> bool {
    print!("{} [y/N]: ", message);
    io::stdout().flush().ok();
    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return false;
    }
    matches!(input.trim().to_lowercase().as_str(), "y" | "yes")
}

fn resolve_target_dirs(tool: &AiTool, custom_dir: &Option<PathBuf>, cwd: bool) -> Vec<PathBuf> {
    let cwd_base = || std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    resolve_target_dirs_with_base(tool, custom_dir, cwd, cwd_base)
}

fn resolve_target_dirs_with_base(
    tool: &AiTool,
    custom_dir: &Option<PathBuf>,
    cwd: bool,
    cwd_base: impl FnOnce() -> PathBuf,
) -> Vec<PathBuf> {
    let env_dir = std::env::var_os("BIFROST_INSTALL_SKILL_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    resolve_target_dirs_with_base_and_env(tool, custom_dir, cwd, cwd_base, env_dir)
}

fn resolve_target_dirs_with_base_and_env(
    tool: &AiTool,
    custom_dir: &Option<PathBuf>,
    cwd: bool,
    cwd_base: impl FnOnce() -> PathBuf,
    env_dir: Option<PathBuf>,
) -> Vec<PathBuf> {
    if let Some(d) = custom_dir {
        return vec![d.clone()];
    }
    if cwd {
        let base = cwd_base();
        return tool.project_local_dirs(&base);
    }
    if let Some(d) = env_dir {
        return vec![d];
    }
    tool.default_global_dirs()
}

fn skill_target_dir(primary_target_dir: &Path, skill_name: &str) -> PathBuf {
    if skill_name == PRIMARY_SKILL_NAME {
        return primary_target_dir.to_path_buf();
    }

    primary_target_dir
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(skill_name)
}

fn prune_stale_reference_files(
    skill_dir: &Path,
    expected_rel_paths: &BTreeSet<&str>,
) -> Result<(), BifrostError> {
    let refs_dir = skill_dir.join("references");
    if !refs_dir.is_dir() {
        return Ok(());
    }

    prune_stale_under_dir(skill_dir, &refs_dir, expected_rel_paths)
}

fn prune_stale_under_dir(
    skill_dir: &Path,
    current_dir: &Path,
    expected_rel_paths: &BTreeSet<&str>,
) -> Result<(), BifrostError> {
    let entries = fs::read_dir(current_dir)
        .map_err(|e| format_io_error(&e, current_dir, "read directory"))?;

    for entry in entries {
        let entry = entry.map_err(|e| format_io_error(&e, current_dir, "read directory entry"))?;
        let path = entry.path();
        if path.is_dir() {
            prune_stale_under_dir(skill_dir, &path, expected_rel_paths)?;
            let is_empty = fs::read_dir(&path)
                .map(|mut it| it.next().is_none())
                .unwrap_or(false);
            if is_empty {
                let _ = fs::remove_dir(&path);
            }
        } else if path.is_file() {
            if let Ok(rel) = path.strip_prefix(skill_dir) {
                let rel_posix = rel
                    .components()
                    .filter_map(|c| c.as_os_str().to_str())
                    .collect::<Vec<_>>()
                    .join("/");
                if !expected_rel_paths.contains(rel_posix.as_str()) {
                    fs::remove_file(&path)
                        .map_err(|e| format_io_error(&e, &path, "remove stale file"))?;
                    println!(
                        "  {} Removed stale file: {}",
                        "•".dimmed(),
                        path.display().to_string().dimmed()
                    );
                }
            }
        }
    }

    Ok(())
}

fn is_standard_skills_root(primary_target_dir: &Path, is_custom_dir: bool) -> bool {
    if !is_custom_dir {
        return true;
    }
    primary_target_dir.file_name() == Some(OsStr::new(PRIMARY_SKILL_NAME))
        && primary_target_dir.parent().and_then(Path::file_name) == Some(OsStr::new("skills"))
}

fn is_legacy_bifrost_remote_skill(skill_dir: &Path) -> bool {
    let skill_md = skill_dir.join("SKILL.md");
    let Ok(meta) = fs::symlink_metadata(&skill_md) else {
        return false;
    };
    if !meta.file_type().is_file() {
        return false;
    }
    let Ok(content) = fs::read_to_string(&skill_md) else {
        return false;
    };
    let normalized = content.replace("\r\n", "\n");
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return false;
    };
    let Some((frontmatter, _)) = rest.split_once("\n---") else {
        return false;
    };
    frontmatter.lines().any(|line| {
        let trimmed = line.trim();
        matches!(
            trimmed,
            "name: \"bifrost-remote\"" | "name: bifrost-remote" | "name: 'bifrost-remote'"
        )
    })
}

fn cleanup_legacy_remote_skill_dir(
    primary_target_dir: &Path,
    bundle: &SkillBundle,
    is_custom_dir: bool,
) {
    if bundle.contains_skill(LEGACY_REMOTE_SKILL_NAME)
        || !is_standard_skills_root(primary_target_dir, is_custom_dir)
    {
        return;
    }

    let Some(sibling_root) = primary_target_dir.parent() else {
        return;
    };
    let legacy_dir = sibling_root.join(LEGACY_REMOTE_SKILL_NAME);
    if !is_legacy_bifrost_remote_skill(&legacy_dir) {
        return;
    }

    match fs::remove_dir_all(&legacy_dir) {
        Ok(()) => println!(
            "  {} Removed legacy '{}' directory: {}",
            "✓".bright_green(),
            LEGACY_REMOTE_SKILL_NAME,
            legacy_dir.display()
        ),
        Err(err) => println!(
            "  {} Could not remove legacy '{}' directory '{}': {}",
            "⚠".bright_yellow(),
            LEGACY_REMOTE_SKILL_NAME,
            legacy_dir.display(),
            err
        ),
    }
}

fn install_skill_dir(
    tool: &AiTool,
    skill_name: &str,
    files: &[&SkillFile],
    primary_target_dir: &Path,
) -> Result<(), BifrostError> {
    let target_dir = skill_target_dir(primary_target_dir, skill_name);

    println!();
    println!(
        "{} {}",
        format!("📦 Installing {} to {}:", skill_name, tool)
            .bright_cyan()
            .bold(),
        target_dir.display()
    );

    if target_dir.join("SKILL.md").exists() {
        println!(
            "  {} {}",
            "⚠ Overwriting existing skill files with latest version:".bright_yellow(),
            target_dir.display()
        );
    }

    fs::create_dir_all(&target_dir)
        .map_err(|e| format_io_error(&e, &target_dir, "create directory"))?;

    let mut expected_rel_paths: BTreeSet<&str> = BTreeSet::new();
    for file in files {
        expected_rel_paths.insert(file.rel_path.as_str());
        let target_file = safe_join_rel_path(&target_dir, &file.rel_path)?;
        if let Some(parent) = target_file.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format_io_error(&e, parent, "create directory"))?;
        }

        let final_content = tool.wrap_content(&file.content);
        fs::write(&target_file, &final_content)
            .map_err(|e| format_io_error(&e, &target_file, "write file"))?;

        println!(
            "  {} {} ({})",
            "✓".bright_green().bold(),
            target_file.display(),
            format!("{} bytes", final_content.len()).dimmed()
        );
    }

    prune_stale_reference_files(&target_dir, &expected_rel_paths)?;

    Ok(())
}

fn install_to_tool(
    tool: &AiTool,
    bundle: &SkillBundle,
    custom_dir: &Option<PathBuf>,
    cwd: bool,
) -> Result<(), BifrostError> {
    let grouped = bundle.grouped_by_skill();
    for primary_dir in resolve_target_dirs(tool, custom_dir, cwd) {
        for (skill_name, files) in &grouped {
            install_skill_dir(tool, skill_name, files, &primary_dir)?;
        }
        cleanup_legacy_remote_skill_dir(&primary_dir, bundle, custom_dir.is_some());
    }
    Ok(())
}

#[allow(dead_code)]
pub fn handle_install_skill(
    tool: Option<String>,
    dir: Option<PathBuf>,
    cwd: bool,
    yes: bool,
) -> Result<(), BifrostError> {
    handle_install_skill_with_options(tool, dir, cwd, yes, false)
}

pub fn handle_install_skill_with_options(
    tool: Option<String>,
    dir: Option<PathBuf>,
    cwd: bool,
    yes: bool,
    with_mcp: bool,
) -> Result<(), BifrostError> {
    if dir.is_some() && cwd {
        return Err(BifrostError::Config(
            "--dir and --cwd are mutually exclusive. Use --dir for a custom path, or --cwd for the current project directory.".to_string(),
        ));
    }

    let tools = match &tool {
        Some(t) => parse_tool(t)?,
        None => AiTool::all(),
    };

    let embedded_preview = SkillBundle::from_embedded();
    let preview_grouped = embedded_preview.grouped_by_skill();

    let separator = "─".repeat(64);
    println!();
    println!("{}", separator.bright_cyan());
    println!("{}", "  🔧 Bifrost SKILL.md Installer".bright_cyan().bold());
    println!("{}", separator.bright_cyan());
    println!();

    println!(
        "  {} {}",
        "Source:".dimmed(),
        "GitHub main branch skills/ (latest)".bright_white()
    );
    println!(
        "  {} {}",
        "Target tools:".dimmed(),
        tools
            .iter()
            .map(|t| format!("{}", t))
            .collect::<Vec<_>>()
            .join(", ")
            .bright_white()
    );

    let mode_label = if dir.is_some() {
        "custom directory"
    } else if cwd {
        "project-local (current directory)"
    } else {
        "global"
    };
    println!(
        "  {} {}",
        "Install mode:".dimmed(),
        mode_label.bright_white()
    );

    if let Some(ref d) = dir {
        println!(
            "  {} {}",
            "Custom directory:".dimmed(),
            d.display().to_string().bright_white()
        );
    }

    println!();
    println!("  Target paths:");
    for tool in &tools {
        for primary_dir in resolve_target_dirs(tool, &dir, cwd) {
            for (skill_name, files) in &preview_grouped {
                let target_dir = skill_target_dir(&primary_dir, skill_name);
                let exists = if target_dir.join("SKILL.md").exists() {
                    " (exists → overwrite)".bright_yellow().to_string()
                } else {
                    " (new)".bright_green().to_string()
                };
                println!(
                    "    {} {} / {} ({} files) → {}{}",
                    "•".bright_cyan(),
                    tool,
                    skill_name,
                    files.len(),
                    target_dir.display(),
                    exists
                );
            }
        }
    }

    println!();
    if !yes && !prompt_confirm("Proceed with installation?") {
        println!("{}", "Installation cancelled.".dimmed());
        return Ok(());
    }

    let bundle = download_skill_bundle()?;
    let mut success_count = 0;
    let mut errors: Vec<(AiTool, String)> = Vec::new();

    for tool in &tools {
        match install_to_tool(tool, &bundle, &dir, cwd) {
            Ok(()) => success_count += 1,
            Err(e) => {
                println!(
                    "  {} {} — {}",
                    "✗".bright_red().bold(),
                    tool,
                    e.to_string().bright_red()
                );
                errors.push((tool.clone(), e.to_string()));
            }
        }
    }

    println!();
    println!("{}", separator.bright_cyan());

    if errors.is_empty() {
        println!(
            "{}",
            format!(
                "  ✓ Successfully installed to {} target{}!",
                success_count,
                if success_count > 1 { "s" } else { "" }
            )
            .bright_green()
            .bold()
        );
    } else {
        println!(
            "{}",
            format!(
                "  ⚠ Installed to {}/{} targets ({} failed)",
                success_count,
                tools.len(),
                errors.len()
            )
            .bright_yellow()
            .bold()
        );
        for (tool, err) in &errors {
            println!("    {} {}: {}", "✗".bright_red(), tool, err);
        }
    }

    println!("{}", separator.bright_cyan());
    println!();

    if with_mcp {
        let agent_filter: Vec<String> = match tool.as_deref().map(str::trim) {
            Some("claude-code" | "claude") => vec!["claude-code".to_string()],
            Some("codex") => vec!["codex".to_string()],
            Some("trae" | "traex" | "trae-cli" | "traecli") => {
                vec!["traex".to_string(), "trae".to_string()]
            }
            Some("cursor") => vec!["cursor".to_string()],
            Some("opencode" | "open-code") => vec!["opencode".to_string()],
            _ => Vec::new(),
        };
        let mcp_args = crate::commands::remote_automation::InstallMcpArgs {
            agent: agent_filter,
            ..Default::default()
        };
        crate::commands::remote_automation::handle_install_mcp(&mcp_args)?;
    }

    Ok(())
}

#[cfg(test)]
#[path = "install_skill_tests.rs"]
mod tests;
