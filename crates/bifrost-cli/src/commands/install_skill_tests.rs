use super::*;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tempfile::TempDir;

static INSTALL_SKILL_ENV_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn embedded_skill_manifest_includes_unified_and_dedicated_automation_skills() {
    let bundle = SkillBundle::from_embedded();
    let rel_paths: BTreeSet<(&str, &str)> = bundle
        .files
        .iter()
        .map(|f| (f.skill_name.as_str(), f.rel_path.as_str()))
        .collect();

    for expected in [
        ("bifrost", "SKILL.md"),
        ("bifrost", "references/proxy-and-rules.md"),
        ("bifrost", "references/traffic-and-replay.md"),
        ("bifrost", "references/im-agent-voice.md"),
        ("bifrost", "references/remote-invoke.md"),
        ("bifrost", "references/remote-automation.md"),
        ("bifrost-browser-use", "SKILL.md"),
        ("bifrost-computer-use", "SKILL.md"),
    ] {
        assert!(
            rel_paths.contains(&expected),
            "embedded bundle missing {expected:?}"
        );
    }
    assert!(!bundle.contains_skill(LEGACY_REMOTE_SKILL_NAME));

    let browser_md = bundle
        .files
        .iter()
        .find(|f| f.skill_name == "bifrost-browser-use" && f.rel_path == "SKILL.md")
        .unwrap();
    assert!(browser_md.content.contains("bifrost browser tabs"));
    assert!(browser_md.content.contains("release-tab"));
    assert!(browser_md.content.contains("bifrost repl"));

    let computer_md = bundle
        .files
        .iter()
        .find(|f| f.skill_name == "bifrost-computer-use" && f.rel_path == "SKILL.md")
        .unwrap();
    assert!(computer_md.content.contains("bifrost computer status"));
    assert!(computer_md.content.contains("bifrost repl"));
}

#[test]
fn parse_tool_supports_all_standard_agent_targets() {
    let all = parse_tool("all").unwrap();
    assert_eq!(
        all,
        vec![
            AiTool::Universal,
            AiTool::ClaudeCode,
            AiTool::Codex,
            AiTool::Trae,
            AiTool::Cursor,
            AiTool::OpenCode,
        ]
    );

    assert_eq!(parse_tool("universal").unwrap(), vec![AiTool::Universal]);
    assert_eq!(parse_tool("agent-skills").unwrap(), vec![AiTool::Universal]);
    assert_eq!(parse_tool("claude-code").unwrap(), vec![AiTool::ClaudeCode]);
    assert_eq!(parse_tool("Claude Code").unwrap(), vec![AiTool::ClaudeCode]);
    assert_eq!(parse_tool("codex").unwrap(), vec![AiTool::Codex]);
    assert_eq!(parse_tool("trae").unwrap(), vec![AiTool::Trae]);
    assert_eq!(parse_tool("traex").unwrap(), vec![AiTool::Trae]);
    assert_eq!(parse_tool("cursor").unwrap(), vec![AiTool::Cursor]);
    assert_eq!(parse_tool("opencode").unwrap(), vec![AiTool::OpenCode]);

    for unsupported in ["github-copilot", "copilot", "unknown-tool"] {
        assert!(
            parse_tool(unsupported).is_err(),
            "unsupported target should be rejected: {unsupported}"
        );
    }
}

#[test]
fn default_global_dirs_cover_standard_agent_skill_directories() {
    assert_eq!(AiTool::Universal.to_string(), "Universal Agent Skills");
    assert_eq!(AiTool::ClaudeCode.to_string(), "Claude Code");
    assert_eq!(AiTool::Codex.to_string(), "Codex");
    assert_eq!(AiTool::Trae.to_string(), "TRAE / TraeX");
    assert_eq!(AiTool::Cursor.to_string(), "Cursor");
    assert_eq!(AiTool::OpenCode.to_string(), "OpenCode");

    assert!(
        AiTool::Universal.default_global_dirs()[0].ends_with(Path::new(".agents/skills/bifrost"))
    );
    assert!(
        AiTool::ClaudeCode.default_global_dirs()[0].ends_with(Path::new(".claude/skills/bifrost"))
    );
    assert!(AiTool::Codex.default_global_dirs()[0].ends_with(Path::new(".codex/skills/bifrost")));
    assert!(AiTool::Trae.default_global_dirs()[0].ends_with(Path::new(".trae/skills/bifrost")));
    assert!(AiTool::Cursor.default_global_dirs()[0].ends_with(Path::new(".cursor/skills/bifrost")));
    assert!(AiTool::OpenCode.default_global_dirs()[0]
        .ends_with(Path::new(".config/opencode/skills/bifrost")));
}

#[test]
fn resolve_target_dirs_prefers_custom_dir() {
    let custom = PathBuf::from("/tmp/custom-dir");
    let dirs = resolve_target_dirs(&AiTool::Universal, &Some(custom.clone()), false);
    assert_eq!(dirs, vec![custom]);
}

#[test]
fn resolve_target_dirs_uses_cwd_project_dirs() {
    let temp_dir = TempDir::new().unwrap();
    for (tool, expected_suffix) in [
        (AiTool::Universal, ".agents/skills/bifrost"),
        (AiTool::ClaudeCode, ".claude/skills/bifrost"),
        (AiTool::Codex, ".codex/skills/bifrost"),
        (AiTool::Trae, ".trae/skills/bifrost"),
        (AiTool::Cursor, ".cursor/skills/bifrost"),
        (AiTool::OpenCode, ".opencode/skills/bifrost"),
    ] {
        let resolved = resolve_target_dirs_with_base(&tool, &None, true, || temp_dir.path().into());
        assert_eq!(resolved, vec![temp_dir.path().join(expected_suffix)]);
    }
}

#[test]
fn resolve_target_dirs_uses_env_dir_for_global_installs() {
    let env_dir = PathBuf::from("/tmp/env-skill-dir");
    let dirs = resolve_target_dirs_with_base_and_env(
        &AiTool::Universal,
        &None,
        false,
        || PathBuf::from("/tmp/project"),
        Some(env_dir.clone()),
    );
    assert_eq!(dirs, vec![env_dir]);
}

#[test]
fn resolve_target_dirs_keeps_explicit_targets_ahead_of_env_dir() {
    let custom = PathBuf::from("/tmp/custom-dir");
    let env_dir = Some(PathBuf::from("/tmp/env-skill-dir"));
    let dirs = resolve_target_dirs_with_base_and_env(
        &AiTool::Universal,
        &Some(custom.clone()),
        false,
        || PathBuf::from("/tmp/project"),
        env_dir.clone(),
    );
    assert_eq!(dirs, vec![custom]);

    let project = PathBuf::from("/tmp/project");
    let dirs = resolve_target_dirs_with_base_and_env(
        &AiTool::Universal,
        &None,
        true,
        || project.clone(),
        env_dir,
    );
    assert_eq!(dirs, AiTool::Universal.project_local_dirs(&project));
}

#[test]
fn skill_target_dir_routes_primary_and_sibling_skills() {
    let base = PathBuf::from("/home/user/.agents/skills/bifrost");
    assert_eq!(skill_target_dir(&base, "bifrost"), base);
    assert_eq!(
        skill_target_dir(&base, "bifrost-browser-use"),
        PathBuf::from("/home/user/.agents/skills/bifrost-browser-use")
    );
    assert_eq!(
        skill_target_dir(&base, "bifrost-computer-use"),
        PathBuf::from("/home/user/.agents/skills/bifrost-computer-use")
    );
}

#[test]
fn remote_tree_path_validation_rejects_traversal_and_malformed_paths() {
    assert_eq!(
        parse_remote_skill_tree_path("skills/bifrost/SKILL.md").unwrap(),
        Some(("bifrost".to_string(), "SKILL.md".to_string()))
    );
    assert_eq!(
        parse_remote_skill_tree_path("skills/bifrost/references/remote-invoke.md").unwrap(),
        Some((
            "bifrost".to_string(),
            "references/remote-invoke.md".to_string()
        ))
    );
    assert_eq!(parse_remote_skill_tree_path("README.md").unwrap(), None);
    assert_eq!(
        parse_remote_skill_tree_path("skills/.DS_Store").unwrap(),
        None
    );
    assert_eq!(
        parse_remote_skill_tree_path("skills/bifrost/.hidden").unwrap(),
        None
    );

    for malicious in [
        "skills/../etc/passwd",
        "skills/bifrost/../../evil.md",
        "skills//bifrost/SKILL.md",
        "skills/bifrost\\SKILL.md",
        "skills/bifrost/./SKILL.md",
        "skills/bifrost/",
        "skills/C:/SKILL.md",
    ] {
        assert!(
            parse_remote_skill_tree_path(malicious).is_err(),
            "malicious path should be rejected: {malicious}"
        );
    }
}

#[test]
fn extract_remote_skill_entries_validates_tree_completeness_and_safety() {
    let valid_tree = GitTreeResponse {
        truncated: false,
        tree: vec![
            GitTreeEntry {
                path: "README.md".to_string(),
                entry_type: "blob".to_string(),
            },
            GitTreeEntry {
                path: "skills/bifrost".to_string(),
                entry_type: "tree".to_string(),
            },
            GitTreeEntry {
                path: "skills/bifrost/SKILL.md".to_string(),
                entry_type: "blob".to_string(),
            },
            GitTreeEntry {
                path: "skills/bifrost/references/remote-automation.md".to_string(),
                entry_type: "blob".to_string(),
            },
            GitTreeEntry {
                path: "skills/bifrost-browser-use/SKILL.md".to_string(),
                entry_type: "blob".to_string(),
            },
        ],
    };
    let entries = extract_remote_skill_entries(&valid_tree).unwrap();
    assert_eq!(
        entries,
        vec![
            ("bifrost".to_string(), "SKILL.md".to_string()),
            (
                "bifrost".to_string(),
                "references/remote-automation.md".to_string()
            ),
            ("bifrost-browser-use".to_string(), "SKILL.md".to_string()),
        ]
    );

    let truncated_tree = GitTreeResponse {
        truncated: true,
        tree: valid_tree.tree.clone(),
    };
    assert!(extract_remote_skill_entries(&truncated_tree).is_err());

    let missing_entry_md = GitTreeResponse {
        truncated: false,
        tree: vec![GitTreeEntry {
            path: "skills/bifrost/references/only.md".to_string(),
            entry_type: "blob".to_string(),
        }],
    };
    assert!(extract_remote_skill_entries(&missing_entry_md).is_err());

    let traversal_tree = GitTreeResponse {
        truncated: false,
        tree: vec![
            GitTreeEntry {
                path: "skills/bifrost/SKILL.md".to_string(),
                entry_type: "blob".to_string(),
            },
            GitTreeEntry {
                path: "skills/bifrost/../escape.md".to_string(),
                entry_type: "blob".to_string(),
            },
        ],
    };
    assert!(extract_remote_skill_entries(&traversal_tree).is_err());
}

#[test]
fn install_skill_releases_all_three_skills_prunes_stale_cleans_legacy_and_registers_mcp() {
    let _guard = INSTALL_SKILL_ENV_LOCK.lock().unwrap();
    let old_src = std::env::var_os("BIFROST_INSTALL_SKILL_SOURCE");
    let old_home = std::env::var_os(bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV);
    std::env::set_var("BIFROST_INSTALL_SKILL_SOURCE", "embedded");

    let temp_dir = TempDir::new().unwrap();
    std::env::set_var(
        bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV,
        temp_dir.path().as_os_str(),
    );

    let skills_root = temp_dir.path().join(".agents").join("skills");
    let primary_dir = skills_root.join("bifrost");
    let legacy_remote_dir = skills_root.join("bifrost-remote");
    fs::create_dir_all(temp_dir.path().join(".codex")).unwrap();

    fs::create_dir_all(primary_dir.join("references")).unwrap();
    fs::write(primary_dir.join("SKILL.md"), "stale-entry").unwrap();
    fs::write(primary_dir.join("references/obsolete.md"), "stale-ref").unwrap();

    fs::create_dir_all(&legacy_remote_dir).unwrap();
    fs::write(
        legacy_remote_dir.join("SKILL.md"),
        "---\nname: \"bifrost-remote\"\ndescription: old\n---\n",
    )
    .unwrap();

    let result = handle_install_skill_with_options(
        Some("universal".to_string()),
        Some(primary_dir.clone()),
        false,
        true,
        true,
    );

    match old_src {
        Some(v) => std::env::set_var("BIFROST_INSTALL_SKILL_SOURCE", v),
        None => std::env::remove_var("BIFROST_INSTALL_SKILL_SOURCE"),
    }
    match old_home {
        Some(v) => std::env::set_var(bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV, v),
        None => std::env::remove_var(bifrost_automation::agent_mcp::AGENT_HOME_DIR_ENV),
    }

    result.unwrap();

    let entry = fs::read_to_string(primary_dir.join("SKILL.md")).unwrap();
    assert!(entry.contains("name: \"bifrost\""));
    assert!(entry.contains("references/remote-automation.md"));

    for rel in [
        "references/proxy-and-rules.md",
        "references/traffic-and-replay.md",
        "references/im-agent-voice.md",
        "references/remote-invoke.md",
        "references/remote-automation.md",
    ] {
        assert!(
            primary_dir.join(rel).is_file(),
            "expected reference file to be installed: {rel}"
        );
    }

    assert!(skills_root.join("bifrost-browser-use/SKILL.md").is_file());
    assert!(skills_root.join("bifrost-computer-use/SKILL.md").is_file());
    assert!(!primary_dir.join("references/obsolete.md").exists());
    assert!(!legacy_remote_dir.exists());

    // --with-mcp registered Codex in isolated HOME cleanly.
    let codex_toml = fs::read_to_string(temp_dir.path().join(".codex/config.toml")).unwrap();
    assert!(codex_toml.contains("[mcp_servers.bifrost]"));
}

#[test]
fn cleanup_legacy_remote_preserves_unrelated_user_directory() {
    let temp_dir = TempDir::new().unwrap();
    let skills_root = temp_dir.path().join(".agents").join("skills");
    let primary_dir = skills_root.join("bifrost");
    let unrelated_dir = skills_root.join("bifrost-remote");
    fs::create_dir_all(&unrelated_dir).unwrap();
    fs::write(
        unrelated_dir.join("SKILL.md"),
        "---\nname: \"custom-user-skill\"\n---\nkeep me\n",
    )
    .unwrap();

    cleanup_legacy_remote_skill_dir(&primary_dir, &SkillBundle::from_embedded(), false);

    assert!(
        unrelated_dir.join("SKILL.md").is_file(),
        "unrelated directory must never be deleted"
    );
}

#[test]
fn download_skill_bundle_uses_embedded_when_requested() {
    let _guard = INSTALL_SKILL_ENV_LOCK.lock().unwrap();
    let old = std::env::var("BIFROST_INSTALL_SKILL_SOURCE").ok();
    std::env::set_var("BIFROST_INSTALL_SKILL_SOURCE", "embedded");

    let bundle = download_skill_bundle().unwrap();
    assert!(!bundle.files.is_empty());

    if let Some(old) = old {
        std::env::set_var("BIFROST_INSTALL_SKILL_SOURCE", old);
    } else {
        std::env::remove_var("BIFROST_INSTALL_SKILL_SOURCE");
    }
}

#[test]
fn finish_bundle_download_attempt_covers_fallback_and_validation_paths() {
    let timeout = Duration::from_secs(45);
    let embedded = SkillBundle::from_embedded();

    let fallback = finish_bundle_download_attempt(
        timeout,
        Ok(Err(SkillDownloadError::Other(
            "offline fixture".to_string(),
        ))),
    )
    .unwrap();
    assert_eq!(fallback, embedded);

    let rate_limited_fallback = finish_bundle_download_attempt(
        timeout,
        Ok(Err(SkillDownloadError::RateLimited(
            "GitHub API returned 403 Forbidden (x-ratelimit-remaining: 0)".to_string(),
        ))),
    )
    .unwrap();
    assert_eq!(rate_limited_fallback, embedded);

    let timeout_fallback =
        finish_bundle_download_attempt(timeout, Err(mpsc::RecvTimeoutError::Timeout)).unwrap();
    assert_eq!(timeout_fallback, embedded);

    let disconnected_fallback =
        finish_bundle_download_attempt(timeout, Err(mpsc::RecvTimeoutError::Disconnected)).unwrap();
    assert_eq!(disconnected_fallback, embedded);

    let empty_bundle = finish_bundle_download_attempt(timeout, Ok(Ok(Vec::new())))
        .unwrap_err()
        .to_string();
    assert!(empty_bundle.contains("Downloaded skill bundle is empty"));

    let empty_file = finish_bundle_download_attempt(
        timeout,
        Ok(Ok(vec![SkillFile {
            skill_name: "bifrost".to_string(),
            rel_path: "SKILL.md".to_string(),
            content: " \n".to_string(),
        }])),
    )
    .unwrap_err()
    .to_string();
    assert!(empty_file.contains("is empty"));

    let without_frontmatter = vec![SkillFile {
        skill_name: "bifrost".to_string(),
        rel_path: "SKILL.md".to_string(),
        content: "name: bifrost\n".to_string(),
    }];
    let accepted =
        finish_bundle_download_attempt(timeout, Ok(Ok(without_frontmatter.clone()))).unwrap();
    assert_eq!(accepted.files, without_frontmatter);
}

#[test]
fn fetch_remote_skill_bundle_sends_user_agent_retries_stale_token_and_classifies_403() {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{
        atomic::{AtomicU8, Ordering},
        Arc,
    };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    // Mode 0: require User-Agent, reject stale Bearer token with 401, serve tree + raw SKILL.md on unauth retry.
    // Mode 1: return 403 rate-limited with x-ratelimit-remaining: 0.
    // Mode 2: return 403 without x-ratelimit-remaining header.
    // Mode 3: return 500 on tree URL.
    // Mode 4: return invalid JSON on tree URL.
    // Mode 5: return 404 on raw SKILL.md.
    // Mode 6: return whitespace-only raw SKILL.md.
    let mode = Arc::new(AtomicU8::new(0));
    let mode_srv = mode.clone();

    thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let req_line = req.lines().next().unwrap_or("");
            let path = req_line.split_whitespace().nth(1).unwrap_or("/");
            let lower = req.to_ascii_lowercase();
            let has_ua = lower.contains("user-agent: bifrost-cli/");
            let has_stale_auth = lower.contains("authorization: bearer stale-tok");
            let cur_mode = mode_srv.load(Ordering::SeqCst);

            let resp = if !has_ua {
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 10\r\nConnection: close\r\n\r\nMissing UA"
                    .to_string()
            } else if cur_mode == 1 {
                "HTTP/1.1 403 Forbidden\r\nx-ratelimit-remaining: 0\r\nContent-Length: 12\r\nConnection: close\r\n\r\nRate limited"
                    .to_string()
            } else if cur_mode == 2 {
                "HTTP/1.1 403 Forbidden\r\nContent-Length: 9\r\nConnection: close\r\n\r\nForbidden"
                    .to_string()
            } else if cur_mode == 3 && path == "/tree" {
                "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5\r\nConnection: close\r\n\r\nError"
                    .to_string()
            } else if cur_mode == 4 && path == "/tree" {
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 8\r\nConnection: close\r\n\r\n{invalid"
                    .to_string()
            } else if path == "/tree" && has_stale_auth {
                "HTTP/1.1 401 Unauthorized\r\nContent-Length: 12\r\nConnection: close\r\n\r\nBad token!!!"
                    .to_string()
            } else if path == "/tree" {
                let body = r#"{"truncated":false,"tree":[{"path":"skills/bifrost/SKILL.md","type":"blob"}]}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else if path == "/raw/bifrost/SKILL.md" && cur_mode == 5 {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_string()
            } else if path == "/raw/bifrost/SKILL.md" && cur_mode == 6 {
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 3\r\nConnection: close\r\n\r\n   "
                    .to_string()
            } else if path == "/raw/bifrost/SKILL.md" {
                let body = "---\nname: \"bifrost\"\ndescription: \"test\"\n---\n# Test\n";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_string()
            };
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
        }
    });

    let tree_url = format!("http://{addr}/tree");
    let raw_base = format!("http://{addr}/raw");

    // 1. Stale Bearer token gets 401 -> retries without auth (keeping User-Agent) -> downloads bundle!
    let files = fetch_remote_skill_bundle_from(&tree_url, &raw_base, Some("stale-tok"))
        .expect("should succeed after unauthenticated retry with User-Agent");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].skill_name, "bifrost");
    assert_eq!(files[0].rel_path, "SKILL.md");

    // 2. 403 rate limit is classified as RateLimited (with and without x-ratelimit-remaining header).
    mode.store(1, Ordering::SeqCst);
    let err = fetch_remote_skill_bundle_from(&tree_url, &raw_base, None).unwrap_err();
    match err {
        SkillDownloadError::RateLimited(msg) => {
            assert!(msg.contains("403"));
            assert!(msg.contains("x-ratelimit-remaining: 0"));
        }
        other => panic!("expected RateLimited, got {other:?}"),
    }

    mode.store(2, Ordering::SeqCst);
    assert!(matches!(
        fetch_remote_skill_bundle_from(&tree_url, &raw_base, None),
        Err(SkillDownloadError::RateLimited(_))
    ));

    // 3. 500 tree error, invalid tree JSON, 404 raw file, empty raw file, and network error return Other.
    for m in [3u8, 4, 5, 6] {
        mode.store(m, Ordering::SeqCst);
        assert!(matches!(
            fetch_remote_skill_bundle_from(&tree_url, &raw_base, None),
            Err(SkillDownloadError::Other(_))
        ));
    }
    assert!(matches!(
        fetch_remote_skill_bundle_from("http://127.0.0.1:1/tree", "http://127.0.0.1:1/raw", None),
        Err(SkillDownloadError::Other(_))
    ));
    mode.store(0, Ordering::SeqCst);
    assert!(matches!(
        fetch_remote_skill_bundle_from(&tree_url, "http://127.0.0.1:1/raw", None),
        Err(SkillDownloadError::Other(_))
    ));
}

#[test]
fn github_api_token_from_env_prefers_github_token_and_ignores_blank() {
    let _guard = INSTALL_SKILL_ENV_LOCK.lock().unwrap();
    let old_github = std::env::var_os("GITHUB_TOKEN");
    let old_gh = std::env::var_os("GH_TOKEN");

    std::env::set_var("GITHUB_TOKEN", "  ");
    std::env::set_var("GH_TOKEN", "gh_tok_123");
    assert_eq!(github_api_token_from_env().as_deref(), Some("gh_tok_123"));

    std::env::set_var("GITHUB_TOKEN", "github_tok_456");
    assert_eq!(
        github_api_token_from_env().as_deref(),
        Some("github_tok_456")
    );

    std::env::remove_var("GITHUB_TOKEN");
    std::env::remove_var("GH_TOKEN");
    assert_eq!(github_api_token_from_env(), None);

    match old_github {
        Some(v) => std::env::set_var("GITHUB_TOKEN", v),
        None => std::env::remove_var("GITHUB_TOKEN"),
    }
    match old_gh {
        Some(v) => std::env::set_var("GH_TOKEN", v),
        None => std::env::remove_var("GH_TOKEN"),
    }
}

#[test]
fn handle_install_skill_reports_each_target_write_failure() {
    let _guard = INSTALL_SKILL_ENV_LOCK.lock().unwrap();
    let old = std::env::var("BIFROST_INSTALL_SKILL_SOURCE").ok();
    std::env::set_var("BIFROST_INSTALL_SKILL_SOURCE", "embedded");

    let temp_dir = TempDir::new().unwrap();
    let invalid_target = temp_dir.path().join("not-a-directory");
    std::fs::write(&invalid_target, "file blocks create_dir_all").unwrap();

    let result = handle_install_skill(Some("all".to_string()), Some(invalid_target), false, true);

    if let Some(old) = old {
        std::env::set_var("BIFROST_INSTALL_SKILL_SOURCE", old);
    } else {
        std::env::remove_var("BIFROST_INSTALL_SKILL_SOURCE");
    }

    assert!(result.is_ok());
}

#[test]
fn format_io_error_special_cases() {
    use std::io::{Error, ErrorKind};

    let path = Path::new("/tmp/test");
    let err = Error::new(ErrorKind::PermissionDenied, "denied");
    let msg = format_io_error(&err, path, "write file").to_string();
    assert!(msg.contains("Permission denied"));

    let err = Error::new(ErrorKind::NotFound, "missing");
    let msg = format_io_error(&err, path, "read file").to_string();
    assert!(msg.contains("Path not found"));

    let err = Error::new(ErrorKind::AlreadyExists, "exists");
    let msg = format_io_error(&err, path, "create directory").to_string();
    assert!(msg.contains("already exists"));

    let err = Error::other("disk full");
    let msg = format_io_error(&err, path, "write file").to_string();
    assert!(msg.contains("disk may be full"));
}
