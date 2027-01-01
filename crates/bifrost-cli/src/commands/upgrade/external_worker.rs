use bifrost_core::{
    get_process_start_time_ms, start_times_match, BifrostError, StartTimeMatch,
    EXTERNAL_CLI_WORKER_ENV,
};
use colored::Colorize;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::process_tree::{
    collect_current_ancestry_snapshot, resolve_self_termination_risk, ProcessTreeTarget,
    SelfTerminationRisk,
};
use crate::config::get_bifrost_dir;
use crate::process::{
    is_process_running, read_pid, read_runtime_info, recover_bifrost_runtime, RuntimeInfo,
    RuntimeStartMode,
};

const ADMIN_UPGRADE_REQUEST_TIMEOUT_SECS: u64 = 45;
const DESKTOP_UPGRADE_ORIGIN_HEADER: &str = "x-bifrost-desktop-upgrade-origin";

type AdminUpgradeDelegationOutcome = &'static str;
const SCHEDULED: AdminUpgradeDelegationOutcome =
    "✓ Upgrade scheduled by the running Bifrost service; it will restart automatically.";
const ALREADY_IN_PROGRESS: AdminUpgradeDelegationOutcome =
    "✓ An upgrade is already in progress in the running Bifrost service.";
const ALREADY_CURRENT: AdminUpgradeDelegationOutcome = "✓ Bifrost is already up to date.";

pub(super) fn is_external_cli_worker() -> bool {
    super::env_flag(EXTERNAL_CLI_WORKER_ENV)
}

/// Detect whether running an inline upgrade from this process risks killing
/// itself (and leaving a partial upgrade) when the target Bifrost core or
/// Desktop app shuts down.
///
/// Checks both the explicit `BIFROST_EXTERNAL_CLI_WORKER` environment marker
/// and the live OS parent-process ancestry chain (PPID walk), scoped strictly
/// to the target `data_dir` and `target_desktop_app_path` so isolated test
/// runs against temporary directories are never misclassified.
pub(crate) fn detect_self_termination_risk(
    data_dir: &Path,
    target_desktop_app_path: Option<&Path>,
) -> Option<SelfTerminationRisk> {
    let target = build_process_tree_target(data_dir, target_desktop_app_path);
    let snapshot = collect_current_ancestry_snapshot();
    resolve_self_termination_risk(
        snapshot.as_ref().map(|(pid, nodes)| (*pid, nodes)),
        &target,
        is_external_cli_worker(),
    )
}

fn build_process_tree_target(
    data_dir: &Path,
    target_desktop_app_path: Option<&Path>,
) -> ProcessTreeTarget {
    let mut target_core_pids = Vec::new();
    let mut has_live_target_runtime = false;

    if let Some(runtime) = read_runtime_info() {
        let alive = is_process_running(runtime.pid);
        let start_match = start_times_match(
            runtime.started_at_ms,
            get_process_start_time_ms(runtime.pid),
        );
        if alive && !matches!(start_match, StartTimeMatch::Mismatch { .. }) {
            target_core_pids.push(runtime.pid);
            has_live_target_runtime = true;
        }
    } else if let Some(pid) = read_pid().filter(|pid| is_process_running(*pid)) {
        target_core_pids.push(pid);
        has_live_target_runtime = true;
    }

    let default_data_dir = dirs::home_dir().map(|home| home.join(".bifrost"));
    ProcessTreeTarget {
        data_dir: data_dir.to_path_buf(),
        default_data_dir,
        target_core_pids,
        target_desktop_app_path: target_desktop_app_path.map(PathBuf::from),
        has_live_target_runtime,
    }
}

/// Delegate out of the daemon-owned or Desktop-owned process tree before
/// replacing Bifrost.
pub(crate) fn delegate_upgrade_for_risk(risk: &SelfTerminationRisk) -> Result<(), BifrostError> {
    tracing::info!(
        target: "bifrost_cli::upgrade",
        reason = %risk.describe(),
        "delegating upgrade to running Bifrost Admin to avoid self-termination"
    );
    let runtime = resolve_delegation_runtime(risk);
    let outcome = delegate_upgrade_with(runtime, request_admin_upgrade)?;
    println!("{}", outcome.bright_green().bold());
    Ok(())
}

fn resolve_delegation_runtime(risk: &SelfTerminationRisk) -> Option<RuntimeInfo> {
    let recorded_match = read_runtime_info().and_then(|runtime| {
        let discovered = recover_bifrost_runtime(runtime.port)?;
        runtime_identity_matches(&runtime, &discovered).then_some(runtime)
    });
    if recorded_match.is_some() {
        return recorded_match;
    }
    risk.admin_port_hint().and_then(recover_bifrost_runtime)
}

fn runtime_identity_matches(recorded: &RuntimeInfo, discovered: &RuntimeInfo) -> bool {
    let start_time = start_times_match(recorded.started_at_ms, discovered.started_at_ms);
    recorded.pid == discovered.pid
        && recorded.port == discovered.port
        && matches!(start_time, StartTimeMatch::Match | StartTimeMatch::Unknown)
}

fn delegate_upgrade_with(
    runtime: Option<RuntimeInfo>,
    request: impl FnOnce(&RuntimeInfo) -> Result<(u16, String), String>,
) -> Result<AdminUpgradeDelegationOutcome, BifrostError> {
    let runtime = runtime.ok_or_else(|| {
        BifrostError::Config(
            "Cannot safely schedule an upgrade from inside the running Bifrost process tree because the owning Bifrost service is not reachable. The running service was left unchanged."
                .to_string(),
        )
    })?;
    let (status, body) = request(&runtime).map_err(|error| {
        BifrostError::Config(format!(
            "Failed to schedule the upgrade through the running Bifrost service: {error}. The running service was left unchanged."
        ))
    })?;
    classify_admin_upgrade_response(status, &body).map_err(BifrostError::Config)
}

fn probe_admin_desktop_owned(port: u16) -> Option<bool> {
    let url = format!("http://127.0.0.1:{port}/_bifrost/api/system/overview");
    let response = bifrost_core::direct_ureq_agent_builder()
        .timeout(Duration::from_secs(2))
        .build()
        .get(&url)
        .call()
        .ok()?;
    let value = response.into_json::<serde_json::Value>().ok()?;
    value
        .get("server")
        .and_then(|server| server.get("desktop_owned"))
        .and_then(|flag| flag.as_bool())
}

fn runtime_requests_desktop_channel(
    runtime: &RuntimeInfo,
    probe_desktop_owned: impl FnOnce(u16) -> Option<bool>,
) -> bool {
    match runtime.start_mode {
        RuntimeStartMode::Desktop => true,
        RuntimeStartMode::Unknown => probe_desktop_owned(runtime.port).unwrap_or(false),
        RuntimeStartMode::Daemon | RuntimeStartMode::Foreground => false,
    }
}

fn request_admin_upgrade(runtime: &RuntimeInfo) -> Result<(u16, String), String> {
    let (channel, desktop_origin_token) =
        if runtime_requests_desktop_channel(runtime, probe_admin_desktop_owned) {
            let data_dir = get_bifrost_dir().map_err(|error| {
                format!("failed to resolve the Bifrost data directory: {error}")
            })?;
            let token =
                bifrost_core::upgrade_progress::issue_detached_desktop_upgrade_origin_token(
                    &data_dir,
                )
                .map_err(|error| {
                    format!("failed to authorize the detached desktop upgrade handoff: {error}")
                })?;
            ("desktop", Some(token))
        } else {
            ("cli", None)
        };
    let url = format!(
        "http://127.0.0.1:{}/_bifrost/api/system/upgrade?channel={channel}",
        runtime.port
    );
    let agent = bifrost_core::direct_ureq_agent_builder()
        .timeout(Duration::from_secs(ADMIN_UPGRADE_REQUEST_TIMEOUT_SECS))
        .build();
    let mut request = agent.post(&url);
    if let Some(token) = desktop_origin_token.as_deref() {
        request = request.set(DESKTOP_UPGRADE_ORIGIN_HEADER, token);
    }
    let response = match request.call() {
        Ok(response) | Err(bifrost_core::admin_http::Error::Status(_, response)) => response,
        Err(error) => return Err(format!("POST {url} failed: {error}")),
    };
    Ok((
        response.status(),
        response.into_string().unwrap_or_default(),
    ))
}

fn classify_admin_upgrade_response(
    status: u16,
    body: &str,
) -> Result<AdminUpgradeDelegationOutcome, String> {
    if status == 202 {
        return Ok(SCHEDULED);
    }

    let message = serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("error")
                .or_else(|| value.get("message"))
                .and_then(|message| message.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.trim().to_string());
    if status == 409 && message == "An upgrade is already in progress" {
        return Ok(ALREADY_IN_PROGRESS);
    }
    if status == 409 && message == "No update available" {
        return Ok(ALREADY_CURRENT);
    }

    let detail = if message.is_empty() {
        "empty response".to_string()
    } else {
        message
    };
    Err(format!(
        "Bifrost Admin rejected the delegated upgrade with HTTP {status}: {detail}. The running service was left unchanged"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{write_runtime_info, RuntimeStartMode};
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn delegation_classifies_admin_responses() {
        assert_eq!(
            classify_admin_upgrade_response(202, r#"{"phase":"checking"}"#).unwrap(),
            SCHEDULED
        );
        assert_eq!(
            classify_admin_upgrade_response(
                409,
                r#"{"error":"An upgrade is already in progress","status":409}"#,
            )
            .unwrap(),
            ALREADY_IN_PROGRESS
        );
        assert_eq!(
            classify_admin_upgrade_response(
                409,
                r#"{"error":"No update available","status":409}"#,
            )
            .unwrap(),
            ALREADY_CURRENT
        );

        let error = classify_admin_upgrade_response(500, r#"{"error":"spawn failed"}"#)
            .expect_err("unexpected Admin failure must not be treated as success");
        assert!(error.contains("HTTP 500: spawn failed"));
        assert!(error.contains("left unchanged"));

        let unavailable = classify_admin_upgrade_response(
            503,
            r#"{"error":"Unable to determine the latest Bifrost version","status":503}"#,
        )
        .expect_err("an unavailable version lookup must not be reported as already current");
        assert!(unavailable.contains("HTTP 503"));
        assert!(unavailable.contains("Unable to determine"));

        let empty = classify_admin_upgrade_response(500, "")
            .expect_err("an empty Admin failure must remain a failure");
        assert!(empty.contains("empty response"));
    }

    #[test]
    fn delegation_is_fail_closed() {
        let missing_runtime = delegate_upgrade_with(None, |_| {
            panic!("Admin request must not run without a live runtime")
        })
        .expect_err("missing owner must fail without inline upgrade");
        assert!(missing_runtime.to_string().contains("left unchanged"));

        let runtime = RuntimeInfo::new(
            std::process::id(),
            19876,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Daemon,
        );
        let unreachable = delegate_upgrade_with(Some(runtime.clone()), |runtime| {
            assert_eq!(runtime.port, 19876);
            Err("connection refused".to_string())
        })
        .expect_err("unreachable Admin must not fall back to inline upgrade");
        assert!(unreachable.to_string().contains("connection refused"));
        assert!(unreachable.to_string().contains("left unchanged"));

        let scheduled = delegate_upgrade_with(Some(runtime), |runtime| {
            assert_eq!(runtime.port, 19876);
            Ok((202, r#"{"phase":"checking"}"#.to_string()))
        })
        .expect("Admin accepts delegated upgrade");
        assert_eq!(scheduled, SCHEDULED);
    }

    #[test]
    fn runtime_identity_rejects_pid_reuse() {
        let mut recorded = RuntimeInfo::new(
            12345,
            19876,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Daemon,
        );
        recorded.started_at_ms = Some(10_000);
        let mut discovered = recorded.clone();
        discovered.started_at_ms = Some(11_500);
        assert!(runtime_identity_matches(&recorded, &discovered));

        discovered.started_at_ms = Some(13_000);
        assert!(!runtime_identity_matches(&recorded, &discovered));
        discovered.started_at_ms = None;
        discovered.pid += 1;
        assert!(!runtime_identity_matches(&recorded, &discovered));
    }

    #[test]
    fn marker_accepts_documented_truthy_values() {
        let _guard = crate::commands::UPGRADE_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let previous = std::env::var_os(EXTERNAL_CLI_WORKER_ENV);

        for value in ["1", "true", "yes"] {
            std::env::set_var(EXTERNAL_CLI_WORKER_ENV, value);
            assert!(is_external_cli_worker(), "value={value}");
        }
        for value in ["0", "false", "no", ""] {
            std::env::set_var(EXTERNAL_CLI_WORKER_ENV, value);
            assert!(!is_external_cli_worker(), "value={value}");
        }
        match previous {
            Some(value) => std::env::set_var(EXTERNAL_CLI_WORKER_ENV, value),
            None => std::env::remove_var(EXTERNAL_CLI_WORKER_ENV),
        }
    }

    #[test]
    fn handle_upgrade_uses_live_admin_without_inline_fallback() {
        let _guard = crate::commands::UPGRADE_ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        fn serve_request(listener: &TcpListener, status: &str, body: &str) -> String {
            let (mut stream, _) = listener.accept().expect("accept Admin request");
            let mut request = [0_u8; 4096];
            let count = stream.read(&mut request).expect("read Admin request");
            assert!(count > 0);
            let request = String::from_utf8_lossy(&request[..count]).into_owned();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream
                .write_all(response.as_bytes())
                .expect("write Admin response");
            request
        }

        fn run_case(
            start_mode: RuntimeStartMode,
            status: &'static str,
            body: &'static str,
        ) -> Result<(), BifrostError> {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Admin");
            let port = listener.local_addr().expect("mock Admin address").port();
            let mut runtime = RuntimeInfo::new(
                std::process::id(),
                port,
                None,
                Some("127.0.0.1".to_string()),
                start_mode,
            );
            runtime.started_at_ms = None;
            write_runtime_info(&runtime).expect("write runtime");
            let server = std::thread::spawn(move || {
                let overview = format!(
                    r#"{{"server":{{"port":{port}}},"system":{{"pid":{},"uptime_secs":1,"version":"test"}}}}"#,
                    std::process::id()
                );
                serve_request(&listener, "200 OK", &overview);
                let upgrade_request = serve_request(&listener, status, body);
                let request_lower = upgrade_request.to_ascii_lowercase();
                match start_mode {
                    RuntimeStartMode::Desktop => {
                        assert!(request_lower
                            .starts_with("post /_bifrost/api/system/upgrade?channel=desktop "));
                        assert!(request_lower.contains("x-bifrost-desktop-upgrade-origin:"));
                        let token = upgrade_request
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.trim()
                                    .eq_ignore_ascii_case("x-bifrost-desktop-upgrade-origin")
                                    .then(|| value.trim().to_string())
                            })
                            .expect("desktop origin header value");
                        assert_eq!(
                            bifrost_core::upgrade_progress::consume_desktop_upgrade_origin_token_kind(
                                &get_bifrost_dir().expect("data dir"),
                                &token,
                            ),
                            Some(bifrost_core::upgrade_progress::DesktopUpgradeOriginKind::DetachedCli),
                            "CLI delegation must request detached desktop orchestration rather than WebView handoff"
                        );
                    }
                    _ => {
                        assert!(request_lower
                            .starts_with("post /_bifrost/api/system/upgrade?channel=cli "));
                        assert!(!request_lower.contains("x-bifrost-desktop-upgrade-origin:"));
                    }
                }
            });
            let result = super::super::handle_upgrade(true, None);
            server.join().expect("join mock Admin");
            result
        }

        let data_dir = tempfile::tempdir().expect("temp data dir");
        let previous_data_dir = std::env::var_os("BIFROST_DATA_DIR");
        let previous_marker = std::env::var_os(EXTERNAL_CLI_WORKER_ENV);
        std::env::set_var("BIFROST_DATA_DIR", data_dir.path());
        std::env::set_var(EXTERNAL_CLI_WORKER_ENV, "1");

        run_case(
            RuntimeStartMode::Daemon,
            "202 Accepted",
            r#"{"phase":"checking"}"#,
        )
        .expect("scheduled upgrade");
        run_case(
            RuntimeStartMode::Desktop,
            "202 Accepted",
            r#"{"phase":"checking"}"#,
        )
        .expect("desktop handoff scheduled upgrade");
        run_case(
            RuntimeStartMode::Daemon,
            "409 Conflict",
            r#"{"error":"An upgrade is already in progress","status":409}"#,
        )
        .expect("already running is idempotent success");
        run_case(
            RuntimeStartMode::Daemon,
            "409 Conflict",
            r#"{"error":"No update available","status":409}"#,
        )
        .expect("already current is idempotent success");
        let rejected = run_case(
            RuntimeStartMode::Daemon,
            "500 Internal Server Error",
            r#"{"error":"spawn failed","status":500}"#,
        )
        .expect_err("unexpected Admin error must stay fail closed");
        assert!(rejected.to_string().contains("spawn failed"));

        match previous_data_dir {
            Some(value) => std::env::set_var("BIFROST_DATA_DIR", value),
            None => std::env::remove_var("BIFROST_DATA_DIR"),
        }
        match previous_marker {
            Some(value) => std::env::set_var(EXTERNAL_CLI_WORKER_ENV, value),
            None => std::env::remove_var(EXTERNAL_CLI_WORKER_ENV),
        }
    }

    #[test]
    fn ancestor_chain_triggers_delegation_even_when_env_marker_is_unset() {
        const CHILD_ENV: &str = "BIFROST_TEST_ANCESTOR_DELEGATION_CHILD";
        const TEST_NAME: &str =
            "commands::upgrade::external_worker::tests::ancestor_chain_triggers_delegation_even_when_env_marker_is_unset";

        if let Ok(mode) = std::env::var(CHILD_ENV) {
            let data_dir = get_bifrost_dir().expect("child data dir");
            if mode == "hint" {
                // Verify pid-file fallback detects TargetCoreAncestor before
                // runtime.json is repaired, even when EXTERNAL_CLI_WORKER_ENV=1.
                let pid_risk = detect_self_termination_risk(&data_dir, None)
                    .expect("pid-file fallback detects parent core ancestor");
                assert!(matches!(
                    pid_risk,
                    SelfTerminationRisk::TargetCoreAncestor { .. }
                ));
                let hint_port: u16 = std::env::var("BIFROST_TEST_HINT_PORT")
                    .expect("hint port")
                    .parse()
                    .expect("parse hint port");
                let recovered =
                    resolve_delegation_runtime(&SelfTerminationRisk::AuxiliaryWorkerAncestor {
                        pid: 1,
                        kind: Some("remote_invoke".to_string()),
                        admin_port: Some(hint_port),
                    });
                assert_eq!(recovered.map(|r| r.port), Some(hint_port));
                return;
            }
            let risk = detect_self_termination_risk(&data_dir, None).expect(
                "child process must detect parent PID in ancestry chain without env marker",
            );
            assert!(matches!(
                risk,
                SelfTerminationRisk::TargetCoreAncestor { .. }
            ));
            super::super::handle_upgrade(true, None)
                .expect("handle_upgrade must delegate via parent mock Admin");
            return;
        }

        let data_dir = tempfile::tempdir().expect("temp data dir");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock Admin");
        let port = listener.local_addr().expect("mock Admin port").port();
        let parent_pid = std::process::id();
        let fingerprint = bifrost_storage::data_dir_fingerprint_for(data_dir.path());

        let mut runtime = RuntimeInfo::new(
            parent_pid,
            port,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Daemon,
        );
        runtime.started_at_ms = None;
        let runtime_json = serde_json::to_string_pretty(&runtime).expect("encode runtime");
        std::fs::write(data_dir.path().join("runtime.json"), runtime_json)
            .expect("write runtime.json");
        std::fs::write(data_dir.path().join("bifrost.pid"), parent_pid.to_string())
            .expect("write pid");

        let server = std::thread::spawn(move || {
            let overview = format!(
                r#"{{"server":{{"port":{port}}},"system":{{"pid":{parent_pid},"uptime_secs":1,"version":"test","data_dir_fingerprint":"{fingerprint}"}}}}"#
            );
            for (status, body) in [
                ("200 OK", overview.as_str()),
                ("202 Accepted", r#"{"phase":"checking"}"#),
            ] {
                let (mut stream, _) = listener.accept().expect("accept request");
                let mut buf = [0_u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).expect("write response");
            }
        });

        let status =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(CHILD_ENV, "1")
                .env("BIFROST_DATA_DIR", data_dir.path())
                .env("BIFROST_APP_INSTALL_DIR", data_dir.path().join("no-app"))
                .env_remove(EXTERNAL_CLI_WORKER_ENV)
                .status()
                .expect("spawn child process without EXTERNAL_CLI_WORKER_ENV");
        server.join().expect("join mock Admin");
        assert!(
            status.success(),
            "child upgrade must delegate via ancestry detection even with env -u BIFROST_EXTERNAL_CLI_WORKER"
        );

        // Also verify admin_port_hint fallback when runtime.json is absent.
        let _ = std::fs::remove_file(data_dir.path().join("runtime.json"));
        let hint_listener = TcpListener::bind("127.0.0.1:0").expect("bind hint mock Admin");
        let hint_port = hint_listener.local_addr().expect("hint port").port();
        let fingerprint = bifrost_storage::data_dir_fingerprint_for(data_dir.path());
        let hint_server = std::thread::spawn(move || {
            let overview = format!(
                r#"{{"server":{{"port":{hint_port}}},"system":{{"pid":{parent_pid},"uptime_secs":1,"version":"test","data_dir_fingerprint":"{fingerprint}"}}}}"#
            );
            let (mut stream, _) = hint_listener.accept().expect("accept hint overview");
            let mut buf = [0_u8; 4096];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{overview}",
                overview.len()
            );
            stream.write_all(resp.as_bytes()).expect("write overview");
        });
        let hint_status =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(CHILD_ENV, "hint")
                .env("BIFROST_TEST_HINT_PORT", hint_port.to_string())
                .env("BIFROST_DATA_DIR", data_dir.path())
                .env("BIFROST_APP_INSTALL_DIR", data_dir.path().join("no-app"))
                .env(EXTERNAL_CLI_WORKER_ENV, "1")
                .status()
                .expect("spawn hint fallback child");
        hint_server.join().expect("join hint mock Admin");
        assert!(
            hint_status.success(),
            "admin_port_hint fallback child failed"
        );
    }

    #[test]
    fn admin_request_reports_transport_failure() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("reserve unavailable port");
        let port = listener.local_addr().expect("listener address").port();
        drop(listener);
        let runtime = RuntimeInfo::new(
            std::process::id(),
            port,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Daemon,
        );
        let error = request_admin_upgrade(&runtime).expect_err("closed port must fail");
        assert!(error.contains("POST http://127.0.0.1:"));
    }

    #[test]
    fn unknown_runtime_start_mode_probes_admin_overview_desktop_owned_flag() {
        let desktop_rt = RuntimeInfo::new(1, 9900, None, None, RuntimeStartMode::Desktop);
        assert!(runtime_requests_desktop_channel(&desktop_rt, |_| {
            panic!("desktop runtime should not probe overview")
        }));

        let daemon_rt = RuntimeInfo::new(1, 9900, None, None, RuntimeStartMode::Daemon);
        assert!(!runtime_requests_desktop_channel(&daemon_rt, |_| {
            panic!("daemon runtime should not probe overview")
        }));

        let fg_rt = RuntimeInfo::new(1, 9900, None, None, RuntimeStartMode::Foreground);
        assert!(!runtime_requests_desktop_channel(&fg_rt, |_| {
            panic!("foreground runtime should not probe overview")
        }));

        let unknown_rt = RuntimeInfo::new(1, 9900, None, None, RuntimeStartMode::Unknown);
        assert!(runtime_requests_desktop_channel(&unknown_rt, |_| Some(
            true
        )));
        assert!(!runtime_requests_desktop_channel(&unknown_rt, |_| Some(
            false
        )));
        assert!(!runtime_requests_desktop_channel(&unknown_rt, |_| None));

        // Verify live HTTP probe against a mock overview server.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock overview");
        let port = listener.local_addr().expect("addr").port();
        let server = std::thread::spawn(move || {
            for desktop_owned in [true, false] {
                let (mut stream, _) = listener.accept().expect("accept overview");
                let mut buf = [0_u8; 2048];
                let _ = stream.read(&mut buf);
                let body =
                    format!(r#"{{"server":{{"port":{port},"desktop_owned":{desktop_owned}}}}}"#);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).expect("write overview");
            }
        });
        assert_eq!(probe_admin_desktop_owned(port), Some(true));
        assert_eq!(probe_admin_desktop_owned(port), Some(false));
        server.join().expect("join mock overview");
    }

    #[test]
    fn stale_external_worker_env_is_ignored_when_detached_and_offline_but_triggers_when_live() {
        const CHILD_ENV: &str = "BIFROST_TEST_STALE_WORKER_ENV_OFFLINE_CHILD";
        const TEST_NAME: &str =
            "commands::upgrade::external_worker::tests::stale_external_worker_env_is_ignored_when_detached_and_offline_but_triggers_when_live";

        if std::env::var(CHILD_ENV).ok().as_deref() == Some("1") {
            let data_dir = get_bifrost_dir().expect("child data dir");
            // 1. Offline target (no live runtime.json / pid) + clean ancestry => None.
            assert_eq!(
                detect_self_termination_risk(&data_dir, None),
                None,
                "stale BIFROST_EXTERNAL_CLI_WORKER must be ignored when detached and target is offline"
            );

            // 2. Live target runtime present => ExternalWorkerEnv must still trigger delegation.
            let mut runtime = RuntimeInfo::new(
                std::process::id(),
                19888,
                None,
                Some("127.0.0.1".to_string()),
                RuntimeStartMode::Daemon,
            );
            runtime.started_at_ms = None;
            write_runtime_info(&runtime).expect("write live runtime");
            assert_eq!(
                detect_self_termination_risk(&data_dir, None),
                Some(SelfTerminationRisk::ExternalWorkerEnv),
                "BIFROST_EXTERNAL_CLI_WORKER must still trigger delegation when target runtime is live"
            );
            return;
        }

        let temp_dir = tempfile::tempdir().expect("temp data dir");
        let status =
            std::process::Command::new(std::env::current_exe().expect("current test executable"))
                .args(["--exact", TEST_NAME, "--nocapture"])
                .env(CHILD_ENV, "1")
                .env("BIFROST_DATA_DIR", temp_dir.path())
                .env("BIFROST_APP_INSTALL_DIR", temp_dir.path().join("no-app"))
                .env(EXTERNAL_CLI_WORKER_ENV, "1")
                .status()
                .expect("spawn isolated stale worker env test");
        assert!(status.success(), "isolated stale worker env test failed");
    }
}
