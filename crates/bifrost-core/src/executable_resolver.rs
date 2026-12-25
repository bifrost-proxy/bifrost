use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use crate::process_environment::inherited_executable_path;

/// Standard Windows `PATHEXT` fallback when `PATHEXT` is unset or yields no supported entries.
pub const DEFAULT_WINDOWS_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

const WINDOWS_NATIVE_EXTENSIONS: &[&str] = &[".exe", ".com"];
const WINDOWS_BATCH_EXTENSIONS: &[&str] = &[".cmd", ".bat"];

/// Outcome of resolving an external CLI executable before spawning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedExecutable {
    /// Invoke directly via `Command::new(path)` and `.args(args)`.
    Direct(PathBuf),
    /// Windows `.cmd` / `.bat` shim that must be wrapped with `cmd.exe /d /s /c`.
    WindowsBatchShim(PathBuf),
}

impl ResolvedExecutable {
    pub fn path(&self) -> &Path {
        match self {
            Self::Direct(path) | Self::WindowsBatchShim(path) => path.as_path(),
        }
    }

    pub fn is_windows_batch_shim(&self) -> bool {
        matches!(self, Self::WindowsBatchShim(_))
    }
}

/// Concrete `cmd.exe /d /s /c` invocation for a Windows `.cmd` / `.bat` shim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsBatchInvocation {
    pub cmd_exe: PathBuf,
    pub flags: [&'static str; 3],
    pub raw_command_line: String,
}

/// Looks up an environment variable in a config map, optionally case-insensitively
/// (matching Windows environment semantics while preferring an exact key match first).
pub fn explicit_env_value<'a>(
    env: &'a BTreeMap<String, String>,
    name: &str,
    case_insensitive: bool,
) -> Option<&'a str> {
    if let Some(exact) = env.get(name) {
        return Some(exact.as_str());
    }
    if !case_insensitive {
        return None;
    }
    env.iter()
        .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value.as_str()))
}

pub fn has_explicit_path_env(env: &BTreeMap<String, String>, case_insensitive: bool) -> bool {
    explicit_env_value(env, "PATH", case_insensitive).is_some()
}

/// Returns the effective `PATH` for a child command: respects explicit `env.PATH`
/// (case-insensitive on Windows), otherwise returns the dynamically refreshed
/// [`inherited_executable_path`].
pub fn effective_executable_path_for_env(env: &BTreeMap<String, String>) -> Option<OsString> {
    if let Some(explicit) = explicit_env_value(env, "PATH", cfg!(windows)) {
        return Some(OsString::from(explicit));
    }
    inherited_executable_path()
}

/// Parses a Windows `PATHEXT` string into lowercase dotted extensions supported by
/// Bifrost, always prioritizing native executables (`.exe`, `.com`) ahead of batch
/// shims (`.cmd`, `.bat`) while preserving relative order within the batch tier.
pub fn parse_windows_pathext(raw: Option<&str>) -> Vec<String> {
    let mut parsed = Vec::new();
    if let Some(raw) = raw {
        for segment in raw.split(';') {
            let trimmed = segment.trim().trim_matches('"').trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = if trimmed.starts_with('.') {
                trimmed.to_ascii_lowercase()
            } else {
                format!(".{}", trimmed.to_ascii_lowercase())
            };
            let is_supported = WINDOWS_NATIVE_EXTENSIONS.contains(&normalized.as_str())
                || WINDOWS_BATCH_EXTENSIONS.contains(&normalized.as_str());
            if is_supported && !parsed.contains(&normalized) {
                parsed.push(normalized);
            }
        }
    }

    if parsed.is_empty() {
        return vec![
            ".exe".to_string(),
            ".com".to_string(),
            ".bat".to_string(),
            ".cmd".to_string(),
        ];
    }

    let mut ordered = Vec::with_capacity(parsed.len());
    for native in WINDOWS_NATIVE_EXTENSIONS {
        if parsed.iter().any(|ext| ext == native) {
            ordered.push((*native).to_string());
        }
    }
    for ext in parsed {
        if WINDOWS_BATCH_EXTENSIONS.contains(&ext.as_str()) {
            ordered.push(ext);
        }
    }
    ordered
}

pub fn is_windows_batch_shim_path(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
}

pub fn is_windows_native_executable_path(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("exe") || ext.eq_ignore_ascii_case("com"))
}

/// Strips a trailing Windows executable/shim extension (`.exe`, `.com`, `.cmd`, `.bat`)
/// case-insensitively from a file name.
pub fn strip_windows_executable_extension(file_name: &str) -> &str {
    for suffix in [".exe", ".com", ".cmd", ".bat"] {
        if file_name.len() > suffix.len() {
            let split_at = file_name.len() - suffix.len();
            if file_name.is_char_boundary(split_at)
                && file_name[split_at..].eq_ignore_ascii_case(suffix)
            {
                return &file_name[..split_at];
            }
        }
    }
    file_name
}

fn has_supported_windows_extension(value: &str) -> bool {
    let path = Path::new(value);
    is_windows_native_executable_path(path) || is_windows_batch_shim_path(path)
}

fn has_windows_drive_prefix(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn has_path_separator(value: &str) -> bool {
    value.contains('/') || value.contains('\\') || has_windows_drive_prefix(value)
}

fn append_extension_suffix(base: &Path, ext: &str) -> PathBuf {
    let mut raw = base.as_os_str().to_os_string();
    raw.push(ext);
    PathBuf::from(raw)
}

fn classify_windows_candidate(path: PathBuf) -> ResolvedExecutable {
    if is_windows_batch_shim_path(&path) {
        ResolvedExecutable::WindowsBatchShim(path)
    } else {
        ResolvedExecutable::Direct(path)
    }
}

/// Resolves an executable according to Windows `PATH` and `PATHEXT` rules:
///
/// - Searches `path_dirs` in precedence order for bare command names.
/// - Prefers native `.exe` / `.com` over `.cmd` / `.bat` within each directory.
/// - Explicitly skips extensionless POSIX npm shims (e.g. `codex` next to `codex.cmd`).
/// - Respects explicit absolute or relative paths (resolving `.exe`/`.cmd` siblings when
///   an explicit path omits the extension, such as `C:\...\npm\codex`).
pub fn resolve_windows_executable_in_dirs(
    executable: &str,
    path_dirs: &[PathBuf],
    pathext: Option<&str>,
    work_dir: Option<&Path>,
) -> ResolvedExecutable {
    if executable.is_empty() {
        return ResolvedExecutable::Direct(PathBuf::from(executable));
    }

    let extensions = parse_windows_pathext(pathext);
    let has_known_ext = has_supported_windows_extension(executable);

    if has_path_separator(executable) {
        let raw_path = PathBuf::from(executable);
        let mut candidate_bases = Vec::with_capacity(2);
        if raw_path.is_absolute() || has_windows_drive_prefix(executable) {
            candidate_bases.push(raw_path);
        } else {
            if let Some(wd) = work_dir {
                candidate_bases.push(wd.join(executable));
            }
            candidate_bases.push(raw_path);
        }

        for base in candidate_bases {
            if has_known_ext {
                if base.is_file() {
                    return classify_windows_candidate(base);
                }
                continue;
            }
            for ext in &extensions {
                let candidate = append_extension_suffix(&base, ext);
                if candidate.is_file() {
                    return classify_windows_candidate(candidate);
                }
            }
            // If the user explicitly pointed to a file with a custom non-PATHEXT extension
            // (not an extensionless POSIX shim), respect it directly.
            if base.extension().is_some() && base.is_file() {
                return ResolvedExecutable::Direct(base);
            }
        }

        return ResolvedExecutable::Direct(PathBuf::from(executable));
    }

    for dir in path_dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        if has_known_ext {
            let candidate = dir.join(executable);
            if candidate.is_file() {
                return classify_windows_candidate(candidate);
            }
            continue;
        }
        for ext in &extensions {
            let candidate = dir.join(format!("{executable}{ext}"));
            if candidate.is_file() {
                return classify_windows_candidate(candidate);
            }
        }
    }

    ResolvedExecutable::Direct(PathBuf::from(executable))
}

#[cfg(unix)]
fn is_unix_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

#[cfg(not(windows))]
pub fn resolve_unix_executable_in_dirs(
    executable: &str,
    path_dirs: &[PathBuf],
    work_dir: Option<&Path>,
) -> ResolvedExecutable {
    if executable.is_empty() {
        return ResolvedExecutable::Direct(PathBuf::from(executable));
    }
    if executable.contains('/') {
        let raw_path = PathBuf::from(executable);
        if !raw_path.is_absolute() {
            if let Some(wd) = work_dir {
                let candidate = wd.join(executable);
                if is_unix_executable_file(&candidate) {
                    return ResolvedExecutable::Direct(candidate);
                }
            }
        }
        return ResolvedExecutable::Direct(raw_path);
    }

    for dir in path_dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(executable);
        if is_unix_executable_file(&candidate) {
            return ResolvedExecutable::Direct(candidate);
        }
    }

    ResolvedExecutable::Direct(PathBuf::from(executable))
}

/// Resolves an executable for the current host OS using the effective environment.
pub fn resolve_executable_for_env(
    executable: &str,
    env: &BTreeMap<String, String>,
    work_dir: Option<&Path>,
) -> ResolvedExecutable {
    let effective_path = effective_executable_path_for_env(env);
    let path_dirs = effective_path
        .as_deref()
        .map(env::split_paths)
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();

    #[cfg(windows)]
    {
        let pathext = explicit_env_value(env, "PATHEXT", true)
            .map(ToString::to_string)
            .or_else(|| env::var("PATHEXT").ok());
        resolve_windows_executable_in_dirs(executable, &path_dirs, pathext.as_deref(), work_dir)
    }

    #[cfg(not(windows))]
    {
        resolve_unix_executable_in_dirs(executable, &path_dirs, work_dir)
    }
}

fn needs_windows_cmd_quoting(arg: &str) -> bool {
    arg.is_empty()
        || !arg.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'-' | b'_' | b'.' | b'/' | b'\\' | b':' | b'@' | b'+' | b'~'
                )
        })
}

/// Encodes a single argument for passing through `cmd.exe /d /s /c` to a Windows
/// `.cmd` / `.bat` shim (which forwards `%*` to a native MSVC UCRT binary such as `node.exe`).
///
/// Design properties:
/// - Rejects CR/LF/NUL characters that cannot be represented safely in a `cmd.exe` line.
/// - Wraps arguments containing spaces, batch delimiters (`=`, `,`, `;`), or shell
///   metacharacters (`&`, `|`, `<`, `>`, `(`, `)`, `^`, `!`, `%`, `"`) in double quotes.
/// - Encodes embedded `"` as `""` (doubling preceding backslashes) so every non-quote
///   character remains strictly inside `cmd.exe` quotes across both outer `/c` parsing
///   and inner `%*` expansion while decoding back to the exact original string in UCRT.
/// - Isolates `%` as `"%"` (doubling preceding backslashes) so `cmd.exe /c` does not
///   expand `%VAR%` environment variables while UCRT concatenates the adjacent segments
///   back to the exact literal `%VAR%`.
pub fn quote_windows_cmd_arg(arg: &str) -> Result<String, String> {
    if arg.contains(['\r', '\n', '\0']) {
        return Err(
            "Windows .cmd/.bat arguments cannot contain CR, LF, or NUL characters".to_string(),
        );
    }
    if !needs_windows_cmd_quoting(arg) {
        return Ok(arg.to_string());
    }

    let mut out = String::with_capacity(arg.len() + 4);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
            }
            '"' => {
                for _ in 0..(backslashes * 2) {
                    out.push('\\');
                }
                backslashes = 0;
                out.push_str("\"\"");
            }
            '%' => {
                for _ in 0..(backslashes * 2) {
                    out.push('\\');
                }
                backslashes = 0;
                out.push_str("\"%\"");
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    Ok(out)
}

fn quote_windows_batch_path(batch_path: &Path) -> Result<String, String> {
    let raw = batch_path.to_string_lossy();
    if raw.is_empty() {
        return Err("Windows .cmd/.bat path must not be empty".to_string());
    }
    if raw.contains(['\r', '\n', '\0', '"']) {
        return Err(
            "Windows .cmd/.bat path cannot contain CR, LF, NUL, or double-quote characters"
                .to_string(),
        );
    }
    if !raw.contains('%') {
        return Ok(format!("\"{raw}\""));
    }
    let mut out = String::with_capacity(raw.len() + 6);
    out.push('"');
    for ch in raw.chars() {
        if ch == '%' {
            out.push_str("\"%\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    Ok(out)
}

pub fn resolve_windows_cmd_exe_from(comspec: Option<&Path>, system_root: Option<&Path>) -> PathBuf {
    if let Some(comspec) = comspec {
        if !comspec.as_os_str().is_empty() && comspec.is_file() {
            return comspec.to_path_buf();
        }
    }
    if let Some(system_root) = system_root {
        let candidate = system_root.join("System32").join("cmd.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("cmd.exe")
}

pub fn resolve_windows_cmd_exe() -> PathBuf {
    let comspec = env::var_os("ComSpec").map(PathBuf::from);
    let system_root = env::var_os("SystemRoot").map(PathBuf::from);
    resolve_windows_cmd_exe_from(comspec.as_deref(), system_root.as_deref())
}

/// Builds a `cmd.exe /d /s /c "<command>"` invocation for a Windows `.cmd` / `.bat` shim.
///
/// The returned `raw_command_line` is wrapped in a single outer pair of quotes so
/// `cmd.exe /s` strips only those outermost quotes and executes the inner command
/// verbatim. Callers on Windows must pass `raw_command_line` via `CommandExt::raw_arg`.
pub fn build_windows_batch_invocation(
    batch_path: &Path,
    args: &[String],
    cmd_exe: Option<&Path>,
) -> Result<WindowsBatchInvocation, String> {
    let mut inner = quote_windows_batch_path(batch_path)?;
    for arg in args {
        inner.push(' ');
        inner.push_str(&quote_windows_cmd_arg(arg)?);
    }

    let cmd_exe = cmd_exe
        .map(Path::to_path_buf)
        .unwrap_or_else(resolve_windows_cmd_exe);

    Ok(WindowsBatchInvocation {
        cmd_exe,
        flags: ["/d", "/s", "/c"],
        raw_command_line: format!("\"{inner}\""),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_windows_pathext_prioritizes_native_executables_and_filters_unsupported() {
        assert_eq!(
            parse_windows_pathext(Some(".COM;.EXE;.BAT;.CMD;.PS1;.VBS")),
            vec![".exe", ".com", ".bat", ".cmd"]
        );
        assert_eq!(
            parse_windows_pathext(Some(".CMD;.BAT;.EXE")),
            vec![".exe", ".cmd", ".bat"]
        );
        assert_eq!(parse_windows_pathext(Some("cmd;exe")), vec![".exe", ".cmd"]);
        assert_eq!(
            parse_windows_pathext(Some(".PS1;.VBS")),
            vec![".exe", ".com", ".bat", ".cmd"]
        );
        assert_eq!(
            parse_windows_pathext(None),
            vec![".exe", ".com", ".bat", ".cmd"]
        );
    }

    #[test]
    fn strip_windows_executable_extension_handles_case_and_all_supported_extensions() {
        assert_eq!(strip_windows_executable_extension("codex.exe"), "codex");
        assert_eq!(strip_windows_executable_extension("CODEX.CMD"), "CODEX");
        assert_eq!(strip_windows_executable_extension("traex.bat"), "traex");
        assert_eq!(strip_windows_executable_extension("tool.COM"), "tool");
        assert_eq!(strip_windows_executable_extension("codex"), "codex");
        assert_eq!(strip_windows_executable_extension(".exe"), ".exe");
    }

    #[test]
    fn windows_resolver_skips_extensionless_posix_shim_and_resolves_cmd() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("codex"), "#!/bin/sh\nexec node codex.js\n").unwrap();
        let cmd_path = dir.path().join("codex.cmd");
        std::fs::write(&cmd_path, "@echo off\r\n").unwrap();
        std::fs::write(dir.path().join("codex.ps1"), "# ps1 shim\n").unwrap();

        let resolved = resolve_windows_executable_in_dirs(
            "codex",
            &[dir.path().to_path_buf()],
            Some(DEFAULT_WINDOWS_PATHEXT),
            None,
        );
        assert_eq!(resolved, ResolvedExecutable::WindowsBatchShim(cmd_path));
        assert!(resolved.is_windows_batch_shim());
    }

    #[test]
    fn windows_resolver_skips_posix_shim_dir_and_continues_to_next_path_dir() {
        let posix_only_dir = tempfile::tempdir().expect("posix dir");
        let cmd_dir = tempfile::tempdir().expect("cmd dir");
        std::fs::write(posix_only_dir.path().join("claude"), "#!/bin/sh\n").unwrap();
        let claude_cmd = cmd_dir.path().join("claude.cmd");
        std::fs::write(&claude_cmd, "@echo off\r\n").unwrap();

        let resolved = resolve_windows_executable_in_dirs(
            "claude",
            &[
                posix_only_dir.path().to_path_buf(),
                cmd_dir.path().to_path_buf(),
            ],
            Some(DEFAULT_WINDOWS_PATHEXT),
            None,
        );
        assert_eq!(resolved, ResolvedExecutable::WindowsBatchShim(claude_cmd));
    }

    #[test]
    fn windows_resolver_prefers_native_exe_over_cmd_in_same_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let exe_path = dir.path().join("codex.exe");
        std::fs::write(&exe_path, b"MZ").unwrap();
        std::fs::write(dir.path().join("codex.cmd"), "@echo off\r\n").unwrap();
        std::fs::write(dir.path().join("codex.bat"), "@echo off\r\n").unwrap();
        std::fs::write(dir.path().join("codex"), "#!/bin/sh\n").unwrap();

        // Even when PATHEXT lists .CMD ahead of .EXE, native .exe wins.
        let resolved = resolve_windows_executable_in_dirs(
            "codex",
            &[dir.path().to_path_buf()],
            Some(".CMD;.BAT;.EXE;.COM"),
            None,
        );
        assert_eq!(resolved, ResolvedExecutable::Direct(exe_path.clone()));
        assert!(!resolved.is_windows_batch_shim());
        assert_eq!(resolved.path(), exe_path.as_path());
    }

    #[test]
    fn windows_resolver_respects_path_directory_precedence_and_explicit_paths() {
        let first_dir = tempfile::tempdir().expect("first dir");
        let second_dir = tempfile::tempdir().expect("second dir");
        let first_cmd = first_dir.path().join("traex.cmd");
        let second_exe = second_dir.path().join("traex.exe");
        std::fs::write(&first_cmd, "@echo off\r\n").unwrap();
        std::fs::write(&second_exe, b"MZ").unwrap();

        // Earlier PATH directory takes precedence over later directories.
        let resolved = resolve_windows_executable_in_dirs(
            "traex",
            &[
                first_dir.path().to_path_buf(),
                second_dir.path().to_path_buf(),
            ],
            Some(DEFAULT_WINDOWS_PATHEXT),
            None,
        );
        assert_eq!(
            resolved,
            ResolvedExecutable::WindowsBatchShim(first_cmd.clone())
        );

        // Explicit absolute .cmd path wraps as WindowsBatchShim regardless of PATH.
        let explicit_cmd = resolve_windows_executable_in_dirs(
            &first_cmd.to_string_lossy(),
            &[second_dir.path().to_path_buf()],
            Some(DEFAULT_WINDOWS_PATHEXT),
            None,
        );
        assert_eq!(
            explicit_cmd,
            ResolvedExecutable::WindowsBatchShim(first_cmd.clone())
        );

        // Explicit absolute extensionless path resolves sibling .cmd and ignores POSIX shim.
        std::fs::write(first_dir.path().join("traex"), "#!/bin/sh\n").unwrap();
        let explicit_no_ext = first_dir.path().join("traex");
        let resolved_no_ext = resolve_windows_executable_in_dirs(
            &explicit_no_ext.to_string_lossy(),
            &[],
            Some(DEFAULT_WINDOWS_PATHEXT),
            None,
        );
        assert_eq!(
            resolved_no_ext,
            ResolvedExecutable::WindowsBatchShim(first_cmd)
        );

        // Explicit relative path with work_dir resolves against work_dir.
        let rel_dir = tempfile::tempdir().expect("rel dir");
        std::fs::create_dir_all(rel_dir.path().join("bin")).unwrap();
        let rel_bat = rel_dir.path().join("bin").join("my.tool.bat");
        std::fs::write(&rel_bat, "@echo off\r\n").unwrap();
        let resolved_rel = resolve_windows_executable_in_dirs(
            "bin/my.tool",
            &[],
            Some(DEFAULT_WINDOWS_PATHEXT),
            Some(rel_dir.path()),
        );
        assert_eq!(resolved_rel, ResolvedExecutable::WindowsBatchShim(rel_bat));

        // Explicit custom non-PATHEXT extension file stays Direct.
        let custom_bin = first_dir.path().join("runner.bin");
        std::fs::write(&custom_bin, b"bin").unwrap();
        let resolved_custom = resolve_windows_executable_in_dirs(
            &custom_bin.to_string_lossy(),
            &[],
            Some(DEFAULT_WINDOWS_PATHEXT),
            None,
        );
        assert_eq!(resolved_custom, ResolvedExecutable::Direct(custom_bin));

        // Missing executable falls back to Direct so OS reports NotFound cleanly.
        let missing = resolve_windows_executable_in_dirs(
            "definitely-missing-cli",
            &[first_dir.path().to_path_buf()],
            Some(DEFAULT_WINDOWS_PATHEXT),
            None,
        );
        assert_eq!(
            missing,
            ResolvedExecutable::Direct(PathBuf::from("definitely-missing-cli"))
        );
    }

    #[test]
    fn explicit_env_value_handles_case_sensitivity_and_effective_path() {
        let mut env = BTreeMap::new();
        env.insert("Path".to_string(), r"C:\Custom\Bin".to_string());
        assert_eq!(
            explicit_env_value(&env, "PATH", true),
            Some(r"C:\Custom\Bin")
        );
        assert_eq!(explicit_env_value(&env, "PATH", false), None);
        assert!(has_explicit_path_env(&env, true));
        assert!(!has_explicit_path_env(&env, false));

        env.insert("PATH".to_string(), r"C:\Exact\Bin".to_string());
        assert_eq!(
            explicit_env_value(&env, "PATH", true),
            Some(r"C:\Exact\Bin")
        );
        assert_eq!(
            effective_executable_path_for_env(&env),
            Some(OsString::from(r"C:\Exact\Bin"))
        );
    }

    #[test]
    fn quote_windows_cmd_arg_escapes_spaces_quotes_metachars_percents_and_backslashes() {
        assert_eq!(quote_windows_cmd_arg("app-server").unwrap(), "app-server");
        assert_eq!(quote_windows_cmd_arg("--stdio").unwrap(), "--stdio");
        assert_eq!(quote_windows_cmd_arg("stdio://").unwrap(), "stdio://");
        assert_eq!(quote_windows_cmd_arg("").unwrap(), r#""""#);
        assert_eq!(
            quote_windows_cmd_arg(r"C:\Users\My User\repo").unwrap(),
            r#""C:\Users\My User\repo""#
        );
        assert_eq!(
            quote_windows_cmd_arg(r"C:\Users\My User\").unwrap(),
            r#""C:\Users\My User\\""#
        );
        assert_eq!(
            quote_windows_cmd_arg(r#"approval_policy="never""#).unwrap(),
            r#""approval_policy=""never""""#
        );
        assert_eq!(
            quote_windows_cmd_arg(r#"key="a & b | c > d (e) ^ f""#).unwrap(),
            r#""key=""a & b | c > d (e) ^ f""""#
        );
        assert_eq!(quote_windows_cmd_arg(r#"a\"b"#).unwrap(), r#""a\\""b""#);
        assert_eq!(quote_windows_cmd_arg("%OS%").unwrap(), r#"""%"OS"%"""#);
        assert_eq!(
            quote_windows_cmd_arg(r"a\%OS%").unwrap(),
            r#""a\\"%"OS"%"""#
        );

        assert!(quote_windows_cmd_arg("line1\nline2").is_err());
        assert!(quote_windows_cmd_arg("line1\rline2").is_err());
        assert!(quote_windows_cmd_arg("a\0b").is_err());
    }

    #[test]
    fn build_windows_batch_invocation_wraps_cmd_d_s_c_and_validates_path() {
        let invocation = build_windows_batch_invocation(
            Path::new(r"C:\Users\My User\AppData\Roaming\npm\codex.cmd"),
            &[
                "app-server".to_string(),
                "--config".to_string(),
                r#"approval_policy="never""#.to_string(),
                r"C:\My Projects\A & B".to_string(),
            ],
            Some(Path::new(r"C:\Windows\System32\cmd.exe")),
        )
        .expect("batch invocation");

        assert_eq!(
            invocation.cmd_exe,
            PathBuf::from(r"C:\Windows\System32\cmd.exe")
        );
        assert_eq!(invocation.flags, ["/d", "/s", "/c"]);
        assert_eq!(
            invocation.raw_command_line,
            r#"""C:\Users\My User\AppData\Roaming\npm\codex.cmd" app-server --config "approval_policy=""never""" "C:\My Projects\A & B"""#
        );

        let percent_path = build_windows_batch_invocation(
            Path::new(r"C:\Users\100%dev\codex.cmd"),
            &[],
            Some(Path::new("cmd.exe")),
        )
        .expect("percent path invocation");
        assert_eq!(
            percent_path.raw_command_line,
            r#"""C:\Users\100"%"dev\codex.cmd"""#
        );

        assert!(build_windows_batch_invocation(Path::new(""), &[], None).is_err());
        assert!(build_windows_batch_invocation(Path::new("bad\"path.cmd"), &[], None).is_err());
        assert!(build_windows_batch_invocation(Path::new("bad\npath.cmd"), &[], None).is_err());
    }

    #[test]
    fn resolve_windows_cmd_exe_from_prefers_comspec_then_systemroot_then_fallback() {
        let temp = tempfile::tempdir().expect("tempdir");
        let comspec = temp.path().join("custom-cmd.exe");
        std::fs::write(&comspec, b"MZ").unwrap();
        let sysroot = temp.path().join("Windows");
        std::fs::create_dir_all(sysroot.join("System32")).unwrap();
        let sys_cmd = sysroot.join("System32").join("cmd.exe");
        std::fs::write(&sys_cmd, b"MZ").unwrap();

        assert_eq!(
            resolve_windows_cmd_exe_from(Some(&comspec), Some(&sysroot)),
            comspec
        );
        assert_eq!(
            resolve_windows_cmd_exe_from(Some(&temp.path().join("missing.exe")), Some(&sysroot)),
            sys_cmd
        );
        assert_eq!(
            resolve_windows_cmd_exe_from(None, Some(&temp.path().join("missing-root"))),
            PathBuf::from("cmd.exe")
        );
    }

    #[cfg(unix)]
    #[test]
    fn unix_resolver_skips_non_executable_files_and_resolves_work_dir_relative_paths() {
        use std::os::unix::fs::PermissionsExt;

        let dir1 = tempfile::tempdir().expect("dir1");
        let dir2 = tempfile::tempdir().expect("dir2");
        let non_exec = dir1.path().join("codex");
        std::fs::write(&non_exec, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();

        let exec_file = dir2.path().join("codex");
        std::fs::write(&exec_file, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exec_file, std::fs::Permissions::from_mode(0o755)).unwrap();

        let resolved = resolve_unix_executable_in_dirs(
            "codex",
            &[dir1.path().to_path_buf(), dir2.path().to_path_buf()],
            None,
        );
        assert_eq!(resolved, ResolvedExecutable::Direct(exec_file));

        let rel_resolved = resolve_unix_executable_in_dirs("./codex", &[], Some(dir2.path()));
        assert_eq!(
            rel_resolved,
            ResolvedExecutable::Direct(dir2.path().join("./codex"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_batch_invocation_executes_real_cmd_shim_with_stdio_and_special_args() {
        use std::io::Write;
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        let dir = tempfile::tempdir().expect("tempdir");
        let spaced_dir = dir.path().join("dir with spaces & amp");
        std::fs::create_dir_all(&spaced_dir).unwrap();

        // Write a POSIX shim alongside a Windows .cmd shim — resolver must pick .cmd.
        std::fs::write(spaced_dir.join("mycli"), "#!/bin/sh\nexit 99\n").unwrap();
        let shim_path = spaced_dir.join("mycli.cmd");
        let marker_file = dir.path().join("injected.txt");
        // Echo stdin line and raw args; if `&` were unquoted, `echo pwned > marker` would run.
        std::fs::write(
            &shim_path,
            "@echo off\r\nset /p INPUT_LINE=\r\necho STDIN=%INPUT_LINE%\r\necho ARGS=%*\r\necho STDERR_OK 1>&2\r\n",
        )
        .unwrap();

        let mut env_map = BTreeMap::new();
        env_map.insert(
            "PATH".to_string(),
            spaced_dir.to_string_lossy().into_owned(),
        );
        let resolved = resolve_executable_for_env("mycli", &env_map, None);
        assert_eq!(
            resolved,
            ResolvedExecutable::WindowsBatchShim(shim_path.clone())
        );

        let args = vec![
            "--config".to_string(),
            r#"approval_policy="never""#.to_string(),
            format!("safe & echo pwned > \"{}\"", marker_file.display()),
            "%OS%".to_string(),
        ];
        let invocation = build_windows_batch_invocation(&shim_path, &args, None).unwrap();

        let mut child = Command::new(&invocation.cmd_exe)
            .args(invocation.flags)
            .raw_arg(&invocation.raw_command_line)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn wrapped cmd shim");

        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"hello-from-stdin\r\n")
            .unwrap();
        let output = child.wait_with_output().expect("wait wrapped cmd shim");
        assert!(
            output.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stdout.contains("STDIN=hello-from-stdin"), "stdout={stdout}");
        assert!(stdout.contains("--config"), "stdout={stdout}");
        assert!(stderr.contains("STDERR_OK"), "stderr={stderr}");
        assert!(
            !marker_file.exists(),
            "shell metacharacter injection must not execute"
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_batch_invocation_round_trips_exact_argv_through_npm_style_node_shim() {
        use std::os::windows::process::CommandExt;
        use std::process::{Command, Stdio};

        let Some(node_path) = resolve_executable_for_env("node", &BTreeMap::new(), None)
            .path()
            .is_file()
            .then(|| {
                resolve_executable_for_env("node", &BTreeMap::new(), None)
                    .path()
                    .to_path_buf()
            })
        else {
            return;
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let shim_dir = dir.path().join("npm shims");
        std::fs::create_dir_all(&shim_dir).unwrap();
        let script_path = shim_dir.join("echo-argv.js");
        std::fs::write(
            &script_path,
            "process.stdout.write(JSON.stringify(process.argv.slice(2)));",
        )
        .unwrap();
        let shim_path = shim_dir.join("codex.cmd");
        std::fs::write(
            &shim_path,
            format!(
                "@ECHO off\r\n\"{}\" \"{}\" %*\r\n",
                node_path.display(),
                script_path.display()
            ),
        )
        .unwrap();

        let expected_args = vec![
            "app-server".to_string(),
            "--stdio".to_string(),
            "--config".to_string(),
            r#"approval_policy="never""#.to_string(),
            r#"model_reasoning_effort="high""#.to_string(),
            r"C:\Users\My User\repo\".to_string(),
            r"C:\My Projects\A & B | C (1)".to_string(),
            r#"nested="a & b | c""#.to_string(),
            r#"slash\"quote"#.to_string(),
            "%OS%".to_string(),
            String::new(),
        ];

        let invocation = build_windows_batch_invocation(&shim_path, &expected_args, None).unwrap();
        let output = Command::new(&invocation.cmd_exe)
            .args(invocation.flags)
            .raw_arg(&invocation.raw_command_line)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run npm-style node shim");
        assert!(
            output.status.success(),
            "stderr={}",
            String::from_utf8_lossy(&output.stderr)
        );
        let actual_args: Vec<String> = serde_json::from_slice(&output.stdout).expect("json argv");
        assert_eq!(actual_args, expected_args);
    }
}
