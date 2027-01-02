use super::write_ops::sha_mismatch;
use super::*;
use tokio::io::AsyncWriteExt;

/// `Modify`, `Create`, and `Delete` correspond to applicable hunk bodies;
/// the other variants are git-diff extensions that callers must express
/// with dedicated file ops (`file.move`, `file.write`, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PatchKind {
    Modify,
    Create,
    Delete,
    RenameOnly { from: String, to: String },
    CopyOnly { from: String, to: String },
    ModeOnly { path: String },
    Binary { path: String },
}

/// A single file entry extracted from a patch text.
#[derive(Debug, Clone)]
pub struct PatchEntry {
    pub old_path: String,
    pub new_path: String,
    pub body: String,
    pub kind: PatchKind,
}

impl PatchEntry {
    /// Decision-map key: deletes are keyed on old_path, creates and
    /// modifies on new_path.
    pub fn decision_key(&self) -> String {
        if self.new_path == "/dev/null" {
            self.old_path.clone()
        } else {
            self.new_path.clone()
        }
    }
}

/// Best-effort extraction of the target file paths in a patch body, for audit
/// logging. Returns the decision-key path of each entry (new_path for
/// create/modify, old_path for delete). Parse failures yield an empty list so
/// audit logging never blocks the operation itself.
pub fn patch_target_paths(text: &str) -> Vec<String> {
    parse_patch(text)
        .map(|entries| entries.iter().map(PatchEntry::decision_key).collect())
        .unwrap_or_default()
}

fn strip_ab_prefix(s: &str) -> String {
    let s = s.trim();
    s.strip_prefix("a/")
        .or_else(|| s.strip_prefix("b/"))
        .unwrap_or(s)
        .to_string()
}

/// Split a patch text into file-level entries, honouring the plain
/// `--- / +++` unified format *and* the git-extended format
/// (diff --git / rename / copy / index / mode / binary).
pub fn parse_patch(text: &str) -> Result<Vec<PatchEntry>> {
    let mut entries: Vec<PatchEntry> = Vec::new();
    let lines: Vec<&str> = text.split_inclusive('\n').collect();

    // Find section boundaries. A new section begins at either
    // `diff --git ` or — in the no-git-wrapper case — the first
    // `--- ` line.
    let section_starts: Vec<usize> = {
        let mut v = Vec::new();
        let mut seen_diff_git = false;
        for (idx, ln) in lines.iter().enumerate() {
            let s = ln.trim_end_matches(['\n', '\r']);
            if s.starts_with("diff --git ") {
                v.push(idx);
                seen_diff_git = true;
            } else if !seen_diff_git && s.starts_with("--- ") {
                v.push(idx);
            }
        }
        v
    };

    if section_starts.is_empty() {
        return Ok(entries);
    }

    for (k, &start) in section_starts.iter().enumerate() {
        let end = section_starts.get(k + 1).copied().unwrap_or(lines.len());
        let section = &lines[start..end];

        let mut old_path: Option<String> = None;
        let mut new_path: Option<String> = None;
        let mut rename_from: Option<String> = None;
        let mut rename_to: Option<String> = None;
        let mut copy_from: Option<String> = None;
        let mut copy_to: Option<String> = None;
        let mut has_old_mode = false;
        let mut has_new_mode = false;
        let mut new_file_mode = false;
        let mut deleted_file_mode = false;
        let mut is_binary = false;
        let mut diff_git_new: Option<String> = None;

        let mut body_start: Option<usize> = None;

        for (idx, ln) in section.iter().enumerate() {
            let t = ln.trim_end_matches(['\n', '\r']);
            if t.starts_with("@@ ") {
                body_start = Some(idx);
                break;
            }
            if let Some(rest) = t.strip_prefix("diff --git ") {
                if let Some(sep) = rest.rfind(" b/") {
                    let b = &rest[sep + 1..];
                    diff_git_new = Some(strip_ab_prefix(b));
                }
            } else if let Some(p) = t.strip_prefix("--- ") {
                old_path = Some(strip_ab_prefix(p));
            } else if let Some(p) = t.strip_prefix("+++ ") {
                new_path = Some(strip_ab_prefix(p));
            } else if let Some(p) = t.strip_prefix("rename from ") {
                rename_from = Some(p.trim().to_string());
            } else if let Some(p) = t.strip_prefix("rename to ") {
                rename_to = Some(p.trim().to_string());
            } else if let Some(p) = t.strip_prefix("copy from ") {
                copy_from = Some(p.trim().to_string());
            } else if let Some(p) = t.strip_prefix("copy to ") {
                copy_to = Some(p.trim().to_string());
            } else if t.starts_with("old mode ") {
                has_old_mode = true;
            } else if t.starts_with("new mode ") {
                has_new_mode = true;
            } else if t.starts_with("new file mode ") {
                new_file_mode = true;
            } else if t.starts_with("deleted file mode ") {
                deleted_file_mode = true;
            } else if t.starts_with("Binary files ") || t.starts_with("GIT binary patch") {
                is_binary = true;
            }
        }

        let body: String = if let Some(bs) = body_start {
            section[bs..].concat()
        } else {
            String::new()
        };

        let op = old_path.clone();
        let np = new_path.clone();
        let gnew = diff_git_new.clone().unwrap_or_default();

        let kind = if is_binary {
            PatchKind::Binary {
                path: np.clone().unwrap_or_else(|| gnew.clone()),
            }
        } else if let (Some(from), Some(to)) = (rename_from.clone(), rename_to.clone()) {
            PatchKind::RenameOnly { from, to }
        } else if let (Some(from), Some(to)) = (copy_from.clone(), copy_to.clone()) {
            PatchKind::CopyOnly { from, to }
        } else if body_start.is_none() && (has_old_mode || has_new_mode) {
            PatchKind::ModeOnly {
                path: np.clone().or(op.clone()).unwrap_or_else(|| gnew.clone()),
            }
        } else if body_start.is_some() {
            let (ops, nps) = match (op.as_deref(), np.as_deref()) {
                (Some(o), Some(n)) => (o.to_string(), n.to_string()),
                _ => {
                    return Err(BifrostError::Config(
                        "[file.invalid_args] malformed unified diff: missing --- or +++ header"
                            .to_string(),
                    ));
                }
            };
            if ops == "/dev/null" && nps == "/dev/null" {
                return Err(BifrostError::Config(
                    "[file.invalid_args] malformed unified diff: both sides are /dev/null"
                        .to_string(),
                ));
            }
            if ops == "/dev/null" || new_file_mode {
                PatchKind::Create
            } else if nps == "/dev/null" || deleted_file_mode {
                PatchKind::Delete
            } else {
                PatchKind::Modify
            }
        } else {
            continue;
        };

        let final_old = match &kind {
            PatchKind::RenameOnly { from, .. } | PatchKind::CopyOnly { from, .. } => from.clone(),
            PatchKind::ModeOnly { path } => path.clone(),
            PatchKind::Binary { path } => path.clone(),
            _ => op.unwrap_or_default(),
        };
        let final_new = match &kind {
            PatchKind::RenameOnly { to, .. } | PatchKind::CopyOnly { to, .. } => to.clone(),
            PatchKind::ModeOnly { path } => path.clone(),
            PatchKind::Binary { path } => path.clone(),
            _ => np.unwrap_or_default(),
        };

        entries.push(PatchEntry {
            old_path: final_old,
            new_path: final_new,
            body,
            kind,
        });
    }

    Ok(entries)
}

/// form. For each file header (`--- a/FOO` + `+++ b/FOO`) we resolve the
/// target against the provided decisions map (policy pre-checked upstream),
/// verify the context lines match, and apply hunks atomically per-file.
///
/// Any parse or context-mismatch error aborts the whole patch (no partial
/// application). Binary diffs are refused.
pub async fn handle_file_apply_patch(
    decisions: &std::collections::HashMap<String, PolicyDecision>,
    patch_text: &str,
    base_shas: &std::collections::HashMap<String, String>,
) -> Result<Value> {
    // Two-phase commit:
    //   phase 1 — for every file in the patch compute the new bytes and
    //             write them to a sibling `.bifrost-patch.*.tmp`.
    //             Any parse / context-mismatch / size / policy error aborts
    //             the whole patch *before* any target file has been touched.
    //   phase 2 — once all tmp files exist, rename() them into place one by
    //             one. Rename is atomic per-file; we still iterate here, but
    //             every rename now acts on a pre-validated tmp, so the only
    //             way phase 2 fails is an OS-level error (EBUSY/EACCES), in
    //             which case we do a best-effort rollback of renames that
    //             already succeeded.

    let entries = parse_patch(patch_text)?;

    // What phase 2 should do for a staged entry.
    enum StageAction {
        /// rename tmp -> target (Modify/Create write path).
        WriteTmp,
        /// unlink target (delete path).
        Delete,
        /// rename `from` -> `to` (patch RenameOnly).
        Rename {
            from: PathBuf,
            allow_overwrite: bool,
        },
        /// copy already written to tmp; rename tmp -> target (patch CopyOnly).
        Copy,
    }

    struct Staged {
        target: PathBuf,
        tmp: PathBuf,
        #[allow(dead_code)]
        new_path_is_dev_null: bool,
        prior_mode: Option<u32>,
        applied_entry: Value,
        action: StageAction,
    }

    let mut staged: Vec<Staged> = Vec::new();

    // Cleanup helper: remove every staged tmp file on early-return.
    async fn cleanup_tmps(staged: &[Staged]) {
        for s in staged {
            let _ = fs::remove_file(&s.tmp).await;
        }
    }

    for entry in &entries {
        match &entry.kind {
            PatchKind::Binary { path } => {
                // Binary patches carry no text hunk body we can apply; reject.
                cleanup_tmps(&staged).await;
                return Err(BifrostError::Config(format!(
                    "[file.binary_patch_unsupported] binary diff for '{}' is not supported by file.apply_patch",
                    path
                )));
            }
            PatchKind::ModeOnly { path } => {
                // Mode-only changes are a niche git extension; out of scope.
                cleanup_tmps(&staged).await;
                return Err(BifrostError::Config(format!(
                    "[file.unsupported_diff] mode-only change for '{}' is not supported by file.apply_patch",
                    path
                )));
            }
            PatchKind::RenameOnly { from, to } => {
                // Stage a rename: both endpoints already have policy decisions
                // (keyed on `from` and `to`) supplied by the executor.
                let from_dec = match decisions.get(from) {
                    Some(d) => d,
                    None => {
                        cleanup_tmps(&staged).await;
                        return Err(BifrostError::Config(format!(
                            "[file.invalid_args] no policy decision for rename source '{}'",
                            from
                        )));
                    }
                };
                let to_dec = match decisions.get(to) {
                    Some(d) => d,
                    None => {
                        cleanup_tmps(&staged).await;
                        return Err(BifrostError::Config(format!(
                            "[file.invalid_args] no policy decision for rename dest '{}'",
                            to
                        )));
                    }
                };
                let from_path = from_dec.path.as_path().to_path_buf();
                let to_path = to_dec.path.as_path().to_path_buf();
                // Source must exist; dest must not (unless overwrite allowed).
                if fs::symlink_metadata(&from_path).await.is_err() {
                    cleanup_tmps(&staged).await;
                    return Err(io_err(
                        "rename-source",
                        std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            format!("rename source '{}' does not exist", from),
                        ),
                    ));
                }
                if fs::metadata(&to_path).await.is_ok() && !to_dec.allow_overwrite {
                    cleanup_tmps(&staged).await;
                    return Err(precondition_failed(format!(
                        "rename destination '{}' exists and overwrite is disabled",
                        to
                    )));
                }
                let prior_mode = capture_mode(&from_path).await;
                if let Some(expected) = base_shas.get(from) {
                    let bytes = match fs::read(&from_path).await {
                        Ok(b) => b,
                        Err(e) => {
                            cleanup_tmps(&staged).await;
                            return Err(io_err("rename-source-read", e));
                        }
                    };
                    let actual = sha256_hex(&bytes);
                    if !actual.eq_ignore_ascii_case(expected) {
                        cleanup_tmps(&staged).await;
                        return Err(sha_mismatch(format!(
                            "base_sha256 mismatch for '{}': expected {}, actual {}",
                            from, expected, actual
                        )));
                    }
                }
                staged.push(Staged {
                    target: to_path.clone(),
                    tmp: PathBuf::new(),
                    new_path_is_dev_null: false,
                    prior_mode,
                    applied_entry: json!({
                        "from": from_path.to_string_lossy(),
                        "to": to_path.to_string_lossy(),
                        "renamed": true,
                    }),
                    action: StageAction::Rename {
                        from: from_path,
                        allow_overwrite: to_dec.allow_overwrite,
                    },
                });
                continue;
            }
            PatchKind::CopyOnly { from, to } => {
                let from_dec = match decisions.get(from) {
                    Some(d) => d,
                    None => {
                        cleanup_tmps(&staged).await;
                        return Err(BifrostError::Config(format!(
                            "[file.invalid_args] no policy decision for copy source '{}'",
                            from
                        )));
                    }
                };
                let to_dec = match decisions.get(to) {
                    Some(d) => d,
                    None => {
                        cleanup_tmps(&staged).await;
                        return Err(BifrostError::Config(format!(
                            "[file.invalid_args] no policy decision for copy dest '{}'",
                            to
                        )));
                    }
                };
                let from_path = from_dec.path.as_path().to_path_buf();
                let to_path = to_dec.path.as_path().to_path_buf();
                if fs::metadata(&to_path).await.is_ok() && !to_dec.allow_overwrite {
                    cleanup_tmps(&staged).await;
                    return Err(precondition_failed(format!(
                        "copy destination '{}' exists and overwrite is disabled",
                        to
                    )));
                }
                let bytes = match fs::read(&from_path).await {
                    Ok(b) => b,
                    Err(e) => {
                        cleanup_tmps(&staged).await;
                        return Err(io_err("copy-source-read", e));
                    }
                };
                if let Some(expected) = base_shas.get(from) {
                    let actual = sha256_hex(&bytes);
                    if !actual.eq_ignore_ascii_case(expected) {
                        cleanup_tmps(&staged).await;
                        return Err(sha_mismatch(format!(
                            "base_sha256 mismatch for '{}': expected {}, actual {}",
                            from, expected, actual
                        )));
                    }
                }
                let max = if to_dec.max_write_bytes == 0 {
                    DEFAULT_MAX_WRITE_BYTES
                } else {
                    to_dec.max_write_bytes
                };
                if (bytes.len() as u64) > max {
                    cleanup_tmps(&staged).await;
                    return Err(size_too_large(format!(
                        "copied file is {} bytes, max_write_bytes is {}",
                        bytes.len(),
                        max
                    )));
                }
                let prior_mode = capture_mode(&from_path).await;
                let parent = match to_path.parent() {
                    Some(p) => p.to_path_buf(),
                    None => {
                        cleanup_tmps(&staged).await;
                        return Err(BifrostError::Config(
                            "[file.invalid_args] copy dest has no parent".to_string(),
                        ));
                    }
                };
                if let Err(e) = fs::create_dir_all(&parent).await {
                    cleanup_tmps(&staged).await;
                    return Err(io_err("mkdir-parent", e));
                }
                let pid = std::process::id();
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                let tmp = parent.join(format!(
                    ".bifrost-patch.{}.{}.{}.tmp",
                    pid,
                    nanos,
                    staged.len()
                ));
                {
                    let write_res = async {
                        let mut f = fs::File::create(&tmp)
                            .await
                            .map_err(|e| io_err("create-tmp", e))?;
                        f.write_all(&bytes)
                            .await
                            .map_err(|e| io_err("write-tmp", e))?;
                        f.sync_all().await.map_err(|e| io_err("fsync-tmp", e))?;
                        Ok::<_, BifrostError>(())
                    }
                    .await;
                    if let Err(e) = write_res {
                        let _ = fs::remove_file(&tmp).await;
                        cleanup_tmps(&staged).await;
                        return Err(e);
                    }
                }
                staged.push(Staged {
                    target: to_path.clone(),
                    tmp,
                    new_path_is_dev_null: false,
                    prior_mode,
                    applied_entry: json!({
                        "from": from_path.to_string_lossy(),
                        "to": to_path.to_string_lossy(),
                        "bytes_written": bytes.len(),
                        "sha256": sha256_hex(&bytes),
                        "copied": true,
                    }),
                    action: StageAction::Copy,
                });
                continue;
            }
            PatchKind::Modify | PatchKind::Create | PatchKind::Delete => {}
        }

        let _old_path = entry.old_path.clone();
        let new_path = entry.new_path.clone();
        let body = entry.body.as_str();
        let key = entry.decision_key();
        let decision = match decisions.get(&key) {
            Some(d) => d,
            None => {
                cleanup_tmps(&staged).await;
                return Err(BifrostError::Config(format!(
                    "[file.invalid_args] no policy decision for patch target '{}'",
                    key
                )));
            }
        };

        let target = decision.path.as_path().to_path_buf();
        let orig_bytes = match fs::read(&target).await {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => {
                cleanup_tmps(&staged).await;
                return Err(io_err("read", e));
            }
        };
        // P0-1: per-file optimistic lock. If the caller supplied a
        // `base_sha256` for this patch target, verify the on-disk content
        // hashes to the expected value BEFORE staging any change. Unlike the
        // context-line matching below (which can still match after an unrelated
        // edit elsewhere in the file), this guarantees the patch was generated
        // against exactly the bytes currently on disk — closing the silent
        // multi-agent overwrite gap. An empty expected sha means "expected to
        // not exist yet" (creation), mirroring file.write semantics.
        if let Some(expected) = base_shas.get(&key) {
            let actual = if orig_bytes.is_empty() && fs::metadata(&target).await.is_err() {
                String::new()
            } else {
                sha256_hex(&orig_bytes)
            };
            if !actual.eq_ignore_ascii_case(expected) {
                cleanup_tmps(&staged).await;
                return Err(sha_mismatch(format!(
                    "base_sha256 mismatch for '{}': expected {}, actual {}",
                    key,
                    expected,
                    if actual.is_empty() {
                        "<absent>"
                    } else {
                        &actual
                    }
                )));
            }
        }
        let prior_mode = capture_mode(&target).await;
        let eol = Eol::detect(&orig_bytes);
        let orig_text = match String::from_utf8(orig_bytes.clone()) {
            Ok(t) => t,
            Err(_) => {
                cleanup_tmps(&staged).await;
                return Err(BifrostError::Config(
                    "[file.invalid_args] file is not utf-8".to_string(),
                ));
            }
        };
        let orig_lines: Vec<&str> = orig_text.split_inclusive('\n').collect();

        let mut out = String::with_capacity(orig_text.len());
        let mut src_cursor: usize = 0;
        let norm_body = if body.starts_with("@@ ") {
            format!("\n{}", body)
        } else {
            body.to_string()
        };
        let mut hunks = norm_body.split("\n@@ ");
        let _meta = hunks.next();

        let mut hunk_err: Option<BifrostError> = None;
        'hunk_loop: for hunk in hunks {
            let mut hlines = hunk.splitn(2, '\n');
            let header = hlines.next().unwrap_or("");
            let content = hlines.next().unwrap_or("");
            let (old_start, _old_count) = match parse_hunk_range(header, '-') {
                Some(v) => v,
                None => {
                    hunk_err = Some(BifrostError::Config(format!(
                        "[file.invalid_args] bad hunk header: {}",
                        header
                    )));
                    break 'hunk_loop;
                }
            };
            let target_cursor = if old_start == 0 { 0 } else { old_start - 1 };
            while src_cursor < target_cursor && src_cursor < orig_lines.len() {
                out.push_str(orig_lines[src_cursor]);
                src_cursor += 1;
            }
            // Track the most recent emitted op so a `\ No newline at
            // end of file` marker can retroactively strip the trailing
            // newline we (optimistically) appended for the previous `+`
            // or context line.
            #[derive(Copy, Clone)]
            enum LastEmit {
                None,
                Context,
                Plus,
            }
            let mut last_emit = LastEmit::None;
            for line in content.split_inclusive('\n') {
                let body_line = line.strip_suffix('\n').unwrap_or(line);
                if body_line.is_empty() && !line.ends_with('\n') {
                    continue;
                }
                let ch = body_line.chars().next().unwrap_or(' ');
                let tail = &body_line[ch.len_utf8()..];
                match ch {
                    ' ' => {
                        if src_cursor >= orig_lines.len()
                            || orig_lines[src_cursor]
                                .trim_end_matches('\n')
                                .trim_end_matches('\r')
                                != tail
                        {
                            hunk_err = Some(precondition_failed(format!(
                                "context mismatch at line {} in '{}'",
                                src_cursor + 1,
                                key
                            )));
                            break 'hunk_loop;
                        }
                        out.push_str(orig_lines[src_cursor]);
                        src_cursor += 1;
                        last_emit = LastEmit::Context;
                    }
                    '-' => {
                        if src_cursor >= orig_lines.len()
                            || orig_lines[src_cursor]
                                .trim_end_matches('\n')
                                .trim_end_matches('\r')
                                != tail
                        {
                            hunk_err = Some(precondition_failed(format!(
                                "delete-line mismatch at line {} in '{}'",
                                src_cursor + 1,
                                key
                            )));
                            break 'hunk_loop;
                        }
                        src_cursor += 1;
                        // `-` emits nothing to `out`; leave last_emit as-is
                        // so a subsequent `\` marker still refers to the
                        // *original* line (handled implicitly by not touching
                        // out, and by src orig_lines preserving its EOL).
                    }
                    '+' => {
                        out.push_str(tail);
                        out.push_str(eol.newline());
                        last_emit = LastEmit::Plus;
                    }
                    '\\' => {
                        // "\ No newline at end of file" applies to the
                        // immediately preceding hunk line. For `+` and context,
                        // strip the trailing EOL we just wrote to `out`. For
                        // `-`, there is nothing to strip in `out`; we just
                        // remember that the original ended without a newline
                        // (orig_lines already reflects that via split_inclusive).
                        match last_emit {
                            LastEmit::Plus | LastEmit::Context => {
                                let nl = eol.newline();
                                if out.ends_with(nl) {
                                    out.truncate(out.len() - nl.len());
                                }
                            }
                            LastEmit::None => {}
                        }
                        last_emit = LastEmit::None;
                    }
                    _ => {
                        hunk_err = Some(BifrostError::Config(format!(
                            "[file.invalid_args] unknown hunk char '{}' in '{}'",
                            ch, key
                        )));
                        break 'hunk_loop;
                    }
                }
            }
        }
        if let Some(e) = hunk_err {
            cleanup_tmps(&staged).await;
            return Err(e);
        }
        while src_cursor < orig_lines.len() {
            out.push_str(orig_lines[src_cursor]);
            src_cursor += 1;
        }

        let new_bytes = out.into_bytes();
        let max = if decision.max_write_bytes == 0 {
            DEFAULT_MAX_WRITE_BYTES
        } else {
            decision.max_write_bytes
        };
        if (new_bytes.len() as u64) > max {
            cleanup_tmps(&staged).await;
            return Err(size_too_large(format!(
                "patched file is {} bytes, max_write_bytes is {}",
                new_bytes.len(),
                max
            )));
        }

        let new_path_is_dev_null = new_path == "/dev/null";
        // For deletes we don't need a tmp; we still stage an entry so phase 2
        // can carry out the unlink after every other tmp has been produced.
        if new_path_is_dev_null {
            staged.push(Staged {
                target: target.clone(),
                tmp: PathBuf::new(),
                new_path_is_dev_null: true,
                prior_mode,
                action: StageAction::Delete,
                applied_entry: json!({
                    "path": target.to_string_lossy(),
                    "deleted": true,
                }),
            });
            continue;
        }

        let parent = match target.parent() {
            Some(p) => p.to_path_buf(),
            None => {
                cleanup_tmps(&staged).await;
                return Err(BifrostError::Config(
                    "[file.invalid_args] path has no parent".to_string(),
                ));
            }
        };
        if let Err(e) = fs::create_dir_all(&parent).await {
            cleanup_tmps(&staged).await;
            return Err(io_err("mkdir-parent", e));
        }
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = parent.join(format!(
            ".bifrost-patch.{}.{}.{}.tmp",
            pid,
            nanos,
            staged.len()
        ));
        {
            let write_res = async {
                let mut f = fs::File::create(&tmp)
                    .await
                    .map_err(|e| io_err("create-tmp", e))?;
                f.write_all(&new_bytes)
                    .await
                    .map_err(|e| io_err("write-tmp", e))?;
                f.sync_all().await.map_err(|e| io_err("fsync-tmp", e))?;
                Ok::<_, BifrostError>(())
            }
            .await;
            if let Err(e) = write_res {
                cleanup_tmps(&staged).await;
                let _ = fs::remove_file(&tmp).await;
                return Err(e);
            }
        }
        let sha = sha256_hex(&new_bytes);
        let applied_entry = json!({
            "path": target.to_string_lossy(),
            "bytes_written": new_bytes.len(),
            "sha256": sha,
        });
        staged.push(Staged {
            target,
            tmp,
            new_path_is_dev_null: false,
            prior_mode,
            applied_entry,
            action: StageAction::WriteTmp,
        });
    }

    // Phase 2 — commit. `committed` snapshots let us best-effort restore
    // content-bearing targets. `renamed` separately tracks rename moves so
    // rollback can swing the file back to its original location.
    let mut committed: Vec<(PathBuf, Vec<u8>, Option<u32>, bool)> = Vec::new();
    // (current_path, original_path) for renames already performed.
    let mut renamed: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut applied_out: Vec<Value> = Vec::new();

    // Shared rollback: undo renames, then restore/unlink content targets,
    // then drop any not-yet-renamed tmp files.
    async fn rollback(
        committed: &[(PathBuf, Vec<u8>, Option<u32>, bool)],
        renamed: &[(PathBuf, PathBuf)],
        staged: &[Staged],
        done: usize,
    ) {
        for (cur, orig) in renamed.iter().rev() {
            let _ = fs::rename(cur, orig).await;
        }
        for (path, bytes, prior, existed) in committed.iter().rev() {
            if *existed {
                let _ = fs::write(path, bytes).await;
                let _ = apply_mode_sync(path, *prior);
            } else {
                let _ = fs::remove_file(path).await;
            }
        }
        for rest in staged.iter().skip(done) {
            if !rest.tmp.as_os_str().is_empty() {
                let _ = fs::remove_file(&rest.tmp).await;
            }
        }
    }

    for (idx, s) in staged.iter().enumerate() {
        match &s.action {
            StageAction::Delete => {
                if let Err(e) = fs::remove_file(&s.target).await {
                    rollback(&committed, &renamed, &staged, idx).await;
                    return Err(io_err("remove_file", e));
                }
            }
            StageAction::Rename {
                from,
                allow_overwrite,
            } => {
                // Respect overwrite at commit time too (race-narrowing).
                let existed_before = fs::metadata(&s.target).await.is_ok();
                if existed_before && !allow_overwrite {
                    rollback(&committed, &renamed, &staged, idx).await;
                    return Err(precondition_failed(format!(
                        "rename destination '{}' exists and overwrite is disabled",
                        s.target.to_string_lossy()
                    )));
                }
                let snapshot = fs::read(&s.target).await.unwrap_or_default();
                let snapshot_mode = capture_mode(&s.target).await;
                if let Err(e) = fs::rename(from, &s.target).await {
                    rollback(&committed, &renamed, &staged, idx).await;
                    return Err(io_err("rename", e));
                }
                apply_mode(&s.target, s.prior_mode).await;
                // If the dest pre-existed, record its snapshot so rollback can
                // recreate it after swinging the rename back.
                if existed_before {
                    committed.push((s.target.clone(), snapshot, snapshot_mode, true));
                }
                renamed.push((s.target.clone(), from.clone()));
            }
            StageAction::WriteTmp | StageAction::Copy => {
                let existed_before = fs::metadata(&s.target).await.is_ok();
                let snapshot = fs::read(&s.target).await.unwrap_or_default();
                let snapshot_mode = capture_mode(&s.target).await;
                if let Err(e) = fs::rename(&s.tmp, &s.target).await {
                    rollback(&committed, &renamed, &staged, idx).await;
                    return Err(io_err("rename-tmp", e));
                }
                apply_mode(&s.target, s.prior_mode).await;
                committed.push((s.target.clone(), snapshot, snapshot_mode, existed_before));
            }
        }
        applied_out.push(s.applied_entry.clone());
    }

    Ok(json!({ "files": applied_out }))
}

fn parse_hunk_range(header: &str, sign: char) -> Option<(usize, usize)> {
    // header example (after "@@ " prefix has been stripped): "-5,7 +5,8 @@"
    // or "-5 +5,8 @@", or the very first hunk which still starts with "@@" if
    // splitn didn't strip it. Handle both.
    let header = header.trim_start_matches('@').trim_start();
    for tok in header.split_whitespace() {
        if tok.starts_with(sign) {
            let tok = &tok[1..];
            let mut it = tok.split(',');
            let start: usize = it.next()?.parse().ok()?;
            let count: usize = match it.next() {
                Some(c) => c.parse().ok()?,
                None => 1,
            };
            return Some((start, count));
        }
    }
    None
}
