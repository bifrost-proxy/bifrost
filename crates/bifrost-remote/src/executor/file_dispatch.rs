use super::*;

impl RemoteInvokeExecutor {
    /// (sha256 prefix), `op`, `duration_ms`, and — when the inner handler
    /// returns JSON with `bytes_written` / `sha256` fields — those too.
    ///
    /// On error, logs the file error code extracted from the `[file.xxx]`
    /// prefix (falls back to `"file.internal"`).
    pub(super) async fn execute_file_op(&self, command: &RemoteCommand) -> Result<String> {
        let started = Instant::now();

        // Best-effort extraction of grant_id / path / method *before* dispatch,
        // so we can log even when the inner fn returns early with an error.
        let method = command.command.clone();
        let (path_for_hash, grant_for_log) = {
            #[derive(serde::Deserialize, Default)]
            #[serde(default)]
            struct Peek {
                path: Option<String>,
                grant_id: Option<String>,
            }
            let peek: Peek = command
                .args_json
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok())
                .unwrap_or_default();
            let p = peek.path.unwrap_or_default();
            let g = command
                .grant_id
                .clone()
                .or(peek.grant_id)
                .unwrap_or_default();
            (p, g)
        };
        let path_hash = audit_path_hash(&path_for_hash);

        let outcome = Box::pin(self.execute_file_op_inner(command)).await;
        let duration_ms = started.elapsed().as_millis() as u64;

        match &outcome {
            Ok(json) => {
                // Try to surface bytes_written / sha256 from the handler's JSON.
                let (bytes, sha) = extract_audit_fields(json);
                info!(
                    target = "audit.file",
                    grant_id = %grant_for_log,
                    method = %method,
                    path_hash = %path_hash,
                    duration_ms,
                    result = "ok",
                    bytes = bytes.unwrap_or(0),
                    sha256 = sha.as_deref().unwrap_or(""),
                    "file op succeeded"
                );
            }
            Err(err) => {
                let code = extract_file_error_code(&err.to_string());
                warn!(
                    target = "audit.file",
                    grant_id = %grant_for_log,
                    method = %method,
                    path_hash = %path_hash,
                    duration_ms,
                    result = "err",
                    error_code = %code,
                    "file op failed"
                );
            }
        }

        outcome
    }

    pub(super) async fn execute_file_op_inner(&self, command: &RemoteCommand) -> Result<String> {
        use bifrost_core::file_access::FileOp;
        use std::path::Path;

        // The specific file operation is carried in command.command (e.g. "file.read")
        let file_op_name = command.command.as_str();
        let op = match file_op_name {
            "file.read" => FileOp::Read,
            "file.read_many" => FileOp::ReadMany,
            "file.list" => FileOp::List,
            "file.stat" => FileOp::Stat,
            "file.glob" => FileOp::Glob,
            "file.search" => FileOp::Search,
            "file.hash" => FileOp::Hash,
            "file.outline" => FileOp::Outline,
            "file.write" => FileOp::Write,
            "file.edit" => FileOp::Edit,
            "file.mkdir" => FileOp::Mkdir,
            "file.move" => FileOp::Move,
            "file.delete" => FileOp::Delete,
            "file.apply_patch" => FileOp::ApplyPatch,
            "file.upload_begin" | "file.upload_chunk" | "file.upload_commit"
            | "file.upload_abort" | "file.upload_status" | "file.upload_small" => FileOp::Upload,
            "file.download_begin" | "file.download_chunk" => FileOp::Download,
            _ => {
                return Err(BifrostError::Config(format!(
                    "unknown file operation: '{}'",
                    file_op_name
                )))
            }
        };

        // Enforce grant-level file_access: if the grant only allows read,
        // reject any write operation before we even load the file policy.
        if op.is_write()
            && !matches!(
                command.file_access,
                crate::types::FileAccessScope::ReadWrite
            )
        {
            return Err(BifrostError::Config(format!(
                "[file.permission_denied] grant file_access={:?} does not allow write operation '{}'",
                command.file_access, file_op_name
            )));
        }

        #[derive(serde::Deserialize, Default)]
        #[serde(default)]
        struct FileParams {
            path: Option<String>,
            #[serde(default)]
            paths: Option<Vec<String>>,
            max_bytes: Option<u64>,
            allow_binary: Option<bool>,
            depth: Option<u32>,
            pattern: Option<String>,
            max_matches: Option<usize>,
            max_scan_bytes: Option<u64>,
            algo: Option<String>,
            grant_id: Option<String>,
            cwd: Option<String>,
            content_b64: Option<String>,
            base_sha256: Option<String>,
            #[serde(default)]
            if_match_sha256: Option<String>,
            allow_overwrite: Option<bool>,
            edits: Option<Vec<crate::file_ops::EditRange>>,
            to_path: Option<String>,
            recursive: Option<bool>,
            parents: Option<bool>,
            create_parents: Option<bool>,
            patch_text: Option<String>,
            #[serde(default)]
            base_shas: Option<std::collections::HashMap<String, String>>,
            exclude_patterns: Option<Vec<String>>,
            context_before: Option<u32>,
            context_after: Option<u32>,
            offset: Option<u32>,
            limit: Option<u32>,
            case_insensitive: Option<bool>,
            glob: Option<String>,
            respect_gitignore: Option<bool>,
            #[serde(default)]
            cursor: Option<u64>,
            // P1-3: multi-pattern OR + literal + word-boundary search.
            #[serde(default)]
            patterns: Option<Vec<String>>,
            #[serde(default)]
            fixed_strings: Option<bool>,
            #[serde(default)]
            word: Option<bool>,
            // P1-1: symmetric context window joined into a `snippet`.
            #[serde(default)]
            around: Option<u32>,
            // P1-4: symbol-outline cap.
            #[serde(default)]
            max_symbols: Option<usize>,
            // Phase 4: chunked large-file transfer params.
            #[serde(default)]
            transfer_id: Option<String>,
            #[serde(default)]
            total_size: Option<u64>,
            #[serde(default)]
            total_sha256: Option<String>,
            #[serde(default)]
            chunk_size: Option<u64>,
            #[serde(default)]
            chunk_b64: Option<String>,
            #[serde(default)]
            chunk_sha256: Option<String>,
            #[serde(default)]
            length: Option<u64>,
            // Byte offset into a chunked transfer. Distinct from the u32
            // line-`offset` used by file.read/file.search so it can address
            // files larger than u32::MAX bytes.
            #[serde(default)]
            chunk_offset: Option<u64>,
            // Phase 4.1: throughput/packet-size optimizations.
            // Per-chunk wire encoding tag ("none" | "zstd") for adaptive
            // compression; sha256 is always over the raw (decoded) bytes.
            #[serde(default)]
            chunk_encoding: Option<String>,
            // Encodings the caller can decode (upload) / wants applied
            // (download). Negotiated at begin; e.g. ["zstd"].
            #[serde(default)]
            accept_encodings: Option<Vec<String>>,
        }

        let params: FileParams = match command.args_json.as_deref() {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str(raw).map_err(|e| {
                BifrostError::Config(format!("[file.invalid_args] bad args_json: {}", e))
            })?,
            _ => FileParams::default(),
        };

        let cwd_str = params
            .cwd
            .clone()
            .or_else(|| command.cwd.clone())
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_else(|_| "/".to_string())
            });
        let cwd = Path::new(&cwd_str);

        let grant_id = command
            .grant_id
            .clone()
            .or(params.grant_id.clone())
            .unwrap_or_default();
        let store = crate::file_policy_store::FileAccessPolicyStore::load_default();
        let policy = store.resolve(
            &grant_id,
            command.caller_fingerprint.as_deref(),
            command.ssh_fingerprint.as_deref(),
            cwd,
        );

        // file.read_many has two policy layers:
        //   1. request-level capability: the policy must explicitly allow ReadMany;
        //   2. per-file content access: each path must still be individually readable.
        // Per-file denials are returned inline so one denied/missing file does not
        // abort the whole batch after the request-level capability has passed.
        if file_op_name == "file.read_many" {
            let paths = params.paths.clone().unwrap_or_default();
            if paths.is_empty() {
                return Err(BifrostError::Config(
                    "[file.invalid_args] 'paths' must contain at least one entry for file.read_many"
                        .to_string(),
                ));
            }
            if !policy.ops.contains(&FileOp::ReadMany) {
                warn!(
                    grant_id = %grant_id,
                    op = %file_op_name,
                    code = "file.op_not_permitted",
                    caller_fp = command.caller_fingerprint.as_deref().unwrap_or(""),
                    "file access denied by policy (read_many request)"
                );
                return Err(BifrostError::Config(
                    "[file.op_not_permitted] requested op read_many is not permitted by the active policy"
                        .to_string(),
                ));
            }

            let mut decisions: Vec<(
                String,
                std::result::Result<bifrost_core::file_access::PolicyDecision, String>,
            )> = Vec::with_capacity(paths.len());
            for p in &paths {
                match policy.check(Path::new(p), cwd, FileOp::Read) {
                    Ok(d) => decisions.push((p.clone(), Ok(d))),
                    Err(e) => {
                        // Policy denial for one file must not abort the batch.
                        warn!(
                            grant_id = %grant_id,
                            op = %file_op_name,
                            requested_path = %p,
                            code = e.code(),
                            detail = %e,
                            caller_fp = command.caller_fingerprint.as_deref().unwrap_or(""),
                            "file access denied by policy (read_many item)"
                        );
                        decisions.push((p.clone(), Err(format!("[{}] {}", e.code(), e))));
                    }
                }
            }
            let value = crate::file_ops::handle_file_read_many(
                decisions,
                params.max_bytes,
                params.allow_binary.unwrap_or(false),
            )
            .await?;
            return serde_json::to_string(&value)
                .map_err(|e| BifrostError::Config(format!("serialize file op result: {}", e)));
        }

        // Phase 4: chunked large-file transfer. These ops manage an
        // in-memory session; `begin` runs policy.check on the target path,
        // subsequent ops resolve the pre-validated canonical path from the
        // session id. Handled here (before the single-path pipeline) because
        // chunk/commit/abort/status carry a transfer_id rather than a path.
        if matches!(op, FileOp::Upload | FileOp::Download)
            && file_op_name != "file.upload_begin"
            && file_op_name != "file.upload_small"
            && file_op_name != "file.download_begin"
        {
            let value = crate::file_transfer::handle_transfer_session_op(
                file_op_name,
                crate::file_transfer::TransferOpParams {
                    transfer_id: params.transfer_id.clone(),
                    offset: params
                        .chunk_offset
                        .or_else(|| params.offset.map(|v| v as u64)),
                    length: params.length,
                    chunk_b64: params.chunk_b64.clone(),
                    chunk_sha256: params.chunk_sha256.clone(),
                    chunk_encoding: params.chunk_encoding.clone(),
                    total_sha256: params.total_sha256.clone(),
                },
            )
            .await?;
            return serde_json::to_string(&value)
                .map_err(|e| BifrostError::Config(format!("serialize file op result: {}", e)));
        }

        let default_path = ".".to_string();
        let requested_path = match file_op_name {
            "file.glob" | "file.search" | "file.list" | "file.apply_patch" => {
                params.path.clone().unwrap_or(default_path)
            }
            _ => params.path.clone().ok_or_else(|| {
                BifrostError::Config("[file.invalid_args] 'path' is required".to_string())
            })?,
        };

        let decision = policy
            .check(Path::new(&requested_path), cwd, op)
            .map_err(|e| {
                // P1 audit: log policy denials (matched deny rule / out-of-scope
                // / readonly) so blocked access attempts are forensically
                // traceable. `e` Display carries the matched pattern for
                // DenyPattern, the offending path for OutOfScope, etc.
                warn!(
                    grant_id = %grant_id,
                    op = %file_op_name,
                    requested_path = %requested_path,
                    code = e.code(),
                    detail = %e,
                    caller_fp = command.caller_fingerprint.as_deref().unwrap_or(""),
                    "file access denied by policy"
                );
                BifrostError::Config(format!("[{}] {}", e.code(), e))
            })?;

        // P1 audit: record write-class operations with the *canonical* resolved
        // path (post symlink/`..` resolution) so the audit trail reflects the
        // real on-disk target, not the caller-supplied alias. apply_patch also
        // logs the full set of target files parsed from the patch body.
        if op.is_write() {
            let canonical = decision.path.as_path().to_string_lossy();
            if file_op_name == "file.apply_patch" {
                let files: Vec<String> = params
                    .patch_text
                    .as_deref()
                    .map(crate::file_ops::patch_target_paths)
                    .unwrap_or_default();
                info!(
                    grant_id = %grant_id,
                    op = %file_op_name,
                    requested_path = %requested_path,
                    canonical_path = %canonical,
                    patch_files = ?files,
                    caller_fp = command.caller_fingerprint.as_deref().unwrap_or(""),
                    "file write audit (apply_patch)"
                );
            } else {
                info!(
                    grant_id = %grant_id,
                    op = %file_op_name,
                    requested_path = %requested_path,
                    canonical_path = %canonical,
                    to_path = params.to_path.as_deref().unwrap_or(""),
                    caller_fp = command.caller_fingerprint.as_deref().unwrap_or(""),
                    "file write audit"
                );
            }
        }

        let value = match file_op_name {
            "file.read" => {
                crate::file_ops::handle_file_read(
                    &decision,
                    params.max_bytes,
                    params.allow_binary.unwrap_or(false),
                    params.offset,
                    params.limit,
                )
                .await?
            }
            "file.list" => {
                let excludes = params.exclude_patterns.clone().unwrap_or_default();
                crate::file_ops::handle_file_list(
                    &decision,
                    params.depth,
                    &excludes,
                    params.respect_gitignore.unwrap_or(true),
                    &policy.denies,
                    params.max_matches,
                    params.cursor,
                )
                .await?
            }
            "file.stat" => crate::file_ops::handle_file_stat(&decision).await?,
            "file.glob" => {
                let pattern = params.pattern.clone().ok_or_else(|| {
                    BifrostError::Config(
                        "[file.invalid_args] 'pattern' is required for file.glob".to_string(),
                    )
                })?;
                let excludes = params.exclude_patterns.clone().unwrap_or_default();
                crate::file_ops::handle_file_glob(
                    &decision,
                    &pattern,
                    params.max_matches,
                    &excludes,
                    params.respect_gitignore.unwrap_or(true),
                    &policy.denies,
                    params.cursor,
                )
                .await?
            }
            "file.search" => {
                // P1-3: accept either the scalar `pattern` (back-compat) or the
                // `patterns` array (OR-combined). At least one must be present.
                let patterns: Vec<String> = match params.patterns.clone() {
                    Some(ps) if !ps.is_empty() => ps,
                    _ => match params.pattern.clone() {
                        Some(p) => vec![p],
                        None => {
                            return Err(BifrostError::Config(
                                "[file.invalid_args] 'pattern' or non-empty 'patterns' is required for file.search".to_string(),
                            ))
                        }
                    },
                };
                // Keep a representative scalar for the legacy parameter.
                let primary = patterns[0].clone();
                let excludes = params.exclude_patterns.clone().unwrap_or_default();
                crate::file_ops::handle_file_search(
                    &decision,
                    &primary,
                    params.max_matches,
                    params.max_scan_bytes,
                    &excludes,
                    params.context_before,
                    params.context_after,
                    params.case_insensitive.unwrap_or(false),
                    params.glob.as_deref(),
                    params.respect_gitignore.unwrap_or(true),
                    &policy.denies,
                    params.cursor,
                    &patterns,
                    params.around,
                    params.fixed_strings.unwrap_or(false),
                    params.word.unwrap_or(false),
                )
                .await?
            }
            "file.hash" => {
                crate::file_ops::handle_file_hash(&decision, params.algo.as_deref()).await?
            }
            "file.outline" => {
                crate::file_ops::handle_file_outline(
                    &decision,
                    params.max_symbols,
                    params.max_bytes,
                )
                .await?
            }
            "file.write" => {
                let content = params.content_b64.as_deref().ok_or_else(|| {
                    BifrostError::Config(
                        "[file.invalid_args] 'content_b64' is required for file.write".to_string(),
                    )
                })?;
                crate::file_ops::handle_file_write(
                    &decision,
                    content,
                    params.base_sha256.as_deref(),
                    params.allow_overwrite,
                    params.create_parents.unwrap_or(false),
                )
                .await?
            }
            "file.edit" => {
                let edits = params.edits.as_ref().ok_or_else(|| {
                    BifrostError::Config(
                        "[file.invalid_args] 'edits' is required for file.edit".to_string(),
                    )
                })?;
                crate::file_ops::handle_file_edit(&decision, params.base_sha256.as_deref(), edits)
                    .await?
            }
            "file.mkdir" => {
                crate::file_ops::handle_file_mkdir(&decision, params.parents.unwrap_or(false))
                    .await?
            }
            "file.move" => {
                let to = params.to_path.as_deref().ok_or_else(|| {
                    BifrostError::Config(
                        "[file.invalid_args] 'to_path' is required for file.move".to_string(),
                    )
                })?;
                let to_decision = policy
                    .check(Path::new(to), cwd, FileOp::Move)
                    .map_err(|e| BifrostError::Config(format!("[{}] {}", e.code(), e)))?;
                crate::file_ops::handle_file_move(
                    &decision,
                    &to_decision,
                    params.base_sha256.as_deref(),
                    params.allow_overwrite,
                )
                .await?
            }
            "file.delete" => {
                crate::file_ops::handle_file_delete(
                    &decision,
                    params.recursive.unwrap_or(false),
                    params.if_match_sha256.as_deref(),
                )
                .await?
            }
            "file.apply_patch" => {
                let patch_text = params.patch_text.as_deref().ok_or_else(|| {
                    BifrostError::Config(
                        "[file.invalid_args] 'patch_text' is required for file.apply_patch"
                            .to_string(),
                    )
                })?;
                // Use the shared parser so the decision map always matches
                // what handle_file_apply_patch will iterate over, including
                // git-extended headers (diff --git, rename, copy, index,
                // mode changes, binary markers).
                let entries = crate::file_ops::parse_patch(patch_text)?;
                let mut decisions = std::collections::HashMap::new();
                // Local helper: insert a policy decision for `rel` under `op`,
                // keyed by `rel`, deduping repeats.
                let insert_decision = |decisions: &mut std::collections::HashMap<
                    String,
                    bifrost_core::file_access::PolicyDecision,
                >,
                                       rel: &str,
                                       op|
                 -> Result<()> {
                    if rel.is_empty() || rel == "/dev/null" || decisions.contains_key(rel) {
                        return Ok(());
                    }
                    let d = policy
                        .check(Path::new(rel), cwd, op)
                        .map_err(|err| BifrostError::Config(format!("[{}] {}", err.code(), err)))?;
                    decisions.insert(rel.to_string(), d);
                    Ok(())
                };

                for entry in &entries {
                    match &entry.kind {
                        crate::file_ops::PatchKind::Modify
                        | crate::file_ops::PatchKind::Create
                        | crate::file_ops::PatchKind::Delete => {
                            let key = entry.decision_key();
                            insert_decision(&mut decisions, &key, FileOp::ApplyPatch)?;
                        }
                        // P1-2: rename/copy need decisions for BOTH endpoints.
                        // Rename = source delete + dest create -> Move on both.
                        crate::file_ops::PatchKind::RenameOnly { from, to } => {
                            insert_decision(&mut decisions, from, FileOp::Move)?;
                            insert_decision(&mut decisions, to, FileOp::Move)?;
                        }
                        // Copy = read source + write dest.
                        crate::file_ops::PatchKind::CopyOnly { from, to } => {
                            insert_decision(&mut decisions, from, FileOp::Read)?;
                            insert_decision(&mut decisions, to, FileOp::Write)?;
                        }
                        // Binary / mode-only stay unsupported (handler rejects).
                        _ => continue,
                    }
                }
                crate::file_ops::handle_file_apply_patch(
                    &decisions,
                    patch_text,
                    &params.base_shas.clone().unwrap_or_default(),
                )
                .await?
            }
            "file.upload_begin" => {
                crate::file_transfer::handle_upload_begin(
                    &decision,
                    &policy,
                    params.total_size,
                    params.total_sha256.as_deref(),
                    params.chunk_size,
                    params.allow_overwrite.or(Some(policy.allow_overwrite)),
                    params.create_parents.unwrap_or(false),
                    params.accept_encodings.as_deref(),
                )
                .await?
            }
            "file.upload_small" => {
                crate::file_transfer::handle_upload_small(
                    &decision,
                    &policy,
                    params.total_size,
                    params.total_sha256.as_deref(),
                    params.chunk_b64.as_deref(),
                    params.chunk_encoding.as_deref(),
                    params.allow_overwrite.or(Some(policy.allow_overwrite)),
                    params.create_parents.unwrap_or(false),
                )
                .await?
            }
            "file.download_begin" => {
                crate::file_transfer::handle_download_begin(
                    &decision,
                    &policy,
                    params.chunk_size,
                    params.accept_encodings.as_deref(),
                )
                .await?
            }
            _ => unreachable!(),
        };

        serde_json::to_string(&value)
            .map_err(|e| BifrostError::Config(format!("serialize file op result: {}", e)))
    }
}
