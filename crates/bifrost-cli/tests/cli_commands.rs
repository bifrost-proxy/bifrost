use std::fs;

use bifrost_cli::cli::{
    AiAsrCommands, AiAsrTaskCommands, AiAsrTaskDailyCommands, AiCommands, AiVoiceCommands,
    AiVoiceWakeBindingCommands, AiVoiceWakeCommands, AiVoiceWakeListenerCommands, CaCommands, Cli,
    CliProxyCommands, CliProxyShellArg, Commands, RemoteCommands, RemoteFileCommands,
    SettingCommands, SyncCommands,
};
use bifrost_cli::commands::handle_install_skill;
use bifrost_storage::DEFAULT_REMOTE_BASE_URL;
use clap::{CommandFactory, Parser};
use clap_complete::{generate, Shell};

fn run_help(args: &[&str]) -> String {
    let mut argv = Vec::with_capacity(args.len() + 2);
    argv.push("bifrost");
    argv.extend(args.iter().copied());
    argv.push("--help");

    let mut cmd = Cli::command();
    match cmd.try_get_matches_from_mut(argv) {
        Ok(_) => String::new(),
        Err(err) => err.render().ansi().to_string(),
    }
}

fn generate_completions(shell: Shell) -> String {
    let mut cmd = Cli::command();
    let mut buf = Vec::new();
    generate(shell, &mut cmd, "bifrost", &mut buf);
    String::from_utf8(buf).expect("completion output should be utf-8")
}

#[cfg(target_os = "macos")]
#[test]
fn system_proxy_status_reports_recovery_policy_without_mutating_proxy() {
    let data_dir = tempfile::tempdir().expect("temporary Bifrost data dir");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_bifrost"))
        .args(["system-proxy", "status"])
        .env("BIFROST_DATA_DIR", data_dir.path())
        .output()
        .expect("run system proxy status");

    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Supported: true"), "stdout: {stdout}");
    assert!(stdout.contains("Recovery policy:"), "stdout: {stdout}");
}

#[test]
fn metrics_subcommands_parse() {
    let help = run_help(&["metrics"]);
    assert!(
        help.contains("summary"),
        "metrics help should contain summary"
    );
    assert!(help.contains("apps"), "metrics help should contain apps");
    assert!(help.contains("hosts"), "metrics help should contain hosts");
    assert!(
        help.contains("history"),
        "metrics help should contain history"
    );
}

#[test]
fn sync_subcommands_parse() {
    let help = run_help(&["sync"]);
    assert!(help.contains("status"), "sync help should contain status");
    assert!(help.contains("login"), "sync help should contain login");
    assert!(help.contains("logout"), "sync help should contain logout");
    assert!(help.contains("run"), "sync help should contain run");
    assert!(help.contains("config"), "sync help should contain config");
}

#[test]
fn ai_asr_commands_parse() {
    let help = run_help(&["ai", "asr"]);
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        assert!(help.contains("start"), "ai asr help should contain start");
        assert!(help.contains("stop"), "ai asr help should contain stop");
        assert!(
            help.contains("stream-file"),
            "ai asr help should contain stream-file"
        );
        assert!(help.contains("task"), "ai asr help should contain task");
    } else {
        assert!(
            !help.contains("stream-file"),
            "ai asr help should hide local ASR commands on unsupported platforms"
        );
    }

    let cli = Cli::try_parse_from([
        "bifrost",
        "ai",
        "asr",
        "stream-file",
        "/tmp/input.wav",
        "--language",
        "chinese",
    ])
    .expect("ai asr stream-file should parse");

    match cli.command.expect("command should exist") {
        Commands::Ai {
            action: AiCommands::Asr { action },
        } => match action {
            AiAsrCommands::StreamFile {
                audio, language, ..
            } => {
                assert_eq!(audio, std::path::PathBuf::from("/tmp/input.wav"));
                assert_eq!(language, "chinese");
            }
            _ => panic!("unexpected ai asr action"),
        },
        _ => panic!("unexpected command"),
    }

    let cli = Cli::try_parse_from([
        "bifrost",
        "ai",
        "asr",
        "task",
        "daily",
        "show",
        "task-123",
        "2026-05-17",
        "--output",
        "/tmp/asr-day.md",
    ])
    .expect("ai asr task daily show should parse");

    match cli.command.expect("command should exist") {
        Commands::Ai {
            action: AiCommands::Asr { action },
        } => match action {
            AiAsrCommands::Task {
                action:
                    AiAsrTaskCommands::Daily {
                        action:
                            AiAsrTaskDailyCommands::Show {
                                first,
                                second,
                                task,
                                output,
                                json,
                            },
                    },
            } => {
                assert_eq!(first, "task-123");
                assert_eq!(second.as_deref(), Some("2026-05-17"));
                assert!(task.is_none());
                assert_eq!(output, Some(std::path::PathBuf::from("/tmp/asr-day.md")));
                assert!(!json);
            }
            _ => panic!("unexpected ai asr task action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn ai_voice_wake_commands_parse() {
    let help = run_help(&["ai", "voice", "wake"]);
    assert!(
        help.contains("status"),
        "voice wake help should contain status"
    );
    assert!(
        help.contains("profile"),
        "voice wake help should contain profile"
    );
    assert!(
        help.contains("binding"),
        "voice wake help should contain binding"
    );
    assert!(
        help.contains("listener"),
        "voice wake help should contain listener"
    );
    assert!(
        help.contains("bind-audio"),
        "voice wake help should contain bind-audio"
    );
    assert!(
        help.contains("trigger"),
        "voice wake help should contain trigger"
    );

    let cli = Cli::try_parse_from([
        "bifrost",
        "ai",
        "voice",
        "wake",
        "binding",
        "add",
        "--phrase",
        "打开录音",
        "--profile",
        "wake_profile_eden",
        "--key",
        "space",
        "--modifiers",
        "cmd,shift",
    ])
    .expect("voice wake binding add should parse");

    match cli.command.expect("command should exist") {
        Commands::Ai {
            action: AiCommands::Voice { action },
        } => match action {
            AiVoiceCommands::Wake {
                action:
                    AiVoiceWakeCommands::Binding {
                        action:
                            AiVoiceWakeBindingCommands::Add {
                                phrase,
                                profile,
                                key,
                                modifiers,
                                ..
                            },
                    },
            } => {
                assert_eq!(phrase, "打开录音");
                assert_eq!(profile, "wake_profile_eden");
                assert_eq!(key, "space");
                assert_eq!(modifiers, vec!["cmd".to_string(), "shift".to_string()]);
            }
            _ => panic!("unexpected ai voice wake action"),
        },
        _ => panic!("unexpected command"),
    }

    let cli = Cli::try_parse_from([
        "bifrost",
        "ai",
        "voice",
        "wake",
        "bind-audio",
        "/tmp/wake.wav",
        "--voiceprint-profile-id",
        "speaker_eden",
        "--phrase",
        "打开录音",
        "--key",
        "space",
        "--modifiers",
        "cmd,shift",
        "--profile-id",
        "wake_profile_eden",
        "--binding-id",
        "wake_binding_eden",
    ])
    .expect("voice wake bind-audio should parse");

    match cli.command.expect("command should exist") {
        Commands::Ai {
            action: AiCommands::Voice { action },
        } => match action {
            AiVoiceCommands::Wake {
                action:
                    AiVoiceWakeCommands::BindAudio {
                        audio,
                        voiceprint_profile_id,
                        phrase,
                        key,
                        modifiers,
                        profile_id,
                        binding_id,
                        ..
                    },
            } => {
                assert_eq!(audio, std::path::PathBuf::from("/tmp/wake.wav"));
                assert_eq!(voiceprint_profile_id, "speaker_eden");
                assert_eq!(phrase, "打开录音");
                assert_eq!(key.as_deref(), Some("space"));
                assert_eq!(modifiers, vec!["cmd".to_string(), "shift".to_string()]);
                assert_eq!(profile_id.as_deref(), Some("wake_profile_eden"));
                assert_eq!(binding_id.as_deref(), Some("wake_binding_eden"));
            }
            _ => panic!("unexpected ai voice wake bind-audio action"),
        },
        _ => panic!("unexpected command"),
    }

    let cli = Cli::try_parse_from([
        "bifrost",
        "ai",
        "voice",
        "wake",
        "listener",
        "start",
        "--device",
        ":2",
        "--dry-run",
        "--chunk-ms",
        "2500",
        "--json",
    ])
    .expect("voice wake listener start should parse");

    match cli.command.expect("command should exist") {
        Commands::Ai {
            action: AiCommands::Voice { action },
        } => match action {
            AiVoiceCommands::Wake {
                action: AiVoiceWakeCommands::Listener { action },
            } => match action {
                AiVoiceWakeListenerCommands::Start {
                    source,
                    device,
                    chunk_ms,
                    dry_run,
                    json,
                    ..
                } => {
                    assert_eq!(source, "mic");
                    assert_eq!(device.as_deref(), Some(":2"));
                    assert_eq!(chunk_ms, Some(2500));
                    assert!(dry_run);
                    assert!(json);
                }
                _ => panic!("unexpected voice wake listener action"),
            },
            _ => panic!("unexpected ai voice wake listener action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn sync_config_options_parse() {
    let help = run_help(&["sync", "config"]);
    assert!(
        help.contains("--enabled"),
        "sync config should have --enabled"
    );
    assert!(
        help.contains("--auto-sync"),
        "sync config should have --auto-sync"
    );
    assert!(
        help.contains("--remote-url"),
        "sync config should have --remote-url"
    );
}

#[test]
fn sync_login_direct_options_parse() {
    let help = run_help(&["sync", "login"]);
    let token_login_url = format!("{}/v4/sso/token-login", DEFAULT_REMOTE_BASE_URL.as_str());
    assert!(help.contains("--token"), "sync login should have --token");
    assert!(help.contains("--url"), "sync login should have --url");
    assert!(
        help.contains(&token_login_url),
        "sync login help should explain where to get a token"
    );

    let cli = Cli::try_parse_from(["bifrost", "sync", "login", "--token", "ci-token"])
        .expect("sync login token-only options should parse");

    match cli.command {
        Some(Commands::Sync {
            action:
                SyncCommands::Login {
                    token: Some(token),
                    url: None,
                },
        }) => {
            assert_eq!(token, "ci-token");
        }
        _ => panic!("expected sync login token-only command"),
    }

    let cli = Cli::try_parse_from(["bifrost", "sync", "login", "--token"])
        .expect("sync login missing token value should reach business validation");

    match cli.command {
        Some(Commands::Sync {
            action:
                SyncCommands::Login {
                    token: Some(token),
                    url: None,
                },
        }) => {
            assert_eq!(token, "");
        }
        _ => panic!("expected sync login command with empty token placeholder"),
    }

    let cli = Cli::try_parse_from([
        "bifrost",
        "sync",
        "login",
        "--token",
        "--url",
        "https://relay.example.test/",
    ])
    .expect("sync login missing token value should still parse following url");

    match cli.command {
        Some(Commands::Sync {
            action:
                SyncCommands::Login {
                    token: Some(token),
                    url: Some(url),
                },
        }) => {
            assert_eq!(token, "");
            assert_eq!(url, "https://relay.example.test/");
        }
        _ => panic!("expected sync login command with empty token and custom url"),
    }

    let cli = Cli::try_parse_from([
        "bifrost",
        "sync",
        "login",
        "--token",
        "ci-token",
        "--url",
        DEFAULT_REMOTE_BASE_URL.as_str(),
    ])
    .expect("sync login direct options should parse");

    match cli.command {
        Some(Commands::Sync {
            action:
                SyncCommands::Login {
                    token: Some(token),
                    url: Some(url),
                },
        }) => {
            assert_eq!(token, "ci-token");
            assert_eq!(url, DEFAULT_REMOTE_BASE_URL.as_str());
        }
        _ => panic!("expected sync login command"),
    }
}

#[test]
fn top_level_login_options_parse_like_sync_login() {
    let help = run_help(&["login"]);
    let token_login_url = format!("{}/v4/sso/token-login", DEFAULT_REMOTE_BASE_URL.as_str());
    assert!(help.contains("--token"), "login should have --token");
    assert!(help.contains("--url"), "login should have --url");
    assert!(
        help.contains("Equivalent to `bifrost sync login`"),
        "login help should explain sync login equivalence"
    );
    assert!(
        help.contains(&token_login_url),
        "login help should explain where to get a token"
    );

    let cli = Cli::try_parse_from(["bifrost", "login", "--token", "ci-token"])
        .expect("top-level login token-only options should parse");

    match cli.command {
        Some(Commands::Login {
            token: Some(token),
            url: None,
        }) => {
            assert_eq!(token, "ci-token");
        }
        _ => panic!("expected top-level login token-only command"),
    }

    let cli = Cli::try_parse_from(["bifrost", "login", "--token"])
        .expect("top-level login missing token value should reach business validation");

    match cli.command {
        Some(Commands::Login {
            token: Some(token),
            url: None,
        }) => {
            assert_eq!(token, "");
        }
        _ => panic!("expected top-level login command with empty token placeholder"),
    }

    let cli = Cli::try_parse_from([
        "bifrost",
        "login",
        "--token",
        "--url",
        "https://relay.example.test/",
    ])
    .expect("top-level login missing token value should still parse following url");

    match cli.command {
        Some(Commands::Login {
            token: Some(token),
            url: Some(url),
        }) => {
            assert_eq!(token, "");
            assert_eq!(url, "https://relay.example.test/");
        }
        _ => panic!("expected top-level login command with empty token and custom url"),
    }

    let cli = Cli::try_parse_from([
        "bifrost",
        "login",
        "--token",
        "ci-token",
        "--url",
        DEFAULT_REMOTE_BASE_URL.as_str(),
    ])
    .expect("top-level login direct options should parse");

    match cli.command {
        Some(Commands::Login {
            token: Some(token),
            url: Some(url),
        }) => {
            assert_eq!(token, "ci-token");
            assert_eq!(url, DEFAULT_REMOTE_BASE_URL.as_str());
        }
        _ => panic!("expected top-level login command"),
    }
}

#[test]
fn remote_connect_help_explains_one_time_pairing() {
    let help = run_help(&["remote", "conn", "up"]);
    assert!(
        help.contains("one-time"),
        "remote conn up help should mention one-time pair code usage"
    );
    assert!(
        help.contains("remote conn status"),
        "remote conn up help should direct users to remote conn status after pairing"
    );
    assert!(
        help.contains("--ssh-key"),
        "remote conn up help should document --ssh-key"
    );
}

#[test]
fn remote_status_help_explains_reusing_existing_authorization() {
    let help = run_help(&["remote", "conn", "status"]);
    assert!(
        help.contains("saved authorization") || help.contains("reusable authorization"),
        "remote conn status help should explain that existing authorization can be reused"
    );
    assert!(
        help.contains("remote conn up"),
        "remote conn status help should reference remote conn up as the initial pairing step"
    );
}

#[test]
fn remote_command_exec_help_lists_shell_exec_options() {
    let help = run_help(&["remote", "exec"]);
    assert!(
        help.contains("--cwd"),
        "remote exec help should contain --cwd"
    );
    assert!(
        help.contains("--env"),
        "remote exec help should contain --env"
    );
    assert!(
        help.contains("--timeout-ms"),
        "remote exec help should contain --timeout-ms"
    );
    assert!(
        help.contains("--shell-text"),
        "remote exec help should contain --shell-text"
    );
}

#[test]
fn remote_command_exec_parses_shell_text_mode() {
    let cli = Cli::try_parse_from([
        "bifrost",
        "remote",
        "exec",
        "--cwd",
        "/srv/api",
        "--env",
        "NODE_ENV=production",
        "--env",
        "REGION=sg",
        "--timeout-ms",
        "600000",
        "--shell-text",
        "printf hello",
    ])
    .expect("remote exec --shell-text should parse");

    match cli.command.expect("command should exist") {
        Commands::Remote { action, .. } => match action {
            RemoteCommands::Exec(exec) => {
                let exec = exec.as_ref();
                assert_eq!(exec.cwd.as_deref(), Some("/srv/api"));
                assert_eq!(exec.timeout_ms, Some(600000));
                assert_eq!(exec.shell_text.as_deref(), Some("printf hello"));
                assert!(exec.argv.is_empty());
                assert_eq!(
                    exec.env,
                    vec![
                        ("NODE_ENV".to_string(), "production".to_string()),
                        ("REGION".to_string(), "sg".to_string())
                    ]
                );
            }
            _ => panic!("unexpected remote action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn remote_command_exec_parses_argv_after_double_dash() {
    let cli = Cli::try_parse_from([
        "bifrost",
        "remote",
        "exec",
        "--timeout-ms",
        "5000",
        "--",
        "/bin/echo",
        "hello",
        "--flag",
    ])
    .expect("remote exec argv mode should parse");

    match cli.command.expect("command should exist") {
        Commands::Remote { action, .. } => match action {
            RemoteCommands::Exec(exec) => {
                let exec = exec.as_ref();
                assert_eq!(exec.timeout_ms, Some(5000));
                assert_eq!(exec.shell_text, None);
                assert_eq!(
                    exec.argv,
                    vec![
                        "/bin/echo".to_string(),
                        "hello".to_string(),
                        "--flag".to_string()
                    ]
                );
            }
            _ => panic!("unexpected remote action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn remote_run_parses_script_upload_options_and_args() {
    let cli = Cli::try_parse_from([
        "bifrost",
        "remote",
        "--client-id",
        "devbox",
        "run",
        "--script-file",
        "./q.py",
        "--interpreter",
        "python3",
        "--cwd",
        "/repo",
        "--env",
        "TOKEN=redacted",
        "--timeout-ms",
        "600000",
        "--scratch-name",
        ".bifrost-tmp",
        "--detach",
        "--",
        "--limit",
        "5",
    ])
    .expect("remote run should parse");

    match cli.command.expect("command should exist") {
        Commands::Remote {
            action, client_id, ..
        } => {
            assert_eq!(client_id.as_deref(), Some("devbox"));
            match action {
                RemoteCommands::Run(run) => {
                    let run = run.as_ref();
                    assert_eq!(
                        run.script_file.as_ref().map(|p| p.to_string_lossy()),
                        Some("./q.py".into())
                    );
                    assert_eq!(run.interpreter, "python3");
                    assert_eq!(run.cwd.as_deref(), Some("/repo"));
                    assert_eq!(run.timeout_ms, Some(600000));
                    assert!(run.detach);
                    assert_eq!(run.env, vec![("TOKEN".to_string(), "redacted".to_string())]);
                    assert_eq!(run.args, vec!["--limit".to_string(), "5".to_string()]);
                }
                _ => panic!("unexpected remote action"),
            }
        }
        _ => panic!("unexpected command"),
    }
}

#[test]
fn remote_file_write_parses_from_local_alias() {
    let cli = Cli::try_parse_from([
        "bifrost",
        "remote",
        "file",
        "write",
        "--path",
        "remote.txt",
        "--from-local",
        "/tmp/local.txt",
    ])
    .expect("remote file write --from-local should parse");

    match cli.command.expect("command should exist") {
        Commands::Remote { action, .. } => match action {
            RemoteCommands::File { action } => match action.as_ref() {
                RemoteFileCommands::Write {
                    path,
                    path_flag,
                    content_file,
                    ..
                } => {
                    assert!(path.is_none());
                    assert_eq!(path_flag.as_deref(), Some("remote.txt"));
                    assert_eq!(content_file.as_deref(), Some("/tmp/local.txt"));
                }
                _ => panic!("unexpected remote file action"),
            },
            _ => panic!("unexpected remote action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn remote_file_edit_parses_from_local_edits_file() {
    let cli = Cli::try_parse_from([
        "bifrost",
        "remote",
        "file",
        "edit",
        "remote.txt",
        "--from-local",
        "/tmp/edits.json",
    ])
    .expect("remote file edit --from-local should parse");

    match cli.command.expect("command should exist") {
        Commands::Remote { action, .. } => match action {
            RemoteCommands::File { action } => match action.as_ref() {
                RemoteFileCommands::Edit {
                    path,
                    edits,
                    edits_file,
                    ..
                } => {
                    assert_eq!(path, "remote.txt");
                    assert!(edits.is_none());
                    assert_eq!(edits_file.as_deref(), Some("/tmp/edits.json"));
                }
                _ => panic!("unexpected remote file action"),
            },
            _ => panic!("unexpected remote action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn remote_file_patch_parses_from_local_alias() {
    let cli = Cli::try_parse_from([
        "bifrost",
        "remote",
        "file",
        "patch",
        "--from-local",
        "/tmp/change.patch",
    ])
    .expect("remote file patch --from-local should parse");

    match cli.command.expect("command should exist") {
        Commands::Remote { action, .. } => match action {
            RemoteCommands::File { action } => match action.as_ref() {
                RemoteFileCommands::Patch { patch_file, .. } => {
                    assert_eq!(patch_file.as_deref(), Some("/tmp/change.patch"));
                }
                _ => panic!("unexpected remote file action"),
            },
            _ => panic!("unexpected remote action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn remote_command_exec_rejects_argv_without_double_dash() {
    let err = match Cli::try_parse_from(["bifrost", "remote", "exec", "pwd"]) {
        Ok(_) => panic!("bare argv without `--` should be rejected"),
        Err(err) => err,
    };
    let rendered = err.to_string();

    assert!(
        rendered.contains("unexpected argument 'pwd'"),
        "expected clap to reject bare argv, got: {rendered}"
    );
    assert!(
        rendered.contains("--shell-text"),
        "error should still point users at the explicit shell_text flag: {rendered}"
    );
}

#[test]
fn import_command_parse() {
    let help = run_help(&["import"]);
    assert!(help.contains("file"), "import should require file arg");
    assert!(
        help.contains("detect-only"),
        "import should have --detect-only"
    );
}

#[test]
fn export_subcommands_parse() {
    let help = run_help(&["export"]);
    assert!(
        help.contains("rules"),
        "export should have rules subcommand"
    );
    assert!(
        help.contains("values"),
        "export should have values subcommand"
    );
    assert!(
        help.contains("scripts"),
        "export should have scripts subcommand"
    );
}

#[test]
fn export_rules_options_parse() {
    let help = run_help(&["export", "rules"]);
    assert!(
        help.contains("--description"),
        "export rules should have --description"
    );
    assert!(
        help.contains("--output"),
        "export rules should have --output"
    );
}

#[test]
fn traffic_clear_command_parse() {
    let help = run_help(&["traffic", "clear"]);
    assert!(help.contains("--ids"), "traffic clear should have --ids");
    assert!(help.contains("--yes"), "traffic clear should have --yes");
}

#[test]
fn traffic_secret_redaction_flags_are_not_accepted() {
    for args in [
        vec!["bifrost", "traffic", "get", "42", "--show-secrets"],
        vec!["bifrost", "traffic", "get", "42", "--extract-auth-summary"],
        vec!["bifrost", "traffic", "export", "42", "--show-secrets"],
        vec!["bifrost", "traffic", "export", "42", "--redact"],
        vec!["bifrost", "search", "token", "--show-secrets"],
        vec!["bifrost", "search", "token", "--extract-auth-summary"],
    ] {
        let err = match Cli::try_parse_from(args.clone()) {
            Ok(_) => panic!("old redaction flag must fail for {args:?}"),
            Err(err) => err,
        };
        assert!(
            err.to_string().contains("unexpected argument"),
            "unexpected error for {args:?}: {err}"
        );
    }
}

#[test]
fn traffic_get_export_without_redaction_flags_parse() {
    Cli::try_parse_from([
        "bifrost",
        "traffic",
        "get",
        "42",
        "--request-body",
        "--response-body",
    ])
    .expect("traffic get should parse without redaction flags");

    Cli::try_parse_from(["bifrost", "traffic", "export", "42", "--as", "curl"])
        .expect("traffic export should parse without redaction flags");
}

#[test]
fn remote_traffic_clear_is_not_exposed() {
    let help = run_help(&["remote", "traffic"]);
    assert!(help.contains("list"), "remote traffic should list records");
    assert!(help.contains("get"), "remote traffic should get records");
    assert!(
        help.contains("search"),
        "remote traffic should search records"
    );
    assert!(
        !help.contains("clear"),
        "remote traffic clear is a mutating operation and must not be exposed"
    );
}

#[test]
fn rule_rename_command_parse() {
    let help = run_help(&["rule", "rename"]);
    assert!(help.contains("NAME"), "rule rename should have name arg");
    assert!(
        help.contains("NEW_NAME"),
        "rule rename should have new_name arg"
    );
}

#[test]
fn rule_reorder_command_parse() {
    let help = run_help(&["rule", "reorder"]);
    assert!(
        help.contains("names") || help.contains("NAMES"),
        "rule reorder should have names arg"
    );
}

#[test]
fn script_rename_command_parse() {
    let help = run_help(&["script", "rename"]);
    assert!(
        help.contains("TYPE") || help.contains("type"),
        "script rename should have type arg"
    );
    assert!(
        help.contains("NEW_NAME"),
        "script rename should have new_name arg"
    );
}

#[test]
fn whitelist_mode_command_parse() {
    let help = run_help(&["whitelist", "mode"]);
    assert!(
        help.contains("local_only") || help.contains("access mode"),
        "whitelist mode help should mention modes"
    );
}

#[test]
fn whitelist_pending_command_parse() {
    let help = run_help(&["whitelist"]);
    assert!(
        help.contains("pending"),
        "whitelist should have pending subcommand"
    );
    assert!(
        help.contains("approve"),
        "whitelist should have approve subcommand"
    );
    assert!(
        help.contains("reject"),
        "whitelist should have reject subcommand"
    );
    assert!(
        help.contains("clear-pending"),
        "whitelist should have clear-pending"
    );
    assert!(
        help.contains("add-temporary"),
        "whitelist should have add-temporary"
    );
    assert!(
        help.contains("remove-temporary"),
        "whitelist should have remove-temporary"
    );
}

#[test]
fn config_performance_command_parse() {
    let help = run_help(&["config"]);
    assert!(
        help.contains("performance"),
        "config should have performance subcommand"
    );
    assert!(
        help.contains("websocket"),
        "config should have websocket subcommand"
    );
    assert!(
        help.contains("disconnect-by-app"),
        "config should have disconnect-by-app"
    );
}

#[test]
fn remote_connect_accepts_ssh_key_without_pair_code() {
    let cli = Cli::try_parse_from([
        "bifrost",
        "remote",
        "conn",
        "up",
        "--ssh-key",
        "/tmp/test.bifrost",
    ])
    .expect("remote conn up --ssh-key should parse");

    match cli.command.expect("command should exist") {
        Commands::Remote { action, .. } => match action {
            RemoteCommands::Conn {
                action:
                    bifrost_cli::cli::RemoteConnCommands::Up {
                        pair_code,
                        ssh_key,
                        device_code,
                        label,
                    },
            } => {
                assert_eq!(pair_code, None);
                assert_eq!(ssh_key.as_deref(), Some("/tmp/test.bifrost"));
                assert_eq!(device_code, None);
                assert_eq!(label, None);
            }
            _ => panic!("unexpected remote action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn version_check_command_parse() {
    let help = run_help(&[]);
    assert!(
        help.contains("version-check"),
        "main help should list version-check command"
    );
}

#[test]
fn metrics_command_listed_in_help() {
    let help = run_help(&[]);
    assert!(
        help.contains("metrics"),
        "main help should list metrics command"
    );
}

#[test]
fn sync_command_listed_in_help() {
    let help = run_help(&[]);
    assert!(help.contains("sync"), "main help should list sync command");
}

#[test]
fn import_export_commands_listed_in_help() {
    let help = run_help(&[]);
    assert!(
        help.contains("import"),
        "main help should list import command"
    );
    assert!(
        help.contains("export"),
        "main help should list export command"
    );
}

#[test]
fn completions_still_works() {
    let stdout = generate_completions(Shell::Zsh);
    assert!(
        stdout.contains("compdef"),
        "zsh completions should contain compdef"
    );
}

#[test]
fn completions_includes_new_commands() {
    let stdout = get_zsh_completions();
    assert!(
        stdout.contains("metrics"),
        "completions should include metrics"
    );
    assert!(stdout.contains("sync"), "completions should include sync");
    assert!(
        stdout.contains("import"),
        "completions should include import"
    );
    assert!(
        stdout.contains("export"),
        "completions should include export"
    );
    assert!(
        stdout.contains("version-check"),
        "completions should include version-check"
    );
}

#[test]
fn value_parser_completions_for_log_level() {
    let stdout = get_zsh_completions();
    assert!(
        stdout.contains("trace"),
        "completions should contain log level trace"
    );
    assert!(
        stdout.contains("debug"),
        "completions should contain log level debug"
    );
}

#[test]
fn value_parser_completions_for_access_mode() {
    let stdout = get_zsh_completions();
    assert!(
        stdout.contains("local_only"),
        "completions should contain access mode local_only"
    );
    assert!(
        stdout.contains("allow_all"),
        "completions should contain access mode allow_all"
    );
}

#[test]
fn metrics_history_limit_option() {
    let help = run_help(&["metrics", "history"]);
    assert!(
        help.contains("--limit"),
        "metrics history should have --limit option"
    );
}

#[test]
fn export_values_options_parse() {
    let help = run_help(&["export", "values"]);
    assert!(
        help.contains("--description"),
        "export values should have --description"
    );
    assert!(
        help.contains("--output"),
        "export values should have --output"
    );
}

#[test]
fn export_scripts_options_parse() {
    let help = run_help(&["export", "scripts"]);
    assert!(
        help.contains("--description"),
        "export scripts should have --description"
    );
    assert!(
        help.contains("--output"),
        "export scripts should have --output"
    );
}

#[test]
fn whitelist_approve_requires_ip() {
    let help = run_help(&["whitelist", "approve"]);
    assert!(
        help.contains("ip") || help.contains("IP"),
        "whitelist approve should require ip"
    );
}

#[test]
fn config_disconnect_by_app_requires_app() {
    let help = run_help(&["config", "disconnect-by-app"]);
    assert!(
        help.contains("app") || help.contains("APP"),
        "disconnect-by-app should require app"
    );
}

fn get_zsh_completions() -> String {
    generate_completions(Shell::Zsh)
}

#[test]
fn visible_alias_status_st() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("'st:"),
        "completions should include 'st' alias for status"
    );
}

#[test]
fn visible_alias_config_cfg() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("'cfg:"),
        "completions should include 'cfg' alias for config"
    );
}

#[test]
fn visible_alias_system_proxy_sp() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("'sp:"),
        "completions should include 'sp' alias for system-proxy"
    );
}

#[test]
fn visible_alias_whitelist_wl() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("'wl:"),
        "completions should include 'wl' alias for whitelist"
    );
}

#[test]
fn visible_alias_value_val() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("'val:"),
        "completions should include 'val' alias for value"
    );
}

#[test]
fn visible_alias_completions_comp() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("'comp:"),
        "completions should include 'comp' alias for completions"
    );
}

#[test]
fn completions_file_path_hints() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("_files"),
        "completions should contain _files for file path hints"
    );
}

#[test]
fn completions_allow_lan_true_false() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("(true false)"),
        "completions should offer true/false for allow-lan"
    );
}

#[test]
fn completions_script_type_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("request")
            && completions.contains("response")
            && completions.contains("decode"),
        "completions should include script type values"
    );
}

#[test]
fn completions_traffic_list_method_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("GET")
            && completions.contains("POST")
            && completions.contains("DELETE"),
        "completions should include HTTP method values"
    );
}

#[test]
fn completions_traffic_list_protocol_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("https") || completions.contains("HTTPS"),
        "completions should include protocol values"
    );
}

#[test]
fn completions_search_status_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("2xx") && completions.contains("4xx") && completions.contains("5xx"),
        "completions should include status filter values"
    );
}

#[test]
fn completions_config_export_format_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("toml"),
        "completions should include config export format toml"
    );
}

#[test]
fn completions_search_format_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("json-pretty") && completions.contains("compact"),
        "completions should include search output format values"
    );
}

#[test]
fn completions_content_type_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("json") && completions.contains("xml") && completions.contains("html"),
        "completions should include content type filter values"
    );
}

#[test]
fn completions_install_skill_tool_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("claude-code")
            && completions.contains("universal")
            && completions.contains("codex")
            && completions.contains("trae")
            && completions.contains("cursor")
            && completions.contains("opencode")
            && completions.contains("all"),
        "completions should include supported install-skill target values"
    );
}

#[test]
fn completions_config_section_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("tls")
            && completions.contains("traffic")
            && completions.contains("access"),
        "completions should include config section values"
    );
}

#[test]
fn completions_log_output_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("console,file"),
        "completions should include log output combined value"
    );
}

#[test]
fn completions_whitelist_mode_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("interactive") && completions.contains("whitelist"),
        "completions should include whitelist mode values"
    );
}

#[test]
fn completions_traffic_direction_values() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("backward") && completions.contains("forward"),
        "completions should include traffic direction values"
    );
}

#[test]
fn bash_completions_work() {
    let stdout = generate_completions(Shell::Bash);
    assert!(
        stdout.contains("complete") && stdout.contains("bifrost"),
        "bash completions should contain complete and bifrost"
    );
}

#[test]
fn fish_completions_work() {
    let stdout = generate_completions(Shell::Fish);
    assert!(
        stdout.contains("complete") && stdout.contains("bifrost"),
        "fish completions should contain complete and bifrost"
    );
}

#[test]
fn alias_st_works_as_status() {
    let combined = run_help(&["st"]);
    assert!(
        combined.contains("proxy") || combined.contains("status") || combined.contains("TUI"),
        "st alias should work as status command"
    );
}

#[test]
fn alias_cfg_works_as_config() {
    let combined = run_help(&["cfg"]);
    assert!(
        combined.contains("show") && combined.contains("set") && combined.contains("get"),
        "cfg alias should work as config command"
    );
}

#[test]
fn alias_sp_works_as_system_proxy() {
    let combined = run_help(&["sp"]);
    assert!(
        combined.contains("enable") && combined.contains("disable"),
        "sp alias should work as system-proxy command"
    );
}

#[test]
fn cli_proxy_enable_parses_shell_proxy_and_ca_options() {
    let cli = Cli::parse_from([
        "bifrost",
        "cli-proxy",
        "enable",
        "--shell",
        "fish",
        "--host",
        "::1",
        "--port",
        "18888",
        "--no-proxy",
        "localhost,*.local",
        "--ca-file",
        "/tmp/bifrost ca.pem",
        "--ca-dir",
        "/tmp/certs",
    ]);

    match cli.command.expect("command") {
        Commands::CliProxy {
            action:
                CliProxyCommands::Enable {
                    host,
                    port,
                    no_proxy,
                    shell,
                    ca_file,
                    ca_dir,
                },
        } => {
            assert_eq!(host.as_deref(), Some("::1"));
            assert_eq!(port, Some(18888));
            assert_eq!(no_proxy.as_deref(), Some("localhost,*.local"));
            assert!(matches!(shell, Some(CliProxyShellArg::Fish)));
            assert_eq!(ca_file.unwrap().to_string_lossy(), "/tmp/bifrost ca.pem");
            assert_eq!(ca_dir.unwrap().to_string_lossy(), "/tmp/certs");
        }
        _ => panic!("expected cli-proxy enable"),
    }
}

#[test]
fn cli_proxy_disable_parses_shell_override() {
    let cli = Cli::parse_from(["bifrost", "cli-proxy", "disable", "--shell", "powershell"]);
    match cli.command.expect("command") {
        Commands::CliProxy {
            action: CliProxyCommands::Disable { shell },
        } => assert!(matches!(shell, Some(CliProxyShellArg::PowerShell))),
        _ => panic!("expected cli-proxy disable"),
    }
}

#[test]
fn alias_val_works_as_value() {
    let combined = run_help(&["val"]);
    assert!(
        combined.contains("list") && combined.contains("add"),
        "val alias should work as value command"
    );
}

#[test]
fn alias_wl_works_as_whitelist() {
    let combined = run_help(&["wl"]);
    assert!(
        combined.contains("list") && combined.contains("add") && combined.contains("remove"),
        "wl alias should work as whitelist command"
    );
}

#[test]
fn alias_comp_works_as_completions() {
    let cli = Cli::try_parse_from(["bifrost", "comp", "zsh"]).expect("comp alias should parse");
    assert!(
        matches!(cli.command, Some(Commands::Completions { .. })),
        "comp alias should parse as completions command"
    );
}

#[test]
fn install_skill_listed_in_help() {
    let help = run_help(&[]);
    assert!(
        help.contains("install-skill"),
        "main help should list install-skill command"
    );
}

#[test]
fn install_skill_options_parse() {
    let help = run_help(&["install-skill"]);
    assert!(
        help.contains("--tool"),
        "install-skill should have --tool option"
    );
    assert!(
        help.contains("--dir"),
        "install-skill should have --dir option"
    );
    assert!(
        help.contains("--cwd"),
        "install-skill should have --cwd option"
    );
    assert!(
        help.contains("--with-mcp"),
        "install-skill should have --with-mcp option"
    );
    assert!(
        help.contains("--yes"),
        "install-skill should have --yes option"
    );
    for supported in [
        "universal",
        "claude-code",
        "codex",
        "trae",
        "cursor",
        "opencode",
        "all",
    ] {
        assert!(
            help.contains(supported),
            "install-skill help should include supported target {supported}"
        );
        assert!(
            Cli::try_parse_from([
                "bifrost",
                "install-skill",
                "--tool",
                supported,
                "--with-mcp"
            ])
            .is_ok(),
            "install-skill should accept supported target {supported}"
        );
    }
    for unsupported in ["github-copilot", "windsurf"] {
        assert!(
            Cli::try_parse_from(["bifrost", "install-skill", "--tool", unsupported]).is_err(),
            "install-skill should reject unsupported target {unsupported}"
        );
    }
}

#[test]
fn top_level_local_first_automation_and_install_mcp_commands_parse() {
    let help = run_help(&[]);
    for cmd in ["browser", "computer", "repl", "mcp", "install-mcp"] {
        assert!(
            help.contains(cmd),
            "main help should list top-level command '{cmd}'"
        );
    }

    assert!(matches!(
        Cli::try_parse_from(["bifrost", "browser", "status"])
            .expect("parse browser status")
            .command,
        Some(Commands::Browser(_))
    ));
    assert!(matches!(
        Cli::try_parse_from(["bifrost", "browser", "--target", "mac-studio", "tabs"])
            .expect("parse browser --target")
            .command,
        Some(Commands::Browser(_))
    ));
    assert!(matches!(
        Cli::try_parse_from(["bifrost", "computer", "status"])
            .expect("parse computer status")
            .command,
        Some(Commands::Computer(_))
    ));
    assert!(matches!(
        Cli::try_parse_from(["bifrost", "repl", "--docs", "browser"])
            .expect("parse repl --docs")
            .command,
        Some(Commands::Repl(_))
    ));
    assert!(matches!(
        Cli::try_parse_from(["bifrost", "mcp", "--mode", "repl"])
            .expect("parse mcp --mode repl")
            .command,
        Some(Commands::Mcp(_))
    ));
    assert!(matches!(
        Cli::try_parse_from([
            "bifrost",
            "install-mcp",
            "--agent",
            "codex,claude-code",
            "--mode",
            "repl",
            "--dry-run",
            "--json"
        ])
        .expect("parse install-mcp")
        .command,
        Some(Commands::InstallMcp(_))
    ));
    assert!(matches!(
        Cli::try_parse_from(["bifrost", "remote", "setup", "--install-agents", "--json"])
            .expect("parse remote setup --install-agents")
            .command,
        Some(Commands::Remote { .. })
    ));
    assert!(
        Cli::try_parse_from([
            "bifrost",
            "remote",
            "setup",
            "--install-agents",
            "--uninstall-agents"
        ])
        .is_err(),
        "--install-agents and --uninstall-agents must conflict"
    );
}

#[test]
fn install_skill_installs_remote_skill_from_embedded_bundle() {
    let temp = tempfile::tempdir().expect("temp dir");
    let skills_root = temp.path().join("skills");
    let target_dir = skills_root.join("bifrost");
    let legacy_remote_dir = skills_root.join("bifrost-remote");
    fs::create_dir_all(&legacy_remote_dir).expect("seed legacy remote dir");
    fs::write(
        legacy_remote_dir.join("SKILL.md"),
        "---\nname: \"bifrost-remote\"\ndescription: legacy\n---\n",
    )
    .expect("seed legacy remote skill");

    std::env::set_var("BIFROST_INSTALL_SKILL_SOURCE", "embedded");
    handle_install_skill(
        Some("universal".to_string()),
        Some(target_dir.clone()),
        false,
        true,
    )
    .expect("install-skill should succeed");
    std::env::remove_var("BIFROST_INSTALL_SKILL_SOURCE");

    let primary_skill = target_dir.join("SKILL.md");
    let remote_ref = target_dir.join("references").join("remote-invoke.md");
    let automation_ref = target_dir.join("references").join("remote-automation.md");

    assert!(
        primary_skill.exists(),
        "main bifrost skill should be installed"
    );
    assert!(
        remote_ref.exists(),
        "remote-invoke reference should be installed under bifrost/references/"
    );
    assert!(
        automation_ref.exists(),
        "remote-automation reference should be installed under bifrost/references/"
    );
    assert!(
        skills_root
            .join("bifrost-browser-use")
            .join("SKILL.md")
            .exists(),
        "dedicated bifrost-browser-use skill should be installed alongside bifrost"
    );
    assert!(
        skills_root
            .join("bifrost-computer-use")
            .join("SKILL.md")
            .exists(),
        "dedicated bifrost-computer-use skill should be installed alongside bifrost"
    );
    assert!(
        !legacy_remote_dir.exists(),
        "legacy bifrost-remote sibling directory should be removed"
    );

    let primary_content = fs::read_to_string(primary_skill).expect("primary skill content");
    assert!(primary_content.contains("name: \"bifrost\""));
    assert!(primary_content.contains("references/remote-invoke.md"));
    assert!(primary_content.contains("references/remote-automation.md"));

    let remote_content = fs::read_to_string(remote_ref).expect("remote reference content");
    // Current namespace: `bifrost setting shell ...`. The doc is kept lean
    // and should describe the current command surface, not legacy aliases.
    assert!(remote_content.contains("bifrost setting shell profile add"));
    assert!(remote_content.contains("bifrost setting shell policy add"));
    assert!(!remote_content.contains("deprecated"));
    assert!(!remote_content.contains("old `bifrost remote"));
    // Access mode vocabulary must stay stable for doc consumers.
    assert!(remote_content.contains("query"));
    assert!(remote_content.contains("selected"));
    assert!(remote_content.contains("all"));
    // Bifrost remote file-API guidance (core value of the rewrite).
    assert!(remote_content.contains("bifrost remote file"));
    assert!(remote_content.contains("FileAccessPolicy"));
    // Relay TLS trust guidance must be present in the installed remote skill.
    assert!(remote_content.contains("BIFROST_REMOTE_RELAY_CA_BUNDLE"));
    assert!(remote_content.contains("BIFROST_REMOTE_UNSAFE_SSL"));
    assert!(remote_content.contains("remote relay HTTP/SSE client"));
    // `traffic.clear` is mutating and must not be advertised by the installed
    // remote skill.
    assert!(!remote_content.contains("traffic.clear"));
    assert!(remote_content.contains("remote traffic {list,get,search}"));

    let automation_content =
        fs::read_to_string(automation_ref).expect("remote automation reference content");
    assert!(automation_content.contains("bifrost remote doctor"));
    assert!(automation_content.contains("bifrost remote setup"));
    assert!(automation_content.contains("bifrost remote repl"));
    assert!(automation_content.contains("bifrost remote mcp"));
}

#[test]
fn main_help_points_to_quick_start_for_shortcuts() {
    let combined = run_help(&[]);
    assert!(
        !combined.contains("COMMAND SHORTCUTS"),
        "main help should keep shortcuts in docs instead of the old long section"
    );
    assert!(
        combined.contains("docs/cli-quick-start.md"),
        "main help should link to the quick start doc that lists shortcuts"
    );
}

#[test]
fn all_subcommands_have_about() {
    let help = run_help(&[]);
    for cmd in &[
        "start",
        "stop",
        "status",
        "rule",
        "group",
        "port",
        "ca",
        "whitelist",
        "system-proxy",
        "value",
        "script",
        "upgrade",
        "config",
        "traffic",
        "search",
        "completions",
        "metrics",
        "sync",
        "import",
        "export",
        "version-check",
        "install-skill",
    ] {
        assert!(
            help.contains(cmd),
            "main help should list '{}' command",
            cmd
        );
    }
}

#[test]
fn group_rule_subcommands_parse() {
    let help = run_help(&["group", "rule"]);
    for sub in &[
        "list", "show", "add", "update", "delete", "enable", "disable",
    ] {
        assert!(
            help.contains(sub),
            "group rule help should contain '{}' subcommand",
            sub
        );
    }
}

#[test]
fn ca_subcommands_parse() {
    let help = run_help(&["ca"]);
    for sub in &["install", "generate", "export", "info"] {
        assert!(
            help.contains(sub),
            "ca help should contain '{}' subcommand",
            sub
        );
    }
}

#[test]
fn ca_install_mobile_options_parse() {
    let help = run_help(&["ca", "install"]);
    assert!(
        help.contains("--mobile"),
        "ca install help should contain --mobile"
    );
    assert!(
        help.contains("--device"),
        "ca install help should contain --device"
    );
    assert!(
        help.contains("--yes"),
        "ca install help should contain --yes"
    );

    let cli = Cli::try_parse_from([
        "bifrost",
        "ca",
        "install",
        "--mobile",
        "--device",
        "android-1",
        "--yes",
    ])
    .expect("ca install --mobile should parse");

    match cli.command.expect("command should exist") {
        Commands::Ca {
            action:
                CaCommands::Install {
                    mobile,
                    ios,
                    configurator,
                    device,
                    yes,
                },
        } => {
            assert!(mobile);
            assert!(!ios);
            assert!(!configurator);
            assert_eq!(device.as_deref(), Some("android-1"));
            assert!(yes);
        }
        _ => panic!("unexpected command"),
    }

    let ios_cli = Cli::try_parse_from(["bifrost", "ca", "install", "--ios", "--configurator"])
        .expect("ca install --ios --configurator should parse");
    match ios_cli.command.expect("command should exist") {
        Commands::Ca {
            action:
                CaCommands::Install {
                    mobile,
                    ios,
                    configurator,
                    device,
                    yes,
                },
        } => {
            assert!(!mobile);
            assert!(ios);
            assert!(configurator);
            assert!(device.is_none());
            assert!(!yes);
        }
        _ => panic!("unexpected command"),
    }
}

#[test]
fn rule_subcommands_complete_list() {
    let help = run_help(&["rule"]);
    for sub in &[
        "list", "active", "add", "update", "delete", "enable", "disable", "show", "rename",
        "reorder",
    ] {
        assert!(
            help.contains(sub),
            "rule help should contain '{}' subcommand",
            sub
        );
    }
}

#[test]
fn script_subcommands_complete_list() {
    let help = run_help(&["script"]);
    for sub in &["list", "add", "update", "delete", "show", "run", "rename"] {
        assert!(
            help.contains(sub),
            "script help should contain '{}' subcommand",
            sub
        );
    }
}

#[test]
fn value_subcommands_complete_list() {
    let help = run_help(&["value"]);
    for sub in &["list", "show", "add", "update", "delete", "import"] {
        assert!(
            help.contains(sub),
            "value help should contain '{}' subcommand",
            sub
        );
    }
}

#[test]
fn config_subcommands_complete_list() {
    let help = run_help(&["config"]);
    for sub in &[
        "show",
        "get",
        "set",
        "add",
        "remove",
        "reset",
        "clear-cache",
        "disconnect",
        "export",
        "disconnect-by-app",
        "performance",
        "websocket",
        "connections",
        "memory",
    ] {
        assert!(
            help.contains(sub),
            "config help should contain '{}' subcommand",
            sub
        );
    }
}

#[test]
fn config_connections_command_parse() {
    let help = run_help(&["config", "connections"]);
    assert!(
        help.contains("active") || help.contains("connection") || help.contains("proxy"),
        "config connections help should describe active connections"
    );
}

#[test]
fn config_memory_command_parse() {
    let help = run_help(&["config", "memory"]);
    assert!(
        help.contains("memory") || help.contains("Memory") || help.contains("diagnostic"),
        "config memory help should describe memory diagnostics"
    );
}

#[test]
fn config_show_section_accepts_server() {
    let combined = run_help(&["config", "show", "--section", "server"]);
    assert!(
        !combined.contains("error") || combined.contains("Show"),
        "config show --section server should be accepted by clap parser"
    );
}

#[test]
fn config_show_section_value_parser_includes_all() {
    let completions = get_zsh_completions();
    assert!(
        completions.contains("server"),
        "completions should include config section value 'server'"
    );
}

#[test]
fn traffic_subcommands_complete_list() {
    let help = run_help(&["traffic"]);
    for sub in &["list", "get", "search", "clear"] {
        assert!(
            help.contains(sub),
            "traffic help should contain '{}' subcommand",
            sub
        );
    }
}

#[test]
fn remote_command_exec_parses_streaming_flags() {
    let cli = Cli::try_parse_from([
        "bifrost",
        "remote",
        "exec",
        "--stream",
        "--output-file",
        "/tmp/out.bin",
        "--resume-call-id",
        "00000000-0000-4000-8000-000000000001",
        "--no-verify-digest",
        "--shell-text",
        "echo hi",
    ])
    .expect("remote exec streaming flags should parse");

    match cli.command.expect("command should exist") {
        Commands::Remote { action, .. } => match action {
            RemoteCommands::Exec(exec) => {
                let exec = exec.as_ref();
                assert!(exec.stream, "--stream must be true");
                assert_eq!(exec.output_file.as_deref(), Some("/tmp/out.bin"));
                assert_eq!(
                    exec.resume_call_id.as_deref(),
                    Some("00000000-0000-4000-8000-000000000001")
                );
                assert!(exec.no_verify_digest, "--no-verify-digest must be true");
                assert_eq!(exec.shell_text.as_deref(), Some("echo hi"));
            }
            _ => panic!("unexpected remote action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn remote_command_exec_streaming_flags_default_to_off() {
    let cli = Cli::try_parse_from(["bifrost", "remote", "exec", "--shell-text", "true"])
        .expect("minimal exec should parse");
    match cli.command.expect("command should exist") {
        Commands::Remote { action, .. } => match action {
            RemoteCommands::Exec(exec) => {
                let exec = exec.as_ref();
                assert!(!exec.stream);
                assert!(exec.output_file.is_none());
                assert!(exec.resume_call_id.is_none());
                assert!(!exec.no_verify_digest);
            }
            _ => panic!("unexpected remote action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn setting_shell_policy_add_parses_semantic_flags() {
    let cli = Cli::try_parse_from([
        "bifrost",
        "setting",
        "shell",
        "policy",
        "add",
        "--id",
        "pwd-argv",
        "--name",
        "Pwd argv",
        "--mode",
        "argv_exec",
        "--program",
        "/bin/pwd",
    ])
    .expect("setting shell policy add should parse");

    let command = cli.command.expect("command should exist");
    match command {
        Commands::Setting { action } => match action {
            SettingCommands::Shell { action } => {
                let rendered = format!("{action:?}");
                assert!(rendered.contains("pwd-argv"));
                assert!(rendered.contains("argv_exec"));
            }
            _ => panic!("unexpected setting action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn setting_grant_list_parses() {
    let cli = Cli::try_parse_from(["bifrost", "setting", "grant", "list"])
        .expect("setting grant list should parse");
    let command = cli.command.expect("command should exist");
    match command {
        Commands::Setting { action } => match action {
            SettingCommands::Grant { .. } => {}
            _ => panic!("unexpected setting action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn setting_grant_revoke_parses() {
    let cli = Cli::try_parse_from(["bifrost", "setting", "grant", "revoke", "grant-abc"])
        .expect("setting grant revoke should parse");
    let command = cli.command.expect("command should exist");
    match command {
        Commands::Setting { action } => match action {
            SettingCommands::Grant { action } => {
                let rendered = format!("{action:?}");
                assert!(rendered.contains("grant-abc"));
            }
            _ => panic!("unexpected setting action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn setting_grant_update_level_with_device_parses() {
    let cli = Cli::try_parse_from([
        "bifrost", "setting", "grant", "update", "--device", "dp-2b82", "--level", "full",
    ])
    .expect("setting grant update --device --level should parse");
    let command = cli.command.expect("command should exist");
    match command {
        Commands::Setting { action } => match action {
            SettingCommands::Grant { action } => {
                let rendered = format!("{action:?}");
                assert!(rendered.contains("dp-2b82"));
                assert!(rendered.contains("full"));
            }
            _ => panic!("unexpected setting action"),
        },
        _ => panic!("unexpected command"),
    }
}

#[test]
fn setting_grant_update_positional_level_parses() {
    let cli = Cli::try_parse_from([
        "bifrost",
        "setting",
        "grant",
        "update",
        "grant-abc",
        "--level",
        "files-only",
    ])
    .expect("setting grant update positional --level should parse");
    let command = cli.command.expect("command should exist");
    match command {
        Commands::Setting { action } => match action {
            SettingCommands::Grant { action } => {
                let rendered = format!("{action:?}");
                assert!(rendered.contains("grant-abc"));
                assert!(rendered.contains("files-only"));
            }
            _ => panic!("unexpected setting action"),
        },
        _ => panic!("unexpected command"),
    }
}

// ----- restart subcommand parsing -----

#[test]
fn restart_parses_with_no_flags() {
    use bifrost_cli::cli::Commands;
    let cli = bifrost_cli::cli::Cli::try_parse_from(["bifrost", "restart"])
        .expect("bifrost restart should parse");
    match cli.command {
        Some(Commands::Restart {
            port,
            host,
            log_level,
            force,
        }) => {
            assert!(port.is_none());
            assert!(host.is_none());
            assert!(log_level.is_none());
            assert!(!force);
        }
        _ => panic!("expected Commands::Restart"),
    }
}

#[test]
fn restart_parses_with_port_host_force() {
    use bifrost_cli::cli::Commands;
    let cli = bifrost_cli::cli::Cli::try_parse_from([
        "bifrost",
        "restart",
        "--port",
        "9901",
        "--host",
        "127.0.0.1",
        "--log-level",
        "debug",
        "--force",
    ])
    .expect("bifrost restart with flags should parse");
    match cli.command {
        Some(Commands::Restart {
            port,
            host,
            log_level,
            force,
        }) => {
            assert_eq!(port, Some(9901));
            assert_eq!(host.as_deref(), Some("127.0.0.1"));
            assert_eq!(log_level.as_deref(), Some("debug"));
            assert!(force);
        }
        _ => panic!("expected Commands::Restart"),
    }
}

#[test]
fn restart_options_default_is_all_none() {
    // Smoke test for the RestartOptions struct re-exported from commands.
    let o = bifrost_cli::commands::RestartOptions::default();
    assert!(o.port.is_none());
    assert!(o.host.is_none());
    assert!(o.log_level.is_none());
    assert!(!o.force);
}

#[test]
fn im_subcommand_help_outputs_reply_flags_and_local_vs_remote_distinction() {
    let run_im_help = |args: &[&str]| -> String {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_bifrost"))
            .args(args)
            .output()
            .expect("run bifrost im help");
        assert!(out.status.success(), "args={args:?} failed: {:?}", out);
        String::from_utf8_lossy(&out.stdout).to_string()
    };

    let send_help = run_im_help(&["im", "send", "--help"]);
    assert!(send_help.contains("--reply-to"));
    assert!(send_help.contains("--reply-to-message-id"));
    assert!(send_help.contains("--reply-in-thread"));

    let history_help = run_im_help(&["im", "history", "messages", "--help"]);
    assert!(history_help.contains("--chat-id"));
    assert!(history_help.contains("--thread-id"));
    assert!(history_help.contains("100"));
    assert!(history_help.contains("LOCAL"));

    let messages_help = run_im_help(&["im", "messages", "--help"]);
    assert!(messages_help.contains("LOCAL"));
    assert!(messages_help.contains("im history messages"));

    let recall_help = run_im_help(&["im", "recall", "--help"]);
    assert!(recall_help.contains("--allow-non-self"));

    let scopes_help = run_im_help(&["im", "provider", "scopes", "--help"]);
    assert!(scopes_help.contains("/application/v6/scopes"));
}

#[test]
fn repl_large_output_exits_cleanly_when_stdout_pipe_closes_early() {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let data_dir = tempfile::tempdir().expect("temp data dir");
    let mut child = Command::new(env!("CARGO_BIN_EXE_bifrost"))
        .env("BIFROST_DATA_DIR", data_dir.path())
        .env("BIFROST_AUTOMATION_IN_PROCESS", "1")
        .args(["repl", "--code", r#"({ big: "x".repeat(250000) })"#])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bifrost repl");

    let mut stdout = child.stdout.take().expect("stdout pipe");
    let mut prefix = [0u8; 80];
    stdout
        .read_exact(&mut prefix)
        .expect("read truncated prefix from repl output");
    // Drop stdout reader immediately to trigger BrokenPipe on the child's remaining write.
    drop(stdout);

    let output = child.wait_with_output().expect("wait for bifrost repl");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "expected exit code 0 on truncated pipe, got {:?}, stderr: {stderr}",
        output.status.code()
    );
    assert!(
        stderr.trim().is_empty(),
        "expected empty stderr on truncated pipe, got: {stderr}"
    );
}
