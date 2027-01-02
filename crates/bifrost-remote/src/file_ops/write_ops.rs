use super::*;

use tokio::io::AsyncWriteExt;

pub(super) const DEFAULT_MAX_WRITE_BYTES: u64 = 2 * 1024 * 1024;

fn b64_decode(s: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(s.as_bytes())
        .map_err(|e| BifrostError::Config(format!("[file.invalid_args] invalid base64: {}", e)))
}

pub(super) async fn read_sha256(path: &Path) -> Result<Option<String>> {
    match fs::metadata(path).await {
        Ok(_) => Ok(Some(sha256_file(path).await?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err("stat-for-sha", e)),
    }
}

pub(super) fn precondition_failed(msg: impl Into<String>) -> BifrostError {
    BifrostError::Config(format!("[file.precondition_failed] {}", msg.into()))
}

pub(super) fn sha_mismatch(msg: impl Into<String>) -> BifrostError {
    BifrostError::Config(format!("[file.sha_mismatch] {}", msg.into()))
}

pub(super) fn size_too_large(msg: impl Into<String>) -> BifrostError {
    BifrostError::Config(format!("[file.size_too_large] {}", msg.into()))
}

/// Write `content` atomically to `decision.path`. Honors `base_sha256`
/// optimistic locking and the policy's `max_write_bytes` / `allow_overwrite`.
pub async fn handle_file_write(
    decision: &PolicyDecision,
    content_b64: &str,
    base_sha256: Option<&str>,
    allow_overwrite_override: Option<bool>,
    create_parents: bool,
) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Write);
    let path = decision.path.as_path();

    let bytes = b64_decode(content_b64)?;
    let max = if decision.max_write_bytes == 0 {
        DEFAULT_MAX_WRITE_BYTES
    } else {
        decision.max_write_bytes
    };
    if (bytes.len() as u64) > max {
        return Err(size_too_large(format!(
            "content is {} bytes, max_write_bytes is {}",
            bytes.len(),
            max
        )));
    }

    // Existence + overwrite + sha precondition check.
    let existing_sha = read_sha256(path).await?;
    let allow_overwrite = allow_overwrite_override.unwrap_or(decision.allow_overwrite);
    match (&existing_sha, base_sha256) {
        (Some(_), _) if !allow_overwrite => {
            return Err(precondition_failed(
                "target exists and overwrite is disabled",
            ));
        }
        (Some(actual), Some(expected)) if actual != expected => {
            return Err(sha_mismatch(format!(
                "expected {}, actual {}",
                expected, actual
            )));
        }
        (None, Some(expected)) if !expected.is_empty() => {
            return Err(precondition_failed(
                "target does not exist but base_sha256 was supplied",
            ));
        }
        _ => {}
    }

    // Atomic write via tmpfile + rename in the same directory.
    let parent = path.parent().ok_or_else(|| {
        BifrostError::Config("[file.invalid_args] path has no parent".to_string())
    })?;
    // P0-6: create intermediate directories when the caller requested it.
    if create_parents {
        fs::create_dir_all(parent)
            .await
            .map_err(|e| io_err("mkdir-parents", e))?;
    }
    // Capture existing mode (if any) so we can restore it after rename —
    // otherwise an 0755 executable would silently become 0644 on overwrite.
    let prior_mode = capture_mode(path).await;
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".bifrost-write.{}.{}.tmp", pid, nanos));
    {
        let mut f = fs::File::create(&tmp)
            .await
            .map_err(|e| io_err("create-tmp", e))?;
        f.write_all(&bytes)
            .await
            .map_err(|e| io_err("write-tmp", e))?;
        f.sync_all().await.map_err(|e| io_err("fsync-tmp", e))?;
    }
    // Pre-apply prior mode on tmp so the rename-target inode already
    // carries the correct perms. Pre-rename chmod is best-effort:
    // if it fails (e.g. EPERM on some filesystems), we still try post-rename.
    let pre_rename_err = apply_mode_sync(&tmp, prior_mode).err();
    diag_mode(
        "pre-rename",
        &tmp,
        prior_mode,
        pre_rename_err.as_ref().map(|e| e.to_string()),
    );
    diag_mode("pre-rename-readback", &tmp, read_mode_sync(&tmp), None);
    fs::rename(&tmp, path)
        .await
        .map_err(|e| io_err("rename-tmp", e))?;
    diag_mode("post-rename-readback", path, read_mode_sync(path), None);
    // Post-rename chmod: authoritative guarantee that the final inode
    // carries `prior_mode`. Uses sync std::fs to avoid tokio scheduling
    // races on Linux runners where the tmp-side chmod has been observed
    // to be lost through rename on some filesystems.
    if let Err(e) = apply_mode_sync(path, prior_mode) {
        diag_mode(
            "post-rename-chmod-fail",
            path,
            prior_mode,
            Some(e.to_string()),
        );
        // Don't fail the whole write on chmod error — the bytes landed
        // atomically. Caller can re-stat if perms matter.
    }
    diag_mode("final-readback", path, read_mode_sync(path), None);

    let new_sha = sha256_hex(&bytes);
    Ok(json!({
        "path": path.to_string_lossy(),
        "bytes_written": bytes.len(),
        "sha256": new_sha,
        "previous_sha256": existing_sha,
    }))
}

/// A single edit item. Two mutually-exclusive shapes are supported on the
/// same wire array:
///   * line-range: `{start_line, end_line, replacement}` (1-based inclusive)
///   * anchored:   `{old_string, new_string, expected_count?}` (content-based)
///
/// An item is treated as anchored iff `old_string` is present.
#[derive(Debug, Default, serde::Deserialize)]
pub struct EditRange {
    #[serde(default)]
    pub start_line: u32,
    #[serde(default)]
    pub end_line: u32,
    #[serde(default)]
    pub replacement: String,
    /// Anchored mode: literal substring to locate (no regex).
    #[serde(default)]
    pub old_string: Option<String>,
    /// Anchored mode: replacement text (EOL-normalized to the source file).
    #[serde(default)]
    pub new_string: Option<String>,
    /// Anchored mode: exact number of occurrences expected (default 1).
    #[serde(default)]
    pub expected_count: Option<u32>,
}

impl EditRange {
    fn is_anchored(&self) -> bool {
        self.old_string.is_some()
    }
}

pub async fn handle_file_edit(
    decision: &PolicyDecision,
    base_sha256: Option<&str>,
    edits: &[EditRange],
) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Edit);
    let path = decision.path.as_path();

    if edits.is_empty() {
        return Err(BifrostError::Config(
            "[file.invalid_args] edits must not be empty".to_string(),
        ));
    }

    // v1: anchored and line-range items may not be mixed in one call.
    let any_anchored = edits.iter().any(EditRange::is_anchored);
    let all_anchored = edits.iter().all(EditRange::is_anchored);
    if any_anchored && !all_anchored {
        return Err(BifrostError::Config(
            "[file.invalid_args] cannot mix anchored {old_string,...} and \
             line-range {start_line,...} edits in a single call"
                .to_string(),
        ));
    }

    let orig_bytes = fs::read(path).await.map_err(|e| io_err("read", e))?;
    let orig_sha = sha256_hex(&orig_bytes);
    if let Some(expected) = base_sha256 {
        if expected != orig_sha {
            return Err(sha_mismatch(format!(
                "expected {}, actual {}",
                expected, orig_sha
            )));
        }
    }
    let eol = Eol::detect(&orig_bytes);
    let original = String::from_utf8(orig_bytes)
        .map_err(|_| BifrostError::Config("[file.invalid_args] file is not utf-8".to_string()))?;

    // ---- Anchored (content-based) path ------------------------------------
    if all_anchored {
        // Each item replaces exactly `expected_count` (default 1) literal
        // occurrences of `old_string` with `new_string`, EOL-normalized to
        // the source file. Items are applied in order over a single buffer.
        let mut content = original;
        let mut applied_total: u64 = 0;
        for e in edits {
            let old = e
                .old_string
                .as_deref()
                .expect("is_anchored guarantees old_string is Some");
            if old.is_empty() {
                return Err(BifrostError::Config(
                    "[file.invalid_args] old_string must not be empty".to_string(),
                ));
            }
            let new_raw = e.new_string.as_deref().unwrap_or("");
            // Normalize both anchor and replacement to the file's EOL so a
            // CRLF file matches an LF-typed old_string and vice versa.
            let old_norm = normalize_to_eol(old, eol);
            let new_norm = normalize_to_eol(new_raw, eol);
            let expected = e.expected_count.unwrap_or(1);

            let found = content.matches(old_norm.as_str()).count() as u32;
            if found == 0 {
                return Err(BifrostError::Config(format!(
                    "[file.anchor_not_found] old_string not found in '{}'",
                    path.to_string_lossy()
                )));
            }
            if found != expected {
                return Err(BifrostError::Config(format!(
                    "[file.anchor_not_unique] old_string found {} time(s) in '{}', \
                     expected {} (set expected_count to override)",
                    found,
                    path.to_string_lossy(),
                    expected
                )));
            }
            content = content.replace(old_norm.as_str(), new_norm.as_str());
            applied_total += found as u64;
        }

        let new_bytes = content.into_bytes();
        let max = if decision.max_write_bytes == 0 {
            DEFAULT_MAX_WRITE_BYTES
        } else {
            decision.max_write_bytes
        };
        if (new_bytes.len() as u64) > max {
            return Err(size_too_large(format!(
                "result is {} bytes, max_write_bytes is {}",
                new_bytes.len(),
                max
            )));
        }
        let new_sha = atomic_rewrite(path, &new_bytes).await?;
        return Ok(json!({
            "path": path.to_string_lossy(),
            "bytes_written": new_bytes.len(),
            "sha256": new_sha,
            "previous_sha256": orig_sha,
            "applied_edits": edits.len(),
            "applied_occurrences": applied_total,
        }));
    }

    // ---- Line-range path (unchanged behavior) -----------------------------
    let lines: Vec<&str> = original.split_inclusive('\n').collect();

    // Validate ranges: 1-based, non-overlapping, ascending.
    let mut sorted: Vec<&EditRange> = edits.iter().collect();
    sorted.sort_by_key(|e| e.start_line);
    let mut last_end = 0u32;
    for e in &sorted {
        if e.start_line == 0 || e.start_line > e.end_line {
            return Err(BifrostError::Config(format!(
                "[file.invalid_args] invalid range: {}..{}",
                e.start_line, e.end_line
            )));
        }
        if (e.end_line as usize) > lines.len() {
            return Err(BifrostError::Config(format!(
                "[file.invalid_args] end_line {} exceeds file length {}",
                e.end_line,
                lines.len()
            )));
        }
        if e.start_line <= last_end {
            return Err(BifrostError::Config(
                "[file.invalid_args] edit ranges must not overlap".to_string(),
            ));
        }
        last_end = e.end_line;
    }

    // Build output.
    let mut out = String::with_capacity(original.len());
    let mut cursor: u32 = 1; // next line (1-based) to emit
    for e in &sorted {
        while cursor < e.start_line {
            out.push_str(lines[(cursor - 1) as usize]);
            cursor += 1;
        }
        // P0-2: always normalize replacement to the source file's EOL
        // (both LF and CRLF) — previously we only normalized when the
        // file was CRLF, which silently allowed CRLF bytes to leak
        // into LF files and produce mixed endings.
        let rep_norm = normalize_to_eol(&e.replacement, eol);
        let rep_ref: &str = rep_norm.as_str();
        out.push_str(rep_ref);
        // We need to restore a separator EOL in two cases:
        //   (a) hunk is not the last chunk in the file: always needs a
        //       newline so the next line starts fresh.
        //   (b) hunk *is* the last chunk but the original file ended
        //       with a newline — preserve that terminator.
        let is_last_chunk = (e.end_line as usize) == lines.len();
        let original_ended_with_newline = lines.last().map(|l| l.ends_with('\n')).unwrap_or(false);
        let needs_eol = !rep_ref.is_empty()
            && !rep_ref.ends_with('\n')
            && (!is_last_chunk || original_ended_with_newline);
        if needs_eol {
            out.push_str(eol.newline());
        }
        cursor = e.end_line + 1;
    }
    while (cursor as usize) <= lines.len() {
        out.push_str(lines[(cursor - 1) as usize]);
        cursor += 1;
    }

    let new_bytes = out.into_bytes();
    let max = if decision.max_write_bytes == 0 {
        DEFAULT_MAX_WRITE_BYTES
    } else {
        decision.max_write_bytes
    };
    if (new_bytes.len() as u64) > max {
        return Err(size_too_large(format!(
            "result is {} bytes, max_write_bytes is {}",
            new_bytes.len(),
            max
        )));
    }

    // Atomic rewrite (shared with the anchored path above).
    let new_sha = atomic_rewrite(path, &new_bytes).await?;
    Ok(json!({
        "path": path.to_string_lossy(),
        "bytes_written": new_bytes.len(),
        "sha256": new_sha,
        "previous_sha256": orig_sha,
        "applied_edits": edits.len(),
    }))
}

/// Atomically rewrite `path` with `bytes` via tmp+rename, preserving the
/// file's prior unix mode. Returns the sha256 of the written bytes.
pub(super) async fn atomic_rewrite(path: &Path, bytes: &[u8]) -> Result<String> {
    let parent = path.parent().ok_or_else(|| {
        BifrostError::Config("[file.invalid_args] path has no parent".to_string())
    })?;
    let prior_mode = capture_mode(path).await;
    let pid = std::process::id();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(".bifrost-edit.{}.{}.tmp", pid, nanos));
    {
        let mut f = fs::File::create(&tmp)
            .await
            .map_err(|e| io_err("create-tmp", e))?;
        f.write_all(bytes)
            .await
            .map_err(|e| io_err("write-tmp", e))?;
        f.sync_all().await.map_err(|e| io_err("fsync-tmp", e))?;
    }
    let _ = apply_mode_sync(&tmp, prior_mode);
    fs::rename(&tmp, path)
        .await
        .map_err(|e| io_err("rename-tmp", e))?;
    apply_mode(path, prior_mode).await;
    Ok(sha256_hex(bytes))
}

pub async fn handle_file_mkdir(decision: &PolicyDecision, parents: bool) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Mkdir);
    let path = decision.path.as_path();
    let res = if parents {
        fs::create_dir_all(path).await
    } else {
        fs::create_dir(path).await
    };
    res.map_err(|e| io_err_structured("mkdir", e))?;
    Ok(json!({
        "path": path.to_string_lossy(),
        "created": true,
        "parents": parents,
    }))
}

pub async fn handle_file_move(
    decision: &PolicyDecision,
    to_decision: &PolicyDecision,
    base_sha256: Option<&str>,
    allow_overwrite_override: Option<bool>,
) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Move);
    debug_assert_eq!(to_decision.op, FileOp::Move);
    let from = decision.path.as_path();
    let to = to_decision.path.as_path();
    let allow_overwrite = allow_overwrite_override.unwrap_or(to_decision.allow_overwrite);

    if from == to {
        return Err(precondition_failed(
            "source and destination are the same path",
        ));
    }

    let from_meta = fs::symlink_metadata(from)
        .await
        .map_err(|e| io_err_structured("move-source-stat", e))?;

    // Optimistic lock: if the caller supplied `base_sha256`, verify the
    // source file hashes match before renaming. This prevents a losing
    // writer in a two-agent race from clobbering an already-moved target.
    // Directories do not have a sha and are rejected with sha_mismatch
    // so callers get a stable error code.
    let source_sha256 = if let Some(expected) = base_sha256 {
        if !from_meta.file_type().is_file() {
            return Err(BifrostError::Config(
                "[file.sha_mismatch] base_sha256 is only valid for regular files".to_string(),
            ));
        }
        let actual = sha256_file(from).await?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(BifrostError::Config(format!(
                "[file.sha_mismatch] source file sha mismatch: expected {}, actual {}",
                expected, actual
            )));
        }
        Some(actual)
    } else if from_meta.file_type().is_file() {
        Some(sha256_file(from).await?)
    } else {
        None
    };

    let dest_existed_before = fs::symlink_metadata(to).await.is_ok();
    if dest_existed_before && !allow_overwrite {
        return Err(precondition_failed(
            "destination exists and overwrite is disabled",
        ));
    }

    if dest_existed_before {
        fs::rename(from, to)
            .await
            .map_err(|e| io_err_structured("rename", e))?;
    } else {
        // Avoid the classic check-then-rename overwrite race when the
        // destination did not exist at validation time. Hard-linking a regular
        // file to the destination is an atomic create-if-absent primitive on the
        // supported Unix-like targets; if another writer wins the race, we fail
        // with a structured precondition error and leave the source untouched.
        if from_meta.file_type().is_file() {
            match fs::hard_link(from, to).await {
                Ok(()) => {
                    if let Err(e) = fs::remove_file(from).await {
                        let _ = fs::remove_file(to).await;
                        return Err(io_err_structured("remove-moved-source", e));
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(precondition_failed(
                        "destination appeared during move and overwrite is disabled",
                    ));
                }
                Err(e) if e.raw_os_error() == Some(18) => {
                    // Cross-device hard links are impossible. Fall back to
                    // rename only when overwrite is explicitly allowed; otherwise
                    // failing closed preserves no-overwrite semantics.
                    if !allow_overwrite {
                        return Err(precondition_failed(
                            "destination create-if-absent is not supported across devices",
                        ));
                    }
                    fs::rename(from, to)
                        .await
                        .map_err(|e| io_err_structured("rename", e))?;
                }
                Err(e) => return Err(io_err_structured("link-move", e)),
            }
        } else {
            // Directories cannot use hard-link based no-overwrite semantics.
            // The pre-rename check above still rejects an existing target; if a
            // concurrent creator wins, platform rename should fail for common
            // directory cases and we surface that structured error.
            fs::rename(from, to)
                .await
                .map_err(|e| io_err_structured("rename", e))?;
        }
    }

    Ok(json!({
        "from": from.to_string_lossy(),
        "to": to.to_string_lossy(),
        "overwritten": dest_existed_before,
        "source_sha256": source_sha256,
    }))
}

pub async fn handle_file_delete(
    decision: &PolicyDecision,
    recursive: bool,
    if_match_sha256: Option<&str>,
) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Delete);
    let path = decision.path.as_path();
    let meta = fs::symlink_metadata(path)
        .await
        .map_err(|e| io_err("stat", e))?;
    let ft = meta.file_type();

    // Optimistic lock (files only): verify content hash before deleting.
    // Directories are silently skipped — their content is multi-file and
    // a single sha has no meaning; callers should rely on recursive +
    // allow_recursive_delete for dir protection instead.
    if let Some(expected) = if_match_sha256 {
        if ft.is_file() {
            let actual = sha256_file(path).await?;
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(BifrostError::Config(format!(
                    "[file.sha_mismatch] target file sha mismatch: expected {}, actual {}",
                    expected, actual
                )));
            }
        }
    }

    if ft.is_dir() {
        if recursive {
            if !decision.allow_recursive_delete {
                return Err(BifrostError::Config(
                    "[file.permission_denied] recursive delete is disabled by policy".to_string(),
                ));
            }
            fs::remove_dir_all(path)
                .await
                .map_err(|e| io_err("remove_dir_all", e))?;
        } else {
            fs::remove_dir(path)
                .await
                .map_err(|e| io_err("remove_dir", e))?;
        }
    } else {
        fs::remove_file(path)
            .await
            .map_err(|e| io_err("remove_file", e))?;
    }
    Ok(json!({
        "path": path.to_string_lossy(),
        "deleted": true,
        "recursive": recursive,
    }))
}
