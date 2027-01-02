use super::*;

/// `file.read` — return base64-encoded bytes (capped) plus metadata.
pub async fn handle_file_read(
    decision: &PolicyDecision,
    max_bytes: Option<u64>,
    allow_binary: bool,
    offset: Option<u32>,
    limit: Option<u32>,
) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Read);
    let path = decision.path.as_path();

    let metadata = fs::metadata(path)
        .await
        .map_err(|e| io_err(&format!("stat {}", path.display()), e))?;
    if !metadata.is_file() {
        return Err(BifrostError::Config(format!(
            "[file.not_found] not a regular file: {}",
            path.display()
        )));
    }
    let total_size = metadata.len();

    let cap = max_bytes
        .unwrap_or(decision.max_read_bytes)
        .min(decision.max_read_bytes);

    let f = fs::File::open(path)
        .await
        .map_err(|e| io_err(&format!("open {}", path.display()), e))?;
    let to_read = cap.min(total_size);
    let mut buf = Vec::with_capacity(to_read as usize);
    // Read up to `cap` bytes.
    let mut limited = f.take(cap);
    limited
        .read_to_end(&mut buf)
        .await
        .map_err(|e| io_err(&format!("read {}", path.display()), e))?;

    if !allow_binary && is_probably_binary(&buf) {
        return Err(fa_to_bifrost(FileAccessError::BinaryNotAllowed {
            path: path.to_path_buf(),
        }));
    }

    let bytes_truncated = (buf.len() as u64) < total_size;
    let mtime_unix = metadata.modified().ok().and_then(system_time_to_unix);

    // Line-range slicing when offset/limit are provided.
    if offset.is_some() || limit.is_some() {
        let text = std::str::from_utf8(&buf).map_err(|_| {
            BifrostError::Config(
                "[file.invalid_args] file is not UTF-8; offset/limit require text files".into(),
            )
        })?;
        let all_lines: Vec<&str> = text.lines().collect();
        let total_lines = u32::try_from(all_lines.len()).unwrap_or(u32::MAX);
        let start = offset.unwrap_or(1).max(1);
        let count = limit.unwrap_or(total_lines);
        let start_idx = ((start - 1) as usize).min(all_lines.len());
        let end_idx = (start_idx + count as usize).min(all_lines.len());
        let selected: String = all_lines[start_idx..end_idx].join("\n");
        // P0-3: only append a trailing newline when (a) we are not at
        // the last line of the file, or (b) the source file itself
        // ends with '\n'. Otherwise we would inject a byte that
        // never existed on disk and break sha256 round-trip.
        let source_ends_with_nl = buf.last().copied() == Some(b'\n');
        let end_idx_u32 = u32::try_from(end_idx).unwrap_or(u32::MAX);
        let reached_eof = end_idx_u32 == total_lines;
        let need_trailing_nl = start_idx < end_idx && (!reached_eof || source_ends_with_nl);
        let selected_bytes = if start_idx < end_idx {
            if need_trailing_nl {
                format!("{}\n", selected).into_bytes()
            } else {
                selected.into_bytes()
            }
        } else {
            Vec::new()
        };
        let sha256 = sha256_hex(&selected_bytes);
        let start_idx_u32 = u32::try_from(start_idx).unwrap_or(u32::MAX);
        let line_truncated = end_idx_u32 < total_lines || bytes_truncated;
        // Always compute whole-file sha for the line-range branch too —
        // `sha256` above is only over the selected lines, so it cannot be
        // used as `base_sha256` for a subsequent file.write.
        let file_sha256 = sha256_file(path).await.ok();
        return Ok(json!({
            "content_b64": base64::engine::general_purpose::STANDARD.encode(&selected_bytes),
            "size": selected_bytes.len() as u64,
            "total_size": total_size,
            "truncated": line_truncated,
            "sha256": sha256,
            "file_sha256": file_sha256,
            "mtime_unix": mtime_unix,
            "total_lines": total_lines,
            "start_line": start_idx_u32.saturating_add(1),
            "end_line": end_idx_u32,
        }));
    }

    let sha256 = sha256_hex(&buf);
    // `file_sha256` is the digest of the ENTIRE file (not just the returned
    // slice). Callers that want to pass it as `base_sha256` to file.write
    // should use this, not `sha256`, when `truncated=true`.
    let file_sha256 = if bytes_truncated {
        sha256_file(path).await.ok()
    } else {
        Some(sha256.clone())
    };
    let mut result = json!({
        "content_b64": base64::engine::general_purpose::STANDARD.encode(&buf),
        "size": buf.len() as u64,
        "total_size": total_size,
        "truncated": bytes_truncated,
        "sha256": sha256,
        "file_sha256": file_sha256,
        "mtime_unix": mtime_unix,
    });
    // Include total_lines for text content so coding agents can plan chunked reads.
    if let Ok(text) = std::str::from_utf8(&buf) {
        result["total_lines"] = json!(u32::try_from(text.lines().count()).unwrap_or(u32::MAX));
    }
    Ok(result)
}

/// `file.read_many` — read multiple files in one round-trip. Each item is
/// policy-checked by the caller (executor) and passed in as either a ready
/// [`PolicyDecision`] or a pre-formatted error string. Per-file failures are
/// captured into the result and never abort the batch. Reads run concurrently.
pub async fn handle_file_read_many(
    items: Vec<(String, std::result::Result<PolicyDecision, String>)>,
    max_bytes: Option<u64>,
    allow_binary: bool,
) -> Result<Value> {
    if items.len() > MAX_READ_MANY_FILES {
        return Err(BifrostError::Config(format!(
            "[file.invalid_args] file.read_many supports at most {} paths per request, got {}",
            MAX_READ_MANY_FILES,
            items.len()
        )));
    }

    let futs = items.into_iter().map(|(path, dec)| {
        async move {
            match dec {
                Err(error) => json!({
                    "path": path,
                    "ok": false,
                    "error_code": error
                        .split(']')
                        .next()
                        .map(|s| s.trim_start_matches('[').to_string())
                        .unwrap_or_default(),
                    "error": error,
                }),
                Ok(decision) => {
                    // Keep the large file-read future off the tokio worker stack.
                    // The real remote worker has a smaller stack than unit tests.
                    match handle_file_read(&decision, max_bytes, allow_binary, None, None)
                        .boxed()
                        .await
                    {
                        Ok(mut v) => {
                            if let Some(obj) = v.as_object_mut() {
                                obj.insert("path".to_string(), json!(path));
                                obj.insert("ok".to_string(), json!(true));
                            }
                            v
                        }
                        Err(e) => {
                            let msg = e.to_string();
                            let code = msg
                                .split(']')
                                .next()
                                .map(|s| s.trim_start_matches('[').to_string())
                                .unwrap_or_default();
                            json!({
                                "path": path,
                                "ok": false,
                                "error_code": code,
                                "error": msg,
                            })
                        }
                    }
                }
            }
        }
        .boxed()
    });
    let files: Vec<Value> = futures_util::future::join_all(futs).await;
    let ok_count = files
        .iter()
        .filter(|f| f.get("ok").and_then(Value::as_bool) == Some(true))
        .count();
    let total_bytes: u64 = files
        .iter()
        .filter(|f| f.get("ok").and_then(Value::as_bool) == Some(true))
        .filter_map(|f| f.get("size").and_then(Value::as_u64))
        .sum();
    if total_bytes > MAX_READ_MANY_TOTAL_BYTES {
        return Err(size_too_large(format!(
            "file.read_many returned {} bytes, max total is {}",
            total_bytes, MAX_READ_MANY_TOTAL_BYTES
        )));
    }
    Ok(json!({
        "files": files,
        "count": files.len(),
        "ok_count": ok_count,
        "total_bytes": total_bytes,
    }))
}

/// `file.list` — breadth-first directory listing up to `depth` levels.
pub async fn handle_file_list(
    decision: &PolicyDecision,
    depth: Option<u32>,
    exclude_patterns: &[String],
    respect_gitignore: bool,
    denies: &[String],
    max_results: Option<usize>,
    cursor: Option<u64>,
) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::List);
    let depth = depth.unwrap_or(DEFAULT_LIST_DEPTH).max(1);
    let max = max_results.unwrap_or(DEFAULT_LIST_MAX);
    let root = decision.path.as_path().to_path_buf();

    // P1: enforce deny rules per-entry so policy-blacklisted paths (ssh keys,
    // credentials, env files, ...) never leak through directory listing.
    let deny_matcher = if denies.is_empty() {
        None
    } else {
        Some(DenyMatcher::new(denies).map_err(|e| {
            BifrostError::Config(format!("[file.invalid_deny] bad deny pattern: {}", e))
        })?)
    };

    let gi_opt = if respect_gitignore {
        build_gitignore_for(decision.path.as_path())
    } else {
        None
    };
    let mut entries: Vec<Value> = Vec::new();
    let mut truncated = false;
    let mut queue: VecDeque<(PathBuf, u32)> = VecDeque::new();
    queue.push_back((root.clone(), 0));

    while let Some((dir, cur_depth)) = queue.pop_front() {
        let mut rd = match fs::read_dir(&dir).await {
            Ok(rd) => rd,
            Err(e) => return Err(io_err(&format!("read_dir {}", dir.display()), e)),
        };

        let mut count = 0usize;
        while let Some(entry) = rd
            .next_entry()
            .await
            .map_err(|e| io_err(&format!("next_entry {}", dir.display()), e))?
        {
            count += 1;
            if count > MAX_ENTRIES_PER_DIR {
                truncated = true;
                break;
            }
            let path = entry.path();
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if let Some(ref dm) = deny_matcher {
                if dm.match_raw(&rel).is_some() {
                    continue;
                }
            }
            // lstat first so we can accurately tag symlinks; fall back to
            // follow-metadata for size/mtime when the symlink resolves.
            let lmd = match fs::symlink_metadata(&path).await {
                Ok(lmd) => lmd,
                Err(_) => continue,
            };
            let md = if lmd.file_type().is_symlink() {
                fs::metadata(&path).await.unwrap_or_else(|_| lmd.clone())
            } else {
                lmd.clone()
            };
            if let Some(ref gi) = gi_opt {
                if is_gitignored(gi, &path, md.is_dir()) {
                    continue;
                }
            }
            let kind = if lmd.file_type().is_symlink() {
                "symlink"
            } else if md.is_dir() {
                "dir"
            } else if md.is_file() {
                "file"
            } else {
                "other"
            };
            let name = entry.file_name().to_string_lossy().to_string();
            let mut entry_val = json!({
                "name": name,
                "path": rel,
                "type": kind,
                "size": md.len(),
                "mtime_unix": md.modified().ok().and_then(system_time_to_unix),
            });
            if lmd.file_type().is_symlink() {
                if let Ok(tgt) = fs::read_link(&path).await {
                    entry_val["symlink_target"] = Value::String(normalize_symlink_target(tgt));
                }
            }
            entries.push(entry_val);
            // P1-7: never descend through a directory symlink — following it
            // could enumerate content outside the authorized root. The link is
            // still listed above (kind = "symlink"), we just don't recurse.
            if md.is_dir() && !lmd.file_type().is_symlink() && cur_depth + 1 < depth {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if should_skip_dir(name, exclude_patterns) {
                        continue;
                    }
                }
                queue.push_back((path, cur_depth + 1));
            }
        }
    }

    // P1: stable ordering (BFS traversal order is filesystem-dependent) so the
    // offset cursor resumes deterministically across calls. `dir_truncated`
    // marks per-directory entry caps separately from page truncation.
    let dir_truncated = truncated;
    entries.sort_by(|a, b| {
        a["path"]
            .as_str()
            .unwrap_or("")
            .cmp(b["path"].as_str().unwrap_or(""))
    });
    let (page, next_cursor) = paginate(entries, cursor, max);
    let mut out = json!({
        "entries": page,
        "truncated": dir_truncated || next_cursor.is_some(),
        "root": root.to_string_lossy(),
    });
    if let Some(nc) = next_cursor {
        out["next_cursor"] = json!(nc);
    }
    Ok(out)
}

/// `file.stat` — return size, mtime, mode, kind, sha256 (files only).
pub async fn handle_file_stat(decision: &PolicyDecision) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Stat);
    // For lstat we MUST use the pre-canonicalization path; `decision.path`
    // has already had symlinks resolved by `canonicalize_within_roots`.
    let lstat_path = decision.input_abs.as_path();
    let path = decision.path.as_path();

    // symlink_metadata does NOT follow symlinks, so we can detect them first.
    let lmd = fs::symlink_metadata(lstat_path)
        .await
        .map_err(|e| io_err(&format!("lstat {}", lstat_path.display()), e))?;

    let mut symlink_target: Option<String> = None;
    if lmd.file_type().is_symlink() {
        if let Ok(tgt) = fs::read_link(lstat_path).await {
            symlink_target = Some(normalize_symlink_target(tgt));
        }
    }

    // Fall back to follow-metadata (using the canonical path) for
    // size/mtime/mode resolution. If the symlink is broken, reuse lmd so we
    // still produce a response.
    let md = fs::metadata(path).await.unwrap_or_else(|_| lmd.clone());

    let kind = if lmd.file_type().is_symlink() {
        "symlink"
    } else if md.is_dir() {
        "dir"
    } else if md.is_file() {
        "file"
    } else {
        "other"
    };

    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        md.permissions().mode()
    };
    #[cfg(not(unix))]
    let mode: u32 = if md.permissions().readonly() {
        0o444
    } else {
        0o644
    };

    let mut value = json!({
        "size": md.len(),
        "mtime_unix": md.modified().ok().and_then(system_time_to_unix),
        "mode": mode,
        "kind": kind,
    });
    if let Some(t) = symlink_target {
        value["symlink_target"] = Value::String(t);
    }

    if md.is_file() && md.len() <= decision.max_read_bytes {
        let digest = sha256_file(path).await.ok();
        if let Some(h) = digest {
            value["sha256"] = Value::String(h);
        }
    }

    Ok(value)
}

/// `file.glob` — enumerate paths under the policy root matching `pattern`.
pub async fn handle_file_glob(
    decision: &PolicyDecision,
    pattern: &str,
    max_matches: Option<usize>,
    exclude_patterns: &[String],
    respect_gitignore: bool,
    denies: &[String],
    cursor: Option<u64>,
) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Glob);
    let max = max_matches.unwrap_or(DEFAULT_GLOB_MAX);
    let root = decision.path.as_path().to_path_buf();
    let matcher = GlobMatcher::new(&[pattern.to_string()]).map_err(fa_to_bifrost)?;
    // P1: enforce deny rules so policy-blacklisted paths never surface via glob.
    let deny_matcher = if denies.is_empty() {
        None
    } else {
        Some(DenyMatcher::new(denies).map_err(|e| {
            BifrostError::Config(format!("[file.invalid_deny] bad deny pattern: {}", e))
        })?)
    };

    let mut all_matches: Vec<String> = Vec::new();
    let gi_opt = if respect_gitignore {
        build_gitignore_for(&root)
    } else {
        None
    };
    let mut stack: Vec<PathBuf> = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        let mut rd = match fs::read_dir(&dir).await {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        while let Some(entry) = rd.next_entry().await.ok().flatten() {
            let path = entry.path();
            let md = match fs::symlink_metadata(&path).await {
                Ok(md) => md,
                Err(_) => continue,
            };
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if let Some(ref dm) = deny_matcher {
                if dm.match_raw(&rel).is_some() {
                    continue;
                }
            }
            if md.file_type().is_symlink() && !symlink_target_stays_within_root(&path, &root) {
                continue;
            }
            if md.is_dir() {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if should_skip_dir(name, exclude_patterns) {
                        continue;
                    }
                }
                if let Some(ref gi) = gi_opt {
                    if is_gitignored(gi, &path, true) {
                        continue;
                    }
                }
                stack.push(path);
                continue;
            }
            if matcher.is_match(&rel) {
                all_matches.push(rel);
            }
        }
    }

    // P1: deterministic ordering enables a stable offset cursor for resumable
    // pagination across very large trees.
    all_matches.sort_unstable();
    let (page, next_cursor) = paginate(all_matches, cursor, max);
    let mut out = json!({
        "matches": page,
        "truncated": next_cursor.is_some(),
        "root": root.to_string_lossy(),
    });
    if let Some(nc) = next_cursor {
        out["next_cursor"] = json!(nc);
    }
    Ok(out)
}

fn symlink_target_stays_within_root(path: &Path, root: &Path) -> bool {
    let Ok(target) = std::fs::canonicalize(path) else {
        return false;
    };
    let Ok(root) = std::fs::canonicalize(root) else {
        return false;
    };
    target.starts_with(root)
}

/// `file.search` — regex grep across files under the policy root.
///
/// P0-2: traversal is delegated to [`ignore::WalkBuilder`] so gitignore,
/// default-excludes and the standard VCS filters are handled by the same
/// crate the rest of the file already depends on, instead of a hand-rolled
/// DFS. We use the *single-threaded* walker so the deny-filter, hard-cap and
/// deterministic sort logic stay simple and order-stable. The per-file cap,
/// binary sniff, `SEARCH_HARD_CAP`, sort and pagination semantics are all
/// preserved byte-for-byte from the previous implementation.
///
/// P1-1 (`around`): when `around = Some(n)` each hit additionally carries a
/// `snippet` of the `n` lines before and after the match joined by `\n`.
/// `around` takes precedence over `context_before`/`context_after` for the
/// `context` array sizing as well: if `around` is set it overrides both. The
/// legacy `context` array is still emitted whenever any window is requested.
///
/// P1-3 (multi/literal/word): `patterns` is OR-combined. When `fixed_strings`
/// is set each pattern is `regex::escape`d; when `word` is set each pattern is
/// wrapped in `\b...\b`. The scalar `pattern` argument is kept for signature
/// back-compat but is ignored whenever `patterns` is non-empty.
#[allow(clippy::too_many_arguments)]
pub async fn handle_file_search(
    decision: &PolicyDecision,
    pattern: &str,
    max_matches: Option<usize>,
    max_scan_bytes: Option<u64>,
    exclude_patterns: &[String],
    context_before: Option<u32>,
    context_after: Option<u32>,
    case_insensitive: bool,
    file_glob: Option<&str>,
    respect_gitignore: bool,
    denies: &[String],
    cursor: Option<u64>,
    patterns: &[String],
    around: Option<u32>,
    fixed_strings: bool,
    word: bool,
) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Search);
    let root = decision.path.as_path().to_path_buf();
    let deny_matcher = if denies.is_empty() {
        None
    } else {
        Some(DenyMatcher::new(denies).map_err(|e| {
            BifrostError::Config(format!("[file.invalid_deny] bad deny pattern: {}", e))
        })?)
    };
    let max = max_matches.unwrap_or(DEFAULT_SEARCH_MAX);
    let per_file_cap = max_scan_bytes
        .unwrap_or(DEFAULT_SEARCH_SCAN_BYTES)
        .min(decision.max_read_bytes);

    // P1-3: assemble the effective OR-list. Fall back to the scalar `pattern`
    // for back-compat when no array was provided.
    let raw_patterns: Vec<String> = if patterns.is_empty() {
        vec![pattern.to_string()]
    } else {
        patterns.to_vec()
    };

    // Build one combined regex via non-capturing alternation. Applying
    // escape/word per-pattern (before joining) keeps each alternative
    // independent.
    let combined = {
        let parts: Vec<String> = raw_patterns
            .iter()
            .map(|p| {
                let base = if fixed_strings {
                    regex::escape(p)
                } else {
                    p.clone()
                };
                if word {
                    format!(r"\b(?:{})\b", base)
                } else {
                    format!("(?:{})", base)
                }
            })
            .collect();
        let joined = parts.join("|");
        if case_insensitive && !joined.starts_with("(?i)") {
            format!("(?i){}", joined)
        } else {
            joined
        }
    };
    let re = regex::Regex::new(&combined).map_err(|e| {
        BifrostError::Config(format!(
            "[file.invalid_regex] bad pattern(s) {:?}: {}",
            raw_patterns, e
        ))
    })?;

    let file_glob_matcher = match file_glob {
        Some(g) => {
            let pats = vec![g.to_string()];
            Some(GlobMatcher::new(&pats).map_err(|e| {
                BifrostError::Config(format!("[file.invalid_glob] bad glob '{}': {}", g, e))
            })?)
        }
        None => None,
    };

    // P1-1: `around` overrides the asymmetric before/after when present.
    let (before, after) = match around {
        Some(n) => (n as usize, n as usize),
        None => (
            context_before.unwrap_or(0) as usize,
            context_after.unwrap_or(0) as usize,
        ),
    };
    let need_context = before > 0 || after > 0;
    let want_snippet = around.is_some();

    // P0-2: build the `ignore` walker. `standard_filters(respect_gitignore)`
    // toggles the whole gitignore/hidden/ignore stack in one shot; we still
    // layer DEFAULT_EXCLUDE_DIRS + caller excludes as overrides so behaviour
    // matches the old hand-written `should_skip_dir`.
    let mut ovr = ignore::overrides::OverrideBuilder::new(&root);
    for d in DEFAULT_EXCLUDE_DIRS {
        // `!**/<dir>/**` excludes the directory and everything under it.
        let _ = ovr.add(&format!("!**/{}/**", d));
        let _ = ovr.add(&format!("!**/{}", d));
    }
    for e in exclude_patterns {
        let _ = ovr.add(&format!("!**/{}/**", e));
        let _ = ovr.add(&format!("!**/{}", e));
    }
    let overrides = ovr.build().map_err(|e| {
        BifrostError::Config(format!("[file.invalid_glob] bad exclude pattern: {}", e))
    })?;

    let mut builder = ignore::WalkBuilder::new(&root);
    builder
        .standard_filters(respect_gitignore)
        .git_ignore(respect_gitignore)
        .git_global(respect_gitignore)
        .git_exclude(respect_gitignore)
        .require_git(false)
        .hidden(false)
        .parents(respect_gitignore)
        .overrides(overrides)
        .follow_links(false);

    // The walk itself + per-file reads are blocking; run them off the async
    // reactor. We collect into an owned Vec to avoid borrowing across the
    // spawn_blocking boundary.
    let root_for_walk = root.clone();
    let re_for_walk = re.clone();
    let denies_owned: Vec<String> = denies.to_vec();
    let glob_owned = file_glob_matcher;
    let _ = &deny_matcher;

    let (mut hits, scan_truncated) =
        tokio::task::spawn_blocking(move || -> Result<(Vec<Value>, bool)> {
            let deny_matcher = if denies_owned.is_empty() {
                None
            } else {
                Some(DenyMatcher::new(&denies_owned).map_err(|e| {
                    BifrostError::Config(format!("[file.invalid_deny] bad deny pattern: {}", e))
                })?)
            };
            let mut hits: Vec<Value> = Vec::new();
            let mut truncated = false;

            'walk: for dent in builder.build() {
                let dent = match dent {
                    Ok(d) => d,
                    Err(_) => continue,
                };
                // Only regular files.
                match dent.file_type() {
                    Some(ft) if ft.is_file() => {}
                    _ => continue,
                }
                let path = dent.path().to_path_buf();
                let rel = path
                    .strip_prefix(&root_for_walk)
                    .unwrap_or(&path)
                    .to_string_lossy()
                    .replace('\\', "/");
                if let Some(ref dm) = deny_matcher {
                    if dm.match_raw(&rel).is_some() {
                        continue;
                    }
                }
                if let Some(ref gm) = glob_owned {
                    if !gm.is_match(&rel) {
                        continue;
                    }
                }
                // Per-file cap + binary sniff.
                let mut f = match std::fs::File::open(&path) {
                    Ok(f) => f,
                    Err(_) => continue,
                };
                let mut buf = Vec::new();
                if (&mut f).take(per_file_cap).read_to_end(&mut buf).is_err() {
                    continue;
                }
                if is_probably_binary(&buf) {
                    continue;
                }
                let text = match std::str::from_utf8(&buf) {
                    Ok(t) => t,
                    Err(_) => continue,
                };

                let all_lines: Vec<&str> = if need_context || want_snippet {
                    text.lines().collect()
                } else {
                    Vec::new()
                };
                let total_lines = all_lines.len();
                let lines_iter: Box<dyn Iterator<Item = (usize, &str)>> =
                    if need_context || want_snippet {
                        Box::new(all_lines.iter().copied().enumerate())
                    } else {
                        Box::new(text.lines().enumerate())
                    };

                for (line_idx, line) in lines_iter {
                    if let Some(m) = re_for_walk.find(line) {
                        let byte_start = m.start();
                        let char_col = line[..byte_start].chars().count() as u64 + 1;
                        let mut hit = json!({
                            "path": rel,
                            "line": (line_idx as u64) + 1,
                            "column": char_col,
                            "byte_column": (byte_start as u64) + 1,
                            "preview": line.chars().take(240).collect::<String>(),
                        });
                        if need_context {
                            let ctx_start = line_idx.saturating_sub(before);
                            let ctx_end = (line_idx + after + 1).min(total_lines);
                            let ctx: Vec<Value> = (ctx_start..ctx_end)
                                .map(|i| {
                                    json!({
                                        "line": (i as u64) + 1,
                                        "content": all_lines[i]
                                            .chars()
                                            .take(240)
                                            .collect::<String>(),
                                    })
                                })
                                .collect();
                            hit["context"] = json!(ctx);
                        }
                        if want_snippet {
                            let s_start = line_idx.saturating_sub(before);
                            let s_end = (line_idx + after + 1).min(total_lines);
                            let snippet = all_lines[s_start..s_end].join("\n");
                            hit["snippet"] = json!(snippet);
                        }
                        hits.push(hit);
                        if hits.len() >= SEARCH_HARD_CAP {
                            truncated = true;
                            break 'walk;
                        }
                    }
                }
            }
            Ok((hits, truncated))
        })
        .await
        .map_err(|e| {
            BifrostError::Config(format!("[file.io_error] search task failed: {}", e))
        })??;

    // P1: stable ordering so the offset cursor resumes deterministically.
    hits.sort_by(|a, b| {
        let pa = a["path"].as_str().unwrap_or("");
        let pb = b["path"].as_str().unwrap_or("");
        pa.cmp(pb)
            .then(a["line"].as_u64().cmp(&b["line"].as_u64()))
            .then(a["column"].as_u64().cmp(&b["column"].as_u64()))
    });
    let (page, next_cursor) = paginate(hits, cursor, max);
    let mut out = json!({
        "matches": page,
        "truncated": scan_truncated || next_cursor.is_some(),
        "root": root.to_string_lossy(),
    });
    if let Some(nc) = next_cursor {
        out["next_cursor"] = json!(nc);
    }
    Ok(out)
}

/// `file.hash` — content hash. Currently only `sha256` is supported.
pub async fn handle_file_hash(decision: &PolicyDecision, algo: Option<&str>) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Hash);
    let algo = algo.unwrap_or("sha256").to_ascii_lowercase();
    if algo != "sha256" {
        return Err(BifrostError::Config(format!(
            "[file.unsupported_algo] only sha256 is supported, got '{}'",
            algo
        )));
    }
    let path = decision.path.as_path();
    let md = fs::metadata(path)
        .await
        .map_err(|e| io_err(&format!("stat {}", path.display()), e))?;
    if !md.is_file() {
        return Err(BifrostError::Config(format!(
            "[file.not_found] not a regular file: {}",
            path.display()
        )));
    }
    let hex = sha256_file(path).await?;
    Ok(json!({ "algo": "sha256", "hex": hex, "size": md.len() }))
}

const DEFAULT_OUTLINE_MAX_SYMBOLS: usize = 2_000;
/// Default byte cap for `file.outline` scanning. Outlines are cheap relative to
/// full reads but we still bound the work for very large files.
const DEFAULT_OUTLINE_SCAN_BYTES: u64 = 4 * 1024 * 1024;

/// Map a file extension to a coarse language label used to pick the symbol
/// patterns. Returns `"unknown"` for anything we don't have rules for; such
/// files yield an empty outline rather than an error.
pub(super) fn outline_language_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "rs" => "rust",
        "ts" | "tsx" | "mts" | "cts" => "typescript",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        "py" | "pyi" => "python",
        "go" => "go",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" => "cpp",
        "rb" => "ruby",
        "swift" => "swift",
        "cs" => "csharp",
        "php" => "php",
        _ => "unknown",
    }
}

/// A single extracted top-level symbol.
pub(super) struct OutlineSymbol {
    pub(super) kind: &'static str,
    pub(super) name: String,
    pub(super) line: u32,
    pub(super) signature: String,
}

/// Compile-once regex registry for the outline extractor. Each language maps to
/// a list of `(kind, regex)` pairs where the regex captures the symbol name in
/// group 1. Patterns are intentionally line-oriented and heuristic — this is a
/// lightweight repo-map primitive, not a full parser.
fn outline_patterns(lang: &str) -> &'static [(&'static str, regex::Regex)] {
    use once_cell::sync::Lazy;
    use regex::Regex;

    macro_rules! pats {
        ($($kind:literal => $re:literal),* $(,)?) => {
            vec![ $(($kind, Regex::new($re).expect("valid outline regex")),)* ]
        };
    }

    static RUST: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
        pats![
            "fn"     => r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:const\s+)?(?:extern\s+(?:\x22[^\x22]*\x22\s+)?)?fn\s+([A-Za-z_][A-Za-z0-9_]*)",
            "struct" => r"^\s*(?:pub(?:\([^)]*\))?\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)",
            "enum"   => r"^\s*(?:pub(?:\([^)]*\))?\s+)?enum\s+([A-Za-z_][A-Za-z0-9_]*)",
            "trait"  => r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:unsafe\s+)?trait\s+([A-Za-z_][A-Za-z0-9_]*)",
            "impl"   => r"^\s*impl(?:\s*<[^>]*>)?\s+([A-Za-z_][A-Za-z0-9_:<>, ]*)",
            "type"   => r"^\s*(?:pub(?:\([^)]*\))?\s+)?type\s+([A-Za-z_][A-Za-z0-9_]*)",
            "macro"  => r"^\s*macro_rules!\s+([A-Za-z_][A-Za-z0-9_]*)",
        ]
    });
    static TS: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
        pats![
            "function" => r"^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?function\s*\*?\s*([A-Za-z_$][A-Za-z0-9_$]*)",
            "class"    => r"^\s*(?:export\s+)?(?:default\s+)?(?:abstract\s+)?class\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            "interface"=> r"^\s*(?:export\s+)?interface\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            "type"     => r"^\s*(?:export\s+)?type\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            "enum"     => r"^\s*(?:export\s+)?(?:const\s+)?enum\s+([A-Za-z_$][A-Za-z0-9_$]*)",
            "const"    => r"^\s*(?:export\s+)?(?:const|let|var)\s+([A-Za-z_$][A-Za-z0-9_$]*)\s*=\s*(?:async\s+)?(?:function|\([^)]*\)\s*=>|[A-Za-z_$][A-Za-z0-9_$]*\s*=>)",
        ]
    });
    static PY: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
        pats![
            "def"   => r"^\s*(?:async\s+)?def\s+([A-Za-z_][A-Za-z0-9_]*)",
            "class" => r"^\s*class\s+([A-Za-z_][A-Za-z0-9_]*)",
        ]
    });
    static GO: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
        pats![
            "func"   => r"^\s*func\s+(?:\([^)]*\)\s*)?([A-Za-z_][A-Za-z0-9_]*)",
            "type"   => r"^\s*type\s+([A-Za-z_][A-Za-z0-9_]*)\s+(?:struct|interface)",
            "type2"  => r"^\s*type\s+([A-Za-z_][A-Za-z0-9_]*)\s+",
        ]
    });
    static JVM: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
        pats![
            "class"     => r"^\s*(?:public\s+|private\s+|protected\s+|final\s+|abstract\s+|static\s+|open\s+|sealed\s+|data\s+)*class\s+([A-Za-z_][A-Za-z0-9_]*)",
            "interface" => r"^\s*(?:public\s+|private\s+|protected\s+)*interface\s+([A-Za-z_][A-Za-z0-9_]*)",
            "enum"      => r"^\s*(?:public\s+|private\s+|protected\s+)*enum(?:\s+class)?\s+([A-Za-z_][A-Za-z0-9_]*)",
            "fun"       => r"^\s*(?:public\s+|private\s+|protected\s+|override\s+|suspend\s+|inline\s+)*fun\s+([A-Za-z_][A-Za-z0-9_]*)",
        ]
    });
    static C_LIKE: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
        pats![
            "struct" => r"^\s*(?:typedef\s+)?struct\s+([A-Za-z_][A-Za-z0-9_]*)",
            "enum"   => r"^\s*(?:typedef\s+)?enum\s+([A-Za-z_][A-Za-z0-9_]*)",
            "class"  => r"^\s*(?:template\s*<[^>]*>\s*)?class\s+([A-Za-z_][A-Za-z0-9_]*)",
            "fn"     => r"^\s*(?:[A-Za-z_][A-Za-z0-9_:<>,\*&\s]+?)\s+([A-Za-z_][A-Za-z0-9_]*)\s*\([^;]*\)\s*\{?\s*$",
        ]
    });
    static RUBY: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
        pats![
            "class"  => r"^\s*class\s+([A-Za-z_][A-Za-z0-9_:]*)",
            "module" => r"^\s*module\s+([A-Za-z_][A-Za-z0-9_:]*)",
            "def"    => r"^\s*def\s+([A-Za-z_][A-Za-z0-9_?!.]*)",
        ]
    });
    static SWIFT: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
        pats![
            "func"     => r"^\s*(?:public\s+|private\s+|internal\s+|fileprivate\s+|open\s+|static\s+|class\s+)*func\s+([A-Za-z_][A-Za-z0-9_]*)",
            "class"    => r"^\s*(?:public\s+|private\s+|internal\s+|final\s+|open\s+)*class\s+([A-Za-z_][A-Za-z0-9_]*)",
            "struct"   => r"^\s*(?:public\s+|private\s+|internal\s+)*struct\s+([A-Za-z_][A-Za-z0-9_]*)",
            "enum"     => r"^\s*(?:public\s+|private\s+|internal\s+)*enum\s+([A-Za-z_][A-Za-z0-9_]*)",
            "protocol" => r"^\s*(?:public\s+|private\s+|internal\s+)*protocol\s+([A-Za-z_][A-Za-z0-9_]*)",
        ]
    });
    static CSHARP: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
        pats![
            "class"     => r"^\s*(?:public\s+|private\s+|protected\s+|internal\s+|sealed\s+|abstract\s+|static\s+|partial\s+)*class\s+([A-Za-z_][A-Za-z0-9_]*)",
            "interface" => r"^\s*(?:public\s+|private\s+|protected\s+|internal\s+)*interface\s+([A-Za-z_][A-Za-z0-9_]*)",
            "struct"    => r"^\s*(?:public\s+|private\s+|protected\s+|internal\s+)*struct\s+([A-Za-z_][A-Za-z0-9_]*)",
            "enum"      => r"^\s*(?:public\s+|private\s+|protected\s+|internal\s+)*enum\s+([A-Za-z_][A-Za-z0-9_]*)",
        ]
    });
    static PHP: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(|| {
        pats![
            "class"     => r"^\s*(?:abstract\s+|final\s+)*class\s+([A-Za-z_][A-Za-z0-9_]*)",
            "interface" => r"^\s*interface\s+([A-Za-z_][A-Za-z0-9_]*)",
            "trait"     => r"^\s*trait\s+([A-Za-z_][A-Za-z0-9_]*)",
            "function"  => r"^\s*(?:public\s+|private\s+|protected\s+|static\s+|abstract\s+|final\s+)*function\s+([A-Za-z_][A-Za-z0-9_]*)",
        ]
    });
    static EMPTY: Lazy<Vec<(&'static str, Regex)>> = Lazy::new(Vec::new);

    match lang {
        "rust" => &RUST,
        "typescript" | "javascript" => &TS,
        "python" => &PY,
        "go" => &GO,
        "java" | "kotlin" => &JVM,
        "c" | "cpp" => &C_LIKE,
        "ruby" => &RUBY,
        "swift" => &SWIFT,
        "csharp" => &CSHARP,
        "php" => &PHP,
        _ => &EMPTY,
    }
}

/// Extract a heuristic symbol outline from already-loaded source `text`.
/// Pure function (no IO) so it can be unit-tested directly.
pub(super) fn extract_outline(
    text: &str,
    lang: &str,
    max_symbols: usize,
) -> (Vec<OutlineSymbol>, bool) {
    let patterns = outline_patterns(lang);
    let mut symbols: Vec<OutlineSymbol> = Vec::new();
    let mut truncated = false;
    for (idx, raw_line) in text.lines().enumerate() {
        // Skip obvious comment lines to cut down on false positives.
        let trimmed = raw_line.trim_start();
        if trimmed.starts_with("//")
            || trimmed.starts_with('#') && lang != "python" && lang != "ruby"
            || trimmed.starts_with('*')
        {
            continue;
        }
        for (kind, re) in patterns.iter() {
            if let Some(caps) = re.captures(raw_line) {
                if let Some(name) = caps.get(1) {
                    if symbols.len() >= max_symbols {
                        truncated = true;
                        break;
                    }
                    let signature = raw_line.trim_end().trim_start().to_string();
                    // Cap signature length so a giant single-line decl can't
                    // bloat the response.
                    let signature = if signature.len() > 240 {
                        format!("{}…", &signature[..240])
                    } else {
                        signature
                    };
                    symbols.push(OutlineSymbol {
                        kind,
                        name: name.as_str().to_string(),
                        line: u32::try_from(idx + 1).unwrap_or(u32::MAX),
                        signature,
                    });
                    // First matching pattern wins for this line.
                    break;
                }
            }
        }
        if truncated {
            break;
        }
    }
    (symbols, truncated)
}

/// `file.outline` — return a lightweight symbol outline (repo-map primitive)
/// for a single source file. Uses heuristic, language-aware regex extraction
/// of top-level declarations (fn/struct/class/interface/def/…) so a coding
/// agent can grasp a file's shape without reading the whole body. Unknown
/// languages yield an empty `symbols` array rather than an error.
pub async fn handle_file_outline(
    decision: &PolicyDecision,
    max_symbols: Option<usize>,
    max_bytes: Option<u64>,
) -> Result<Value> {
    debug_assert_eq!(decision.op, FileOp::Outline);
    let path = decision.path.as_path();

    let metadata = fs::metadata(path)
        .await
        .map_err(|e| io_err(&format!("stat {}", path.display()), e))?;
    if !metadata.is_file() {
        return Err(BifrostError::Config(format!(
            "[file.not_found] not a regular file: {}",
            path.display()
        )));
    }
    let total_size = metadata.len();

    let cap = max_bytes
        .unwrap_or(DEFAULT_OUTLINE_SCAN_BYTES)
        .min(decision.max_read_bytes);
    let f = fs::File::open(path)
        .await
        .map_err(|e| io_err(&format!("open {}", path.display()), e))?;
    let mut buf = Vec::new();
    let mut limited = f.take(cap);
    limited
        .read_to_end(&mut buf)
        .await
        .map_err(|e| io_err(&format!("read {}", path.display()), e))?;
    let bytes_truncated = (buf.len() as u64) < total_size;

    let lang = outline_language_for(path);
    let max_symbols = max_symbols
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_OUTLINE_MAX_SYMBOLS);
    // The binary sniff + utf-8 decode + multi-regex per-line scan are
    // CPU-bound; run them off the async reactor so a large source file cannot
    // stall the shared runtime that also serves the proxy. We compute
    // total_lines here too so `buf`/`text` need not cross the await boundary.
    let path_for_blocking = path.to_path_buf();
    let (symbols, sym_truncated, total_lines) =
        tokio::task::spawn_blocking(move || -> Result<(Vec<OutlineSymbol>, bool, u32)> {
            if is_probably_binary(&buf) {
                return Err(fa_to_bifrost(FileAccessError::BinaryNotAllowed {
                    path: path_for_blocking,
                }));
            }
            let text = String::from_utf8_lossy(&buf);
            let total_lines = u32::try_from(text.lines().count()).unwrap_or(u32::MAX);
            let (symbols, sym_truncated) = extract_outline(&text, lang, max_symbols);
            Ok((symbols, sym_truncated, total_lines))
        })
        .await
        .map_err(|e| BifrostError::Config(format!("outline worker join failed: {e}")))??;

    let symbols_json: Vec<Value> = symbols
        .iter()
        .map(|s| {
            json!({
                "kind": s.kind,
                "name": s.name,
                "line": s.line,
                "signature": s.signature,
            })
        })
        .collect();

    Ok(json!({
        "language": lang,
        "symbols": symbols_json,
        "count": symbols_json.len(),
        "truncated": sym_truncated || bytes_truncated,
        "total_size": total_size,
        "total_lines": total_lines,
    }))
}

// === Write handlers: file.write / edit / mkdir / move / delete / apply_patch ===
//
// All handlers assume the executor has already invoked
// `FileAccessPolicy::check` and produced a `PolicyDecision`. They perform no
// additional access control; they only translate the decision into
// tokio::fs calls and a wire response.
//
// Atomicity: file.write and file.edit go via a tmpfile + rename in the same
// directory. file.apply_patch resolves every target path first (all-or-none
// policy check), then applies hunks atomically per-file.
