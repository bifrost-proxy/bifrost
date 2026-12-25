use std::collections::HashSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// Internal process-role marker set only on the explicit external CLI worker.
///
/// Long-lived Bifrost processes must remove this variable from child commands so
/// an inherited worker role cannot become ambient application state.
pub const EXTERNAL_CLI_WORKER_ENV: &str = "BIFROST_EXTERNAL_CLI_WORKER";

const MAX_WINDOWS_ENV_EXPANSION_DEPTH: usize = 4;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct WindowsExecutablePathInputs<'a> {
    pub process_path: Option<&'a str>,
    pub machine_registry_path: Option<&'a str>,
    pub user_registry_path: Option<&'a str>,
    pub home_dir: Option<&'a str>,
    pub app_data: Option<&'a str>,
    pub local_app_data: Option<&'a str>,
    pub program_files: Option<&'a str>,
    pub program_files_x86: Option<&'a str>,
}

pub fn inherited_executable_path() -> Option<OsString> {
    #[cfg(windows)]
    {
        inherited_windows_executable_path()
    }

    #[cfg(not(windows))]
    {
        let current_path = env::var_os("PATH");
        let home_dir = dirs::home_dir();
        let local_app_data = env::var_os("LOCALAPPDATA").map(PathBuf::from);
        augment_executable_path(
            current_path.as_deref(),
            home_dir.as_deref(),
            local_app_data.as_deref(),
        )
    }
}

pub fn augment_executable_path(
    current_path: Option<&OsStr>,
    home_dir: Option<&Path>,
    local_app_data: Option<&Path>,
) -> Option<OsString> {
    #[cfg(windows)]
    {
        let process_path = current_path.map(|value| value.to_string_lossy().into_owned());
        let home_str = home_dir.map(|value| value.to_string_lossy().into_owned());
        let local_app_data_str = local_app_data.map(|value| value.to_string_lossy().into_owned());
        let inferred_app_data = home_str
            .as_deref()
            .and_then(|home| join_windows_subpath(home, &["AppData", "Roaming"]));
        let inputs = WindowsExecutablePathInputs {
            process_path: process_path.as_deref(),
            machine_registry_path: None,
            user_registry_path: None,
            home_dir: home_str.as_deref(),
            app_data: inferred_app_data.as_deref(),
            local_app_data: local_app_data_str.as_deref(),
            program_files: None,
            program_files_x86: None,
        };
        let entries = merge_windows_executable_path_entries(&inputs, |_| None);
        join_windows_path_entries(&entries).map(OsString::from)
    }

    #[cfg(not(windows))]
    {
        let mut entries = current_path
            .map(env::split_paths)
            .into_iter()
            .flatten()
            .collect::<Vec<_>>();
        let mut seen = entries.iter().cloned().collect::<HashSet<_>>();

        for entry in unix_user_executable_directories(home_dir) {
            if seen.insert(entry.clone()) {
                entries.push(entry);
            }
        }

        let _ = local_app_data;

        if entries.is_empty() {
            return None;
        }
        env::join_paths(entries).ok()
    }
}

#[cfg(not(windows))]
fn unix_user_executable_directories(home_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    if let Some(home_dir) = home_dir {
        entries.extend([
            home_dir.join(".local/bin"),
            home_dir.join(".cargo/bin"),
            home_dir.join(".bifrost/bin"),
        ]);
    }
    entries.extend([
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ]);
    entries
}

/// Splits a semicolon-separated Windows `PATH` value while honoring double-quoted
/// segments, trimming whitespace and surrounding quotes, and omitting empty items.
pub fn split_windows_path_entries(raw: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in raw.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
            }
            ';' if !in_quotes => {
                let cleaned = current.trim().trim_matches('"').trim();
                if !cleaned.is_empty() {
                    entries.push(cleaned.to_string());
                }
                current.clear();
            }
            other => current.push(other),
        }
    }

    let cleaned = current.trim().trim_matches('"').trim();
    if !cleaned.is_empty() {
        entries.push(cleaned.to_string());
    }

    entries
}

/// Expands `%VAR%` environment references in a Windows string using `lookup`.
///
/// Unmatched `%`, empty `%%`, and unknown `%VAR%` tokens are preserved verbatim.
/// Nested references are expanded up to a bounded depth with cycle detection so
/// self-referential registry values (such as `%PATH%`) can never loop.
pub fn expand_windows_env_vars<F>(input: &str, lookup: &F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    let mut active = HashSet::new();
    expand_windows_env_vars_inner(input, lookup, 0, &mut active)
}

fn expand_windows_env_vars_inner<F>(
    input: &str,
    lookup: &F,
    depth: usize,
    active: &mut HashSet<String>,
) -> String
where
    F: Fn(&str) -> Option<String>,
{
    if depth >= MAX_WINDOWS_ENV_EXPANSION_DEPTH || !input.contains('%') {
        return input.to_string();
    }

    let mut out = String::with_capacity(input.len());
    let mut rest = input;

    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('%') else {
            out.push('%');
            out.push_str(after_start);
            return out;
        };

        let var_name = &after_start[..end];
        let valid_name = !var_name.is_empty() && !var_name.contains(['=', '\0', '\r', '\n']);

        if valid_name {
            let key = var_name.to_ascii_lowercase();
            if !active.contains(&key) {
                if let Some(value) = lookup(var_name) {
                    active.insert(key.clone());
                    let expanded = expand_windows_env_vars_inner(&value, lookup, depth + 1, active);
                    active.remove(&key);
                    out.push_str(&expanded);
                    rest = &after_start[end + 1..];
                    continue;
                }
            }
        }

        // Preserve empty `%%`, invalid names, cycles, and unknown variables literally.
        out.push('%');
        out.push_str(var_name);
        out.push('%');
        rest = &after_start[end + 1..];
    }

    out.push_str(rest);
    out
}

/// Normalizes a Windows directory entry into a canonical case-insensitive dedup key.
///
/// Treats `/` and `\` identically and strips trailing separators except for root
/// paths such as `\` or `C:\`.
pub fn normalize_windows_path_dedup_key(entry: &str) -> String {
    let normalized = entry.trim().trim_matches('"').trim().replace('/', "\\");
    if normalized.is_empty() {
        return String::new();
    }

    let trimmed = trim_windows_trailing_separators(&normalized);
    trimmed.to_lowercase()
}

fn trim_windows_trailing_separators(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        return path;
    }
    if path.bytes().all(|b| b == b'\\') {
        return "\\";
    }
    let trimmed = path.trim_end_matches('\\');
    if trimmed.len() == 2
        && trimmed.as_bytes()[0].is_ascii_alphabetic()
        && trimmed.as_bytes()[1] == b':'
    {
        // Keep the trailing slash for drive roots such as `C:\`.
        return &path[..3];
    }
    trimmed
}

fn join_windows_subpath(base: &str, segments: &[&str]) -> Option<String> {
    let base = base.trim().trim_matches('"').trim();
    if base.is_empty() {
        return None;
    }
    let mut joined = base.replace('/', "\\");
    while joined.ends_with('\\') && !(joined.len() == 3 && joined.as_bytes()[1] == b':') {
        joined.pop();
    }
    for segment in segments {
        if !joined.ends_with('\\') {
            joined.push('\\');
        }
        joined.push_str(segment);
    }
    Some(joined)
}

/// Builds common Windows CLI installation directories (npm global shims, Node.js,
/// pnpm, Bifrost, Cargo, user `.local\bin`).
pub fn windows_common_executable_directories(
    inputs: &WindowsExecutablePathInputs<'_>,
) -> Vec<String> {
    let mut entries = Vec::new();
    if let Some(app_data) = inputs.app_data {
        if let Some(dir) = join_windows_subpath(app_data, &["npm"]) {
            entries.push(dir);
        }
    }
    if let Some(program_files) = inputs.program_files {
        if let Some(dir) = join_windows_subpath(program_files, &["nodejs"]) {
            entries.push(dir);
        }
    }
    if let Some(program_files_x86) = inputs.program_files_x86 {
        if let Some(dir) = join_windows_subpath(program_files_x86, &["nodejs"]) {
            entries.push(dir);
        }
    }
    if let Some(local_app_data) = inputs.local_app_data {
        for segments in [
            &["Programs", "nodejs"][..],
            &["pnpm"][..],
            &["bifrost", "bin"][..],
        ] {
            if let Some(dir) = join_windows_subpath(local_app_data, segments) {
                entries.push(dir);
            }
        }
    }
    if let Some(home_dir) = inputs.home_dir {
        for segments in [
            &[".local", "bin"][..],
            &[".cargo", "bin"][..],
            &[".bifrost", "bin"][..],
        ] {
            if let Some(dir) = join_windows_subpath(home_dir, segments) {
                entries.push(dir);
            }
        }
    }
    entries
}

/// Merges Windows process PATH, HKLM Machine Registry PATH, HKCU User Registry PATH,
/// and common Windows executable directories with `%VAR%` expansion and
/// case-insensitive deduplication while preserving first-seen precedence.
pub fn merge_windows_executable_path_entries<F>(
    inputs: &WindowsExecutablePathInputs<'_>,
    lookup: F,
) -> Vec<String>
where
    F: Fn(&str) -> Option<String>,
{
    let mut merged = Vec::new();
    let mut seen = HashSet::new();

    let mut push_unique = |entry: String| {
        let key = normalize_windows_path_dedup_key(&entry);
        if key.is_empty() {
            return;
        }
        if seen.insert(key) {
            merged.push(entry);
        }
    };

    if let Some(process_path) = inputs.process_path {
        for entry in split_windows_path_entries(process_path) {
            push_unique(entry);
        }
    }

    for registry_path in [inputs.machine_registry_path, inputs.user_registry_path]
        .into_iter()
        .flatten()
    {
        for raw_entry in split_windows_path_entries(registry_path) {
            let expanded = expand_windows_env_vars(&raw_entry, &lookup);
            for entry in split_windows_path_entries(&expanded) {
                push_unique(entry);
            }
        }
    }

    for dir in windows_common_executable_directories(inputs) {
        push_unique(dir);
    }

    merged
}

pub fn join_windows_path_entries(entries: &[String]) -> Option<String> {
    if entries.is_empty() {
        return None;
    }
    let joined = entries
        .iter()
        .map(|entry| {
            if entry.contains(';') {
                format!("\"{entry}\"")
            } else {
                entry.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(";");
    Some(joined)
}

/// Returns `true` when `path` is Windows `%WINDIR%` / `%SystemRoot%` or a
/// subdirectory thereof (e.g., `C:\Windows\System32`, `C:\Windows\SysWOW64`),
/// compared with case-insensitive, slash-normalized path boundaries so sibling
/// directories such as `C:\WindowsProjects` do not falsely match.
pub fn is_windows_system_work_dir(
    path: &str,
    windir: Option<&str>,
    system_root: Option<&str>,
) -> bool {
    let normalized = normalize_windows_path_dedup_key(path);
    if normalized.is_empty() {
        return false;
    }

    let mut roots = Vec::with_capacity(2);
    for candidate in [windir, system_root].into_iter().flatten() {
        let root = normalize_windows_path_dedup_key(candidate);
        if !root.is_empty() && !roots.contains(&root) {
            roots.push(root);
        }
    }
    if roots.is_empty() {
        roots.push(r"c:\windows".to_string());
    }

    roots.iter().any(|root| {
        if normalized == *root {
            return true;
        }
        let prefix = if root.ends_with('\\') {
            root.clone()
        } else {
            format!("{root}\\")
        };
        normalized.starts_with(&prefix)
    })
}

/// Returns `true` when `path` is the Unix root directory `/`.
pub fn is_unix_root_work_dir(path: &str) -> bool {
    let trimmed = path.trim();
    !trimmed.is_empty() && trimmed.bytes().all(|b| b == b'/')
}

/// Resolves the default Agent/Worker working directory with cross-platform pure inputs:
///
/// - Preserves any explicit non-empty `configured` `work_dir` verbatim (trimmed).
/// - Otherwise uses `current_dir` when it is a normal project/business directory.
/// - Falls back to `home_dir` when `current_dir` is a Windows system directory
///   (`%WINDIR%`/`%SystemRoot%` or subdirectory such as `System32`/`SysWOW64`) or
///   Unix root `/` (typical for Windows Scheduled Tasks/Services and macOS LaunchAgents).
pub fn resolve_default_work_dir_for_platform(
    configured: Option<&str>,
    current_dir: Option<&Path>,
    home_dir: Option<&Path>,
    windows_system_roots: (Option<&str>, Option<&str>),
    is_windows: bool,
) -> Option<PathBuf> {
    if let Some(explicit) = configured.map(str::trim).filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(explicit));
    }

    if let Some(cwd) = current_dir.filter(|path| !path.as_os_str().is_empty()) {
        let cwd_str = cwd.to_string_lossy();
        let is_daemon_system_cwd = if is_windows {
            is_windows_system_work_dir(&cwd_str, windows_system_roots.0, windows_system_roots.1)
        } else {
            is_unix_root_work_dir(&cwd_str)
        };
        if !is_daemon_system_cwd {
            return Some(cwd.to_path_buf());
        }
    }

    home_dir
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .or_else(|| {
            current_dir
                .filter(|path| !path.as_os_str().is_empty())
                .map(Path::to_path_buf)
        })
}

/// Resolves the default Agent/Worker working directory for the current host process,
/// returning `None` only when neither `configured`, `current_dir`, nor `home_dir` is available.
pub fn resolve_default_work_dir_opt(configured: Option<&str>) -> Option<PathBuf> {
    let current_dir = env::current_dir().ok();
    let home_dir = dirs::home_dir();
    let windir = env::var("WINDIR").ok();
    let system_root = env::var("SystemRoot").ok();
    resolve_default_work_dir_for_platform(
        configured,
        current_dir.as_deref(),
        home_dir.as_deref(),
        (windir.as_deref(), system_root.as_deref()),
        cfg!(windows),
    )
}

/// Resolves the default Agent/Worker working directory, falling back to `.` only
/// if neither `configured`, `current_dir`, nor `home_dir` can be determined.
pub fn resolve_default_work_dir(configured: Option<&str>) -> PathBuf {
    resolve_default_work_dir_opt(configured).unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(windows)]
fn inherited_windows_executable_path() -> Option<OsString> {
    let process_path = env::var_os("PATH").map(|value| value.to_string_lossy().into_owned());
    let machine_registry_path = read_windows_registry_machine_path();
    let user_registry_path = read_windows_registry_user_path();
    let home_dir = dirs::home_dir().map(|value| value.to_string_lossy().into_owned());
    let app_data = env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(dirs::config_dir)
        .map(|value| value.to_string_lossy().into_owned());
    let local_app_data = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(dirs::data_local_dir)
        .map(|value| value.to_string_lossy().into_owned());
    let program_files =
        env::var_os("ProgramFiles").map(|value| value.to_string_lossy().into_owned());
    let program_files_x86 =
        env::var_os("ProgramFiles(x86)").map(|value| value.to_string_lossy().into_owned());

    let inputs = WindowsExecutablePathInputs {
        process_path: process_path.as_deref(),
        machine_registry_path: machine_registry_path.as_deref(),
        user_registry_path: user_registry_path.as_deref(),
        home_dir: home_dir.as_deref(),
        app_data: app_data.as_deref(),
        local_app_data: local_app_data.as_deref(),
        program_files: program_files.as_deref(),
        program_files_x86: program_files_x86.as_deref(),
    };
    let entries = merge_windows_executable_path_entries(&inputs, lookup_windows_env_var);
    join_windows_path_entries(&entries).map(OsString::from)
}

#[cfg(windows)]
fn read_windows_registry_machine_path() -> Option<String> {
    use winreg::enums::HKEY_LOCAL_MACHINE;
    use winreg::RegKey;

    read_windows_registry_env_value(
        &RegKey::predef(HKEY_LOCAL_MACHINE),
        r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
        "Path",
    )
}

#[cfg(windows)]
fn read_windows_registry_user_path() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    read_windows_registry_env_value(&RegKey::predef(HKEY_CURRENT_USER), r"Environment", "Path")
}

#[cfg(windows)]
fn read_windows_registry_env_value(
    hive: &winreg::RegKey,
    subkey: &str,
    value_name: &str,
) -> Option<String> {
    use winreg::enums::KEY_READ;

    let key = match hive.open_subkey_with_flags(subkey, KEY_READ) {
        Ok(key) => key,
        Err(error) => {
            tracing::debug!(
                subkey,
                value_name,
                error = %error,
                "[PROCESS_ENV] Failed to open Windows environment registry key; falling back"
            );
            return None;
        }
    };
    match key.get_value::<String, _>(value_name) {
        Ok(value) if !value.trim().is_empty() => Some(value),
        Ok(_) => None,
        Err(error) => {
            tracing::debug!(
                subkey,
                value_name,
                error = %error,
                "[PROCESS_ENV] Failed to read Windows environment registry value; falling back"
            );
            None
        }
    }
}

#[cfg(windows)]
fn lookup_windows_env_var(name: &str) -> Option<String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    if let Ok(value) = env::var(name) {
        if !value.is_empty() {
            return Some(value);
        }
    }
    read_windows_registry_env_value(&RegKey::predef(HKEY_CURRENT_USER), r"Environment", name)
        .or_else(|| {
            read_windows_registry_env_value(
                &RegKey::predef(HKEY_LOCAL_MACHINE),
                r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment",
                name,
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[cfg(unix)]
    #[test]
    fn executable_path_preserves_existing_order_and_adds_user_bins() {
        let home_dir = Path::new("/Users/example");
        let current = env::join_paths(["/usr/bin", "/bin"]).expect("current path");
        let augmented =
            augment_executable_path(Some(&current), Some(home_dir), None).expect("augmented path");
        let entries = env::split_paths(&augmented).collect::<Vec<_>>();

        assert_eq!(entries[0], PathBuf::from("/usr/bin"));
        assert_eq!(entries[1], PathBuf::from("/bin"));
        assert!(entries.contains(&home_dir.join(".local/bin")));
        assert!(entries.contains(&home_dir.join(".cargo/bin")));
        assert!(entries.contains(&home_dir.join(".bifrost/bin")));
    }

    #[cfg(unix)]
    #[test]
    fn executable_path_deduplicates_existing_user_bin() {
        let home_dir = Path::new("/Users/example");
        let local_bin = home_dir.join(".local/bin");
        let current =
            env::join_paths([PathBuf::from("/usr/bin"), local_bin.clone()]).expect("current path");
        let augmented =
            augment_executable_path(Some(&current), Some(home_dir), None).expect("augmented path");
        let entries = env::split_paths(&augmented).collect::<Vec<_>>();

        assert_eq!(
            entries.iter().filter(|entry| **entry == local_bin).count(),
            1
        );
    }

    #[test]
    fn split_windows_path_entries_handles_quotes_spaces_and_empty_segments() {
        let raw = r#" ; "C:\Program Files\nodejs" ; C:\Windows\System32;;"C:\dir;with;semi\"; "#;
        let entries = split_windows_path_entries(raw);
        assert_eq!(
            entries,
            vec![
                r"C:\Program Files\nodejs",
                r"C:\Windows\System32",
                r"C:\dir;with;semi\",
            ]
        );
    }

    #[test]
    fn expand_windows_env_vars_expands_nested_vars_and_guards_cycles_and_literals() {
        let vars = HashMap::from([
            ("systemroot", r"C:\Windows"),
            ("programfiles(x86)", r"C:\Program Files (x86)"),
            ("localappdata", r"C:\Users\Alice\AppData\Local"),
            ("pnpm_home", r"%LOCALAPPDATA%\pnpm"),
            ("cycle_a", r"%CYCLE_B%"),
            ("cycle_b", r"%CYCLE_A%"),
        ]);
        let lookup = |name: &str| {
            vars.get(name.to_ascii_lowercase().as_str())
                .map(|value| (*value).to_string())
        };

        assert_eq!(
            expand_windows_env_vars(r"%SystemRoot%\System32;%ProgramFiles(x86)%\nodejs", &lookup),
            r"C:\Windows\System32;C:\Program Files (x86)\nodejs"
        );
        assert_eq!(
            expand_windows_env_vars(r"%PNPM_HOME%", &lookup),
            r"C:\Users\Alice\AppData\Local\pnpm"
        );
        assert_eq!(
            expand_windows_env_vars(r"%UNKNOWN_VAR%\bin", &lookup),
            r"%UNKNOWN_VAR%\bin"
        );
        assert_eq!(
            expand_windows_env_vars(r"C:\100%real\bin", &lookup),
            r"C:\100%real\bin"
        );
        assert_eq!(
            expand_windows_env_vars(r"C:\literal%%dir", &lookup),
            r"C:\literal%%dir"
        );
        assert_eq!(
            expand_windows_env_vars(r"%CYCLE_A%\bin", &lookup),
            r"%CYCLE_A%\bin"
        );
    }

    #[test]
    fn normalize_windows_path_dedup_key_is_case_and_separator_insensitive() {
        assert_eq!(
            normalize_windows_path_dedup_key(r#" "C:\Users\Alice\AppData\Roaming\npm\" "#),
            r"c:\users\alice\appdata\roaming\npm"
        );
        assert_eq!(
            normalize_windows_path_dedup_key("c:/users/alice/appdata/roaming/npm"),
            r"c:\users\alice\appdata\roaming\npm"
        );
        assert_eq!(normalize_windows_path_dedup_key(r"C:\"), r"c:\");
        assert_eq!(normalize_windows_path_dedup_key(r"C:\\"), r"c:\");
        assert_eq!(normalize_windows_path_dedup_key(r"\\\"), r"\");
        assert_eq!(normalize_windows_path_dedup_key("   "), "");
    }

    #[test]
    fn merge_windows_path_merges_registry_additions_expands_vars_and_dedups_case_insensitively() {
        let vars = HashMap::from([
            ("systemroot", r"C:\Windows"),
            ("programfiles", r"C:\Program Files"),
            ("appdata", r"C:\Users\Alice\AppData\Roaming"),
            ("userprofile", r"C:\Users\Alice"),
            ("extra_bins", r"C:\Tools\A;C:\Tools\B"),
        ]);
        let lookup = |name: &str| {
            vars.get(name.to_ascii_lowercase().as_str())
                .map(|value| (*value).to_string())
        };

        let inputs = WindowsExecutablePathInputs {
            process_path: Some(
                r"C:\Custom\Override;c:\windows\system32\;C:\Users\alice\AppData\Roaming\npm",
            ),
            machine_registry_path: Some(
                r#"%SystemRoot%\System32;"%ProgramFiles%\nodejs\";%EXTRA_BINS%"#,
            ),
            user_registry_path: Some(
                r"%APPDATA%\npm\;%USERPROFILE%\.local\bin;C:\Users\Alice\codex-bin",
            ),
            home_dir: Some(r"C:\Users\Alice"),
            app_data: Some(r"C:\Users\Alice\AppData\Roaming"),
            local_app_data: Some(r"C:\Users\Alice\AppData\Local"),
            program_files: Some(r"C:\Program Files"),
            program_files_x86: Some(r"C:\Program Files (x86)"),
        };

        let merged = merge_windows_executable_path_entries(&inputs, lookup);

        // Process PATH entries stay first with original casing preserved.
        assert_eq!(merged[0], r"C:\Custom\Override");
        assert_eq!(merged[1], r"c:\windows\system32\");
        assert_eq!(merged[2], r"C:\Users\alice\AppData\Roaming\npm");

        // Machine & user registry additions appear next, expanded and deduplicated.
        assert!(merged.contains(&r"C:\Program Files\nodejs\".to_string()));
        assert!(merged.contains(&r"C:\Tools\A".to_string()));
        assert!(merged.contains(&r"C:\Tools\B".to_string()));
        assert!(merged.contains(&r"C:\Users\Alice\.local\bin".to_string()));
        assert!(merged.contains(&r"C:\Users\Alice\codex-bin".to_string()));

        // Common directories added without duplicating already-present entries.
        assert!(merged.contains(&r"C:\Program Files (x86)\nodejs".to_string()));
        assert!(merged.contains(&r"C:\Users\Alice\AppData\Local\Programs\nodejs".to_string()));
        assert!(merged.contains(&r"C:\Users\Alice\AppData\Local\pnpm".to_string()));
        assert!(merged.contains(&r"C:\Users\Alice\AppData\Local\bifrost\bin".to_string()));
        assert!(merged.contains(&r"C:\Users\Alice\.cargo\bin".to_string()));
        assert!(merged.contains(&r"C:\Users\Alice\.bifrost\bin".to_string()));

        // Case-insensitive & trailing-slash deduplication holds for every entry.
        assert_eq!(
            merged
                .iter()
                .filter(|entry| normalize_windows_path_dedup_key(entry) == r"c:\windows\system32")
                .count(),
            1
        );
        assert_eq!(
            merged
                .iter()
                .filter(|entry| {
                    normalize_windows_path_dedup_key(entry) == r"c:\users\alice\appdata\roaming\npm"
                })
                .count(),
            1
        );
        assert_eq!(
            merged
                .iter()
                .filter(|entry| {
                    normalize_windows_path_dedup_key(entry) == r"c:\program files\nodejs"
                })
                .count(),
            1
        );
    }

    #[test]
    fn merge_windows_path_silently_falls_back_when_registry_paths_are_missing() {
        let inputs = WindowsExecutablePathInputs {
            process_path: Some(r"C:\Windows\System32"),
            machine_registry_path: None,
            user_registry_path: None,
            home_dir: Some(r"C:\Users\Bob"),
            app_data: Some(r"C:\Users\Bob\AppData\Roaming"),
            local_app_data: Some(r"C:\Users\Bob\AppData\Local"),
            program_files: Some(r"C:\Program Files"),
            program_files_x86: None,
        };

        let merged = merge_windows_executable_path_entries(&inputs, |_| None);
        assert_eq!(merged[0], r"C:\Windows\System32");
        assert!(merged.contains(&r"C:\Users\Bob\AppData\Roaming\npm".to_string()));
        assert!(merged.contains(&r"C:\Program Files\nodejs".to_string()));
        assert!(merged.contains(&r"C:\Users\Bob\.local\bin".to_string()));
    }

    #[test]
    fn join_windows_path_entries_quotes_semicolons_and_returns_none_when_empty() {
        assert_eq!(join_windows_path_entries(&[]), None);
        assert_eq!(
            join_windows_path_entries(&[
                r"C:\Windows\System32".to_string(),
                r"C:\dir;semi".to_string(),
            ]),
            Some(r#"C:\Windows\System32;"C:\dir;semi""#.to_string())
        );
    }

    #[test]
    fn default_work_dir_falls_back_from_windows_system_dirs_and_unix_root_to_home() {
        let win_home = Path::new(r"C:\Users\alice");
        let win_roots = (Some(r"C:\Windows"), Some(r"C:\Windows"));

        // Explicit non-empty work_dir always wins (even if pointing to a system dir or `/`).
        assert_eq!(
            resolve_default_work_dir_for_platform(
                Some(r"  C:\Windows\System32  "),
                Some(Path::new(r"C:\Projects\app")),
                Some(win_home),
                win_roots,
                true,
            ),
            Some(PathBuf::from(r"C:\Windows\System32"))
        );
        assert_eq!(
            resolve_default_work_dir_for_platform(
                Some("/"),
                Some(Path::new("/Users/alice/app")),
                Some(Path::new("/Users/alice")),
                (None, None),
                false,
            ),
            Some(PathBuf::from("/"))
        );

        // Windows system directories (System32, SysWOW64, WINDIR root, mixed case/slashes,
        // custom %SystemRoot% drive) fall back to home_dir.
        for system_cwd in [
            r"C:\Windows",
            r"c:\windows\system32",
            r"C:\WINDOWS\System32\",
            r"C:/Windows/SysWOW64",
            r"C:\Windows\System32\Tasks",
        ] {
            assert_eq!(
                resolve_default_work_dir_for_platform(
                    Some("   "),
                    Some(Path::new(system_cwd)),
                    Some(win_home),
                    win_roots,
                    true,
                ),
                Some(win_home.to_path_buf()),
                "system_cwd={system_cwd}"
            );
        }

        // Custom %WINDIR% / %SystemRoot% on D: drive is honored too.
        assert_eq!(
            resolve_default_work_dir_for_platform(
                None,
                Some(Path::new(r"D:\WinNT\System32")),
                Some(win_home),
                (Some(r"D:\WinNT"), None),
                true,
            ),
            Some(win_home.to_path_buf())
        );

        // Default C:\Windows check still works when both WINDIR and SystemRoot are absent.
        assert!(is_windows_system_work_dir(
            r"C:\Windows\System32",
            None,
            None
        ));
        assert!(!is_windows_system_work_dir("", None, None));

        // Sibling prefix (`C:\WindowsProjects`) and normal workspace dirs are preserved.
        for normal_cwd in [r"C:\WindowsProjects\demo", r"C:\Users\alice\work\bifrost"] {
            assert_eq!(
                resolve_default_work_dir_for_platform(
                    None,
                    Some(Path::new(normal_cwd)),
                    Some(win_home),
                    win_roots,
                    true,
                ),
                Some(PathBuf::from(normal_cwd)),
                "normal_cwd={normal_cwd}"
            );
        }

        // Unix root `/` (e.g. LaunchAgent / GUI startup) falls back to home_dir.
        let unix_home = Path::new("/Users/alice");
        assert!(is_unix_root_work_dir("/"));
        assert!(is_unix_root_work_dir("///"));
        assert!(!is_unix_root_work_dir("/Users/alice"));
        assert_eq!(
            resolve_default_work_dir_for_platform(
                None,
                Some(Path::new("/")),
                Some(unix_home),
                (None, None),
                false,
            ),
            Some(unix_home.to_path_buf())
        );

        // Normal Unix project directories are preserved.
        assert_eq!(
            resolve_default_work_dir_for_platform(
                None,
                Some(Path::new("/Users/alice/work/bifrost")),
                Some(unix_home),
                (None, None),
                false,
            ),
            Some(PathBuf::from("/Users/alice/work/bifrost"))
        );

        // Missing current_dir falls back to home_dir; runtime wrapper resolves non-empty path.
        assert_eq!(
            resolve_default_work_dir_for_platform(None, None, Some(unix_home), (None, None), false),
            Some(unix_home.to_path_buf())
        );
        assert!(!resolve_default_work_dir(None).as_os_str().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn executable_path_adds_windows_user_and_npm_bins() {
        let home_dir = Path::new(r"C:\Users\example");
        let local_app_data = Path::new(r"C:\Users\example\AppData\Local");
        let current = env::join_paths([r"C:\Windows\System32"]).expect("current path");
        let augmented =
            augment_executable_path(Some(&current), Some(home_dir), Some(local_app_data))
                .expect("augmented path");
        let entries = env::split_paths(&augmented).collect::<Vec<_>>();

        assert!(entries.contains(&home_dir.join(".local/bin")));
        assert!(entries.contains(&home_dir.join(".cargo/bin")));
        assert!(entries.contains(&home_dir.join(".bifrost/bin")));
        assert!(entries.contains(&local_app_data.join("bifrost/bin")));
        assert!(entries.contains(&home_dir.join("AppData/Roaming/npm")));
    }

    #[cfg(windows)]
    #[test]
    fn inherited_executable_path_includes_registry_and_appdata_npm_on_windows() {
        let path = inherited_executable_path().expect("inherited Windows PATH");
        let entries = env::split_paths(&path)
            .map(|entry| normalize_windows_path_dedup_key(&entry.to_string_lossy()))
            .collect::<Vec<_>>();

        assert!(
            entries
                .iter()
                .any(|entry| entry.ends_with(r"\windows\system32")),
            "expected System32 in refreshed Windows PATH: {entries:?}"
        );
        if let Some(app_data) = env::var_os("APPDATA") {
            let expected_npm = normalize_windows_path_dedup_key(
                &PathBuf::from(app_data).join("npm").to_string_lossy(),
            );
            assert!(
                entries.contains(&expected_npm),
                "expected %APPDATA%\\npm ({expected_npm}) in refreshed Windows PATH: {entries:?}"
            );
        }
        // Ensure case-insensitive deduplication produces unique entries.
        let unique: HashSet<&String> = entries.iter().collect();
        assert_eq!(unique.len(), entries.len());
    }
}
