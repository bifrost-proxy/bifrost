use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use crate::config::{AutomationError, Result};

const SHIM_MANAGER_PARENTS: &[&str] = &[
    "mise", ".mise", "asdf", ".asdf", "rtx", ".rtx", "anyenv", ".anyenv", "pyenv", ".pyenv",
    "rbenv", ".rbenv", "nodenv", ".nodenv", "jenv", ".jenv", "goenv", ".goenv", "phpenv",
    ".phpenv", "tfenv", ".tfenv", "volta", ".volta", "scoop",
];

/// Returns `true` when `path` resides inside a version-manager shim directory
/// (such as `mise/shims`, `asdf/shims`, `rtx/shims`, or `anyenv/shims`) that typically
/// fails under Chrome Native Messaging's minimal `PATH=/usr/bin:/bin` environment.
pub fn is_shim_binary_path(path: &Path) -> bool {
    let comps: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(os) => Some(os.to_string_lossy().to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    for (idx, comp) in comps.iter().enumerate() {
        if comp == "shims" {
            if let Some(prev) = idx.checked_sub(1).and_then(|i| comps.get(i)) {
                if SHIM_MANAGER_PARENTS.contains(&prev.as_str()) {
                    return true;
                }
            }
            if comps
                .iter()
                .take(idx)
                .any(|c| SHIM_MANAGER_PARENTS.contains(&c.as_str()))
            {
                return true;
            }
        }
    }
    false
}

/// Extracts the executable path referenced by an existing Bifrost-managed native host
/// launcher script (`bifrost-browser-host.{sh,cmd}` or `bifrost-codex-browser-host.{sh,cmd}`).
pub fn extract_launcher_target_binary(script_content: &str) -> Option<PathBuf> {
    for line in script_content.lines() {
        let trimmed = line.trim();
        if !trimmed.contains("browser-host") {
            continue;
        }
        let rest = trimmed.strip_prefix("exec ").unwrap_or(trimmed).trim();
        if let Some(quoted) = rest.strip_prefix('"') {
            if let Some(end) = quoted.find('"') {
                let candidate = &quoted[..end];
                if !candidate.is_empty() {
                    return Some(PathBuf::from(candidate));
                }
            }
        } else if let Some(first) = rest.split_whitespace().next() {
            if !first.is_empty() && !first.starts_with('#') && !first.starts_with('@') {
                return Some(PathBuf::from(first));
            }
        }
    }
    None
}

/// Probes `exe --version` in a minimal Chrome Native Messaging environment
/// (`PATH=/usr/bin:/bin` on Unix, with `MISE_*` / `ASDF_*` / `RTX_*` / `ANYENV_*` stripped)
/// to confirm the binary can launch without interactive shell initialization.
pub fn probe_binary_in_minimal_env(exe: &Path) -> bool {
    if !exe.is_file() {
        return false;
    }
    let mut cmd = Command::new(exe);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    for (key, _) in std::env::vars() {
        let upper = key.to_ascii_uppercase();
        if upper.starts_with("MISE_")
            || upper.starts_with("RTX_")
            || upper.starts_with("ASDF_")
            || upper.starts_with("ANYENV_")
        {
            cmd.env_remove(&key);
        }
    }
    #[cfg(unix)]
    {
        cmd.env("PATH", "/usr/bin:/bin");
    }
    #[cfg(windows)]
    {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        cmd.env("PATH", format!(r"{sys_root}\System32;{sys_root}"));
    }

    match cmd.output() {
        Ok(out) => out.status.success(),
        Err(_) => false,
    }
}

fn try_version_manager_which(shim_path: &Path) -> Option<PathBuf> {
    let bin_name = shim_path.file_name()?.to_str()?;
    let lower = shim_path.to_string_lossy().to_ascii_lowercase();
    let tool = if lower.contains("mise") {
        "mise"
    } else if lower.contains("asdf") {
        "asdf"
    } else if lower.contains("rtx") {
        "rtx"
    } else {
        return None;
    };
    let out = Command::new(tool)
        .args(["which", bin_name])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let resolved = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if resolved.is_empty() {
        return None;
    }
    let p = PathBuf::from(resolved);
    let canonical = std::fs::canonicalize(&p).unwrap_or(p);
    (canonical.is_file() && !is_shim_binary_path(&canonical)).then_some(canonical)
}

fn default_real_binary_fallbacks(candidate: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let bin_name = candidate
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bifrost");

    if is_shim_binary_path(candidate) {
        if let Some(real) = try_version_manager_which(candidate) {
            out.push(real);
        }
    }

    if let Ok(cur) = std::env::current_exe() {
        let canonical = std::fs::canonicalize(&cur).unwrap_or(cur);
        let matches_name = canonical
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(bin_name));
        if matches_name && canonical.is_file() && !is_shim_binary_path(&canonical) {
            out.push(canonical);
        }
    }

    #[cfg(target_os = "macos")]
    {
        out.push(PathBuf::from(
            "/Applications/Bifrost.app/Contents/Resources/resources/bin/bifrost",
        ));
    }
    if let Some(home) = dirs::home_dir() {
        out.push(home.join(".cargo").join("bin").join(bin_name));
        out.push(home.join(".local").join("bin").join(bin_name));
    }
    #[cfg(unix)]
    {
        out.push(PathBuf::from("/opt/homebrew/bin").join(bin_name));
        out.push(PathBuf::from("/usr/local/bin").join(bin_name));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join(bin_name);
            if p.is_file() && !is_shim_binary_path(&p) {
                out.push(std::fs::canonicalize(&p).unwrap_or(p));
            }
        }
    }
    out
}

/// Resolves `candidate` to a canonical, non-shim executable verified to run `--version`
/// in Chrome Native Messaging's minimal environment. When `candidate` does not exist on disk
/// and is not a shim path (e.g. unit-test placeholder paths), returns `candidate` unchanged.
pub fn resolve_verified_host_launcher_binary(
    candidate: &Path,
    existing_script: Option<&str>,
) -> Result<PathBuf> {
    let fallbacks = if is_shim_binary_path(candidate) {
        default_real_binary_fallbacks(candidate)
    } else {
        Vec::new()
    };
    resolve_verified_host_launcher_binary_with_fallbacks(candidate, existing_script, &fallbacks)
}

pub(crate) fn is_cargo_test_harness_binary(path: &Path) -> bool {
    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let Some((prefix, hash)) = stem.rsplit_once('-') else {
        return false;
    };
    if prefix.is_empty() || hash.len() != 16 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return false;
    }
    match path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
    {
        Some("deps") => true,
        Some("out") => {
            path.parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                == Some(hash)
        }
        _ => false,
    }
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "exe" | "cmd" | "bat"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

pub(crate) fn resolve_verified_host_launcher_binary_with_fallbacks(
    candidate: &Path,
    existing_script: Option<&str>,
    fallback_candidates: &[PathBuf],
) -> Result<PathBuf> {
    let is_shim = is_shim_binary_path(candidate);
    let existing_working = existing_script
        .and_then(extract_launcher_target_binary)
        .map(|p| std::fs::canonicalize(&p).unwrap_or(p))
        .filter(|p| !is_shim_binary_path(p) && probe_binary_in_minimal_env(p));
    if !is_shim && is_cargo_test_harness_binary(candidate) {
        return Ok(std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf()));
    }
    if !is_shim && !is_executable_file(candidate) {
        if let Some(existing_bin) = existing_working {
            return Err(AutomationError::BrowserCdp(format!(
                "refusing to overwrite working native host launcher ('{}') with non-executable binary '{}'",
                existing_bin.display(),
                candidate.display()
            )));
        }
        return Ok(candidate.to_path_buf());
    }

    let mut ordered: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut push_unique = |p: PathBuf| {
        let canonical = std::fs::canonicalize(&p).unwrap_or(p);
        if seen.insert(canonical.clone()) {
            ordered.push(canonical);
        }
    };

    if candidate.exists() {
        let canonical =
            std::fs::canonicalize(candidate).unwrap_or_else(|_| candidate.to_path_buf());
        if !is_shim_binary_path(&canonical) {
            push_unique(canonical);
        }
    }

    for fb in fallback_candidates {
        if fb.exists() {
            let canonical = std::fs::canonicalize(fb).unwrap_or_else(|_| fb.clone());
            if !is_shim_binary_path(&canonical) {
                push_unique(canonical);
            }
        }
    }

    for path in &ordered {
        if probe_binary_in_minimal_env(path) {
            return Ok(path.clone());
        }
    }

    if let Some(existing_canonical) = existing_working {
        return Err(AutomationError::BrowserCdp(format!(
            "refusing to overwrite working native host launcher ('{}') with unverified binary '{}'",
            existing_canonical.display(),
            candidate.display()
        )));
    }

    Err(AutomationError::BrowserCdp(format!(
        "native host binary '{}' failed minimal-env `--version` probe and no verified non-shim binary was found",
        candidate.display()
    )))
}
