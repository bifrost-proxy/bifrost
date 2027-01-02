//! Remote file operations for the Remote Invoke subsystem.
//!
//! Every handler here is invoked *after* [`bifrost_core::file_access::FileAccessPolicy::check`]
//! has produced a [`PolicyDecision`]. The handlers themselves perform no
//! additional access control — they only translate the decision into
//! `tokio::fs` calls and a wire response.
//!
//! See `design/remote-invoke-file-api.md` §4 for the response schemas.

use std::collections::VecDeque;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use base64::Engine;
use bifrost_core::file_access::{
    DenyMatcher, FileAccessError, FileOp, GlobMatcher, PolicyDecision,
};
use bifrost_core::{BifrostError, Result};
use futures_util::FutureExt;
use ring::digest::{Context, SHA256};
use serde_json::{json, Value};
use tokio::fs;
use tokio::io::AsyncReadExt;

const BINARY_SNIFF_BYTES: usize = 8 * 1024;
const DEFAULT_LIST_DEPTH: u32 = 1;
const DEFAULT_LIST_MAX: usize = 2_000;
const DEFAULT_GLOB_MAX: usize = 1_000;
const DEFAULT_SEARCH_MAX: usize = 500;
/// Safety ceiling on total hits collected before pagination, independent of the
/// per-page `max`. Prevents an unbounded regex match set from exhausting memory
/// while still allowing cursor-based paging up to this many results.
const SEARCH_HARD_CAP: usize = 50_000;
const DEFAULT_SEARCH_SCAN_BYTES: u64 = 4 * 1024 * 1024;
const MAX_ENTRIES_PER_DIR: usize = 10_000;
const MAX_READ_MANY_FILES: usize = 100;
const MAX_READ_MANY_TOTAL_BYTES: u64 = 16 * 1024 * 1024;

/// Directories skipped by default in `file.list`, `file.glob`, and `file.search`.
const DEFAULT_EXCLUDE_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    "__pycache__",
    ".svn",
    ".hg",
];

/// Returns `true` if `dir_name` should be skipped during directory traversal.
fn should_skip_dir(dir_name: &str, extra_excludes: &[String]) -> bool {
    if DEFAULT_EXCLUDE_DIRS.contains(&dir_name) {
        return true;
    }
    extra_excludes.iter().any(|e| e == dir_name)
}

fn fa_to_bifrost(err: FileAccessError) -> BifrostError {
    BifrostError::Config(format!("[{}] {}", err.code(), err))
}

fn io_err(ctx: &str, err: std::io::Error) -> BifrostError {
    BifrostError::Config(format!("[file.io_error] {}: {}", ctx, err))
}

/// Map an io error to a *structural* wire code where the errno carries
/// actionable meaning, falling back to the generic `[file.io_error]`.
/// This lets CLIs branch on `file.already_exists` / `file.not_found` /
/// `file.cross_device` instead of string-matching opaque OS messages.
fn io_err_structured(ctx: &str, err: std::io::Error) -> BifrostError {
    use std::io::ErrorKind;
    // EXDEV (cross-device link) has no stable ErrorKind on all toolchains,
    // so match the raw errno (18 on Linux/macOS) as well.
    let is_exdev = err.raw_os_error() == Some(18);
    let code = match err.kind() {
        ErrorKind::AlreadyExists => "file.already_exists",
        ErrorKind::NotFound => "file.not_found",
        ErrorKind::PermissionDenied => "file.permission_denied",
        _ if is_exdev => "file.cross_device",
        _ => "file.io_error",
    };
    BifrostError::Config(format!("[{}] {}: {}", code, ctx, err))
}

fn system_time_to_unix(time: std::time::SystemTime) -> Option<u64> {
    time.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs())
}

fn is_probably_binary(sample: &[u8]) -> bool {
    sample.iter().take(BINARY_SNIFF_BYTES).any(|b| *b == 0)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut ctx = Context::new(&SHA256);
    ctx.update(bytes);
    let digest = ctx.finish();
    digest
        .as_ref()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect()
}

/// P1: deterministic offset pagination over a fully-collected, sorted result
/// set. Returns the requested page plus the cursor to pass back for the next
/// page (`None` when the result set is exhausted). A `limit` of 0 is treated
/// as "no pagination" and returns everything from the offset onward.
fn paginate<T>(items: Vec<T>, cursor: Option<u64>, limit: usize) -> (Vec<T>, Option<u64>) {
    let start = cursor.unwrap_or(0) as usize;
    let total = items.len();
    if start >= total {
        return (Vec::new(), None);
    }
    let mut iter = items.into_iter().skip(start);
    if limit == 0 {
        return (iter.collect(), None);
    }
    let page: Vec<T> = iter.by_ref().take(limit).collect();
    let consumed = start + page.len();
    let next = if consumed < total {
        Some(consumed as u64)
    } else {
        None
    };
    (page, next)
}

async fn sha256_file(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)
        .await
        .map_err(|e| io_err(&format!("open {}", path.display()), e))?;
    let mut ctx = Context::new(&SHA256);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f
            .read(&mut buf)
            .await
            .map_err(|e| io_err(&format!("read {}", path.display()), e))?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    let digest = ctx.finish();
    Ok(digest
        .as_ref()
        .iter()
        .map(|b| format!("{:02x}", b))
        .collect())
}

/// Capture the unix file mode of an existing path. Returns `None` when the
/// path does not exist or the metadata cannot be read. On non-unix platforms
/// always returns `None` (mode restoration becomes a no-op there).
#[allow(unused_variables)]
async fn capture_mode(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match fs::metadata(path).await {
            // Mask to permission bits; st_mode also carries file-type
            // bits (S_IFREG etc.) that must not round-trip via chmod.
            Ok(md) => Some(md.permissions().mode() & 0o7777),
            Err(_) => None,
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Restore a previously captured unix file mode. No-op when `mode` is `None`
/// or when the platform is not unix. Errors are intentionally swallowed —
/// a successful write should not be reported as a failure if only chmod fails
/// (the caller can re-stat if it needs to verify).
#[allow(unused_variables)]
async fn apply_mode(path: &Path, mode: Option<u32>) {
    #[cfg(unix)]
    {
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, std::fs::Permissions::from_mode(m)).await;
        }
    }
}

/// Synchronously set the unix mode on a path. Used on the tmp file
/// prior to `rename` so the final inode already carries the desired
/// permission bits, even if a later async `apply_mode` were to fail.
/// No-op on non-unix platforms.
#[allow(unused_variables)]
fn apply_mode_sync(path: &Path, mode: Option<u32>) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        if let Some(m) = mode {
            use std::os::unix::fs::PermissionsExt;
            let res = std::fs::set_permissions(path, std::fs::Permissions::from_mode(m));
            diag_mode(
                "apply_mode_sync",
                path,
                Some(m),
                res.as_ref().err().map(|e| e.to_string()),
            );
            return res;
        }
    }
    Ok(())
}

/// Read back the current unix mode for a path (masked to perm bits).
/// Returns `None` when not unix, the path is missing, or stat fails.
#[allow(unused_variables)]
fn read_mode_sync(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(path) {
            Ok(md) => Some(md.permissions().mode() & 0o7777),
            Err(_) => None,
        }
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Diagnostic sidecar log. Enabled when `BIFROST_FILE_OPS_DEBUG=1`.
/// Writes a single line to `BIFROST_FILE_OPS_DEBUG_LOG` (default
/// `/tmp/bifrost-fileops.log`). Used for post-mortem in CI where we
/// cannot attach a debugger.
fn diag_mode(tag: &str, path: &Path, mode: Option<u32>, err: Option<String>) {
    if std::env::var("BIFROST_FILE_OPS_DEBUG").ok().as_deref() != Some("1") {
        return;
    }
    let log_path = std::env::var("BIFROST_FILE_OPS_DEBUG_LOG")
        .unwrap_or_else(|_| "/tmp/bifrost-fileops.log".to_string());
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let _ = writeln!(
            f,
            "{} tag={} path={} mode={:?} err={:?}",
            now,
            tag,
            path.display(),
            mode.map(|m| format!("0o{:o}", m)),
            err,
        );
    }
}

/// Source-file newline style detected by sampling its first occurrence. Used
/// to keep `file.edit` and `file.apply_patch` from silently converting CRLF
/// files to LF on round-trip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Eol {
    Crlf,
    Lf,
}

impl Eol {
    fn detect(bytes: &[u8]) -> Eol {
        // Scan for the first `\n`; if preceded by `\r` treat the file as CRLF.
        // Files with no newline at all default to LF (platform-agnostic and
        // matches what LLM-generated patches typically emit).
        for (i, b) in bytes.iter().enumerate() {
            if *b == b'\n' {
                if i > 0 && bytes[i - 1] == b'\r' {
                    return Eol::Crlf;
                }
                return Eol::Lf;
            }
        }
        Eol::Lf
    }

    fn newline(self) -> &'static str {
        match self {
            Eol::Crlf => "\r\n",
            Eol::Lf => "\n",
        }
    }
}

/// Rewrite `text` so that every bare LF (not already preceded by CR) becomes
/// `eol.newline()`. This is used when the user-supplied replacement or patch
/// `+` line is in LF form but the source file is CRLF — we normalize to the
/// source style before emitting.
fn normalize_to_eol(text: &str, eol: Eol) -> String {
    // First collapse any CRLF in the input to LF so we have a single
    // canonical form; then re-emit in the target style. This is UTF-8 safe
    // because we only match / insert ASCII bytes (`\r`, `\n`).
    let mut lf_only = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            lf_only.push('\n');
            i += 2;
            continue;
        }
        // Push the next UTF-8 scalar as-is (safe: we started at a char
        // boundary and only skipped ASCII `\r\n`).
        let tail = &text[i..];
        let ch = tail.chars().next().expect("non-empty tail");
        lf_only.push(ch);
        i += ch.len_utf8();
    }
    if eol == Eol::Lf {
        return lf_only;
    }
    // CRLF target: every `\n` becomes `\r\n`.
    let mut out = String::with_capacity(lf_only.len() + 16);
    for ch in lf_only.chars() {
        if ch == '\n' {
            out.push('\r');
        }
        out.push(ch);
    }
    out
}

/// Normalize a symlink-target path for the wire. On Unix this is a passthrough.
/// On Windows, `fs::read_link` can return the NT verbatim form
/// (`\\?\C:\...` or `\\?\UNC\server\share\...`) which leaks an
/// implementation detail. Strip those prefixes so callers receive a clean
/// user-friendly path.
#[allow(unused_mut)]
fn normalize_symlink_target(p: std::path::PathBuf) -> String {
    #[cfg(windows)]
    {
        let s = p.to_string_lossy().to_string();
        if let Some(rest) = s.strip_prefix("\\\\?\\UNC\\") {
            format!("\\\\{}", rest)
        } else if let Some(rest) = s.strip_prefix("\\\\?\\") {
            rest.to_string()
        } else {
            s
        }
    }
    #[cfg(not(windows))]
    {
        p.to_string_lossy().to_string()
    }
}

/// Build an ignore::gitignore::Gitignore matcher by walking up from `root` to
/// the filesystem root, loading every `.gitignore` encountered. This matches
/// what ripgrep / git do when searching below a subdirectory of a repo.
fn build_gitignore_for(root: &std::path::Path) -> Option<ignore::gitignore::Gitignore> {
    let mut builder = ignore::gitignore::GitignoreBuilder::new(root);
    let mut p: Option<&std::path::Path> = Some(root);
    let mut chain: Vec<std::path::PathBuf> = Vec::new();
    while let Some(cur) = p {
        chain.push(cur.to_path_buf());
        p = cur.parent();
    }
    // Load from outermost → root so root-level rules override parents.
    for dir in chain.iter().rev() {
        let gi = dir.join(".gitignore");
        if gi.is_file() {
            let _ = builder.add(&gi);
        }
    }
    builder.build().ok()
}

/// Returns true if the path at `abs` should be skipped under gitignore rules
/// anchored at `root`. `is_dir` lets the matcher apply directory-only rules.
fn is_gitignored(gi: &ignore::gitignore::Gitignore, abs: &std::path::Path, is_dir: bool) -> bool {
    matches!(
        gi.matched_path_or_any_parents(abs, is_dir),
        ignore::Match::Ignore(_)
    )
}

mod patch_ops;
mod read_ops;
mod write_ops;

pub use patch_ops::{
    handle_file_apply_patch, parse_patch, patch_target_paths, PatchEntry, PatchKind,
};
pub use read_ops::{
    handle_file_glob, handle_file_hash, handle_file_list, handle_file_outline, handle_file_read,
    handle_file_read_many, handle_file_search, handle_file_stat,
};
pub use write_ops::{
    handle_file_delete, handle_file_edit, handle_file_mkdir, handle_file_move, handle_file_write,
    EditRange,
};
use write_ops::{precondition_failed, size_too_large, DEFAULT_MAX_WRITE_BYTES};

#[cfg(test)]
mod tests_read;
#[cfg(test)]
mod tests_write;
