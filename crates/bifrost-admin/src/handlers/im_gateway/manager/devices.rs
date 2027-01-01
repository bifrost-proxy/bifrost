use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const REMOTE_CONNECTIONS_FILE: &str = "remote-connections.json";
const MANAGER_REMOTE_BIN_ENV: &str = "BIFROST_MANAGER_REMOTE_BIN";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManagedDeviceInfo {
    pub id: String,
    pub device_name: String,
    pub platform: String,
    pub is_local: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connected_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    pub expired: bool,
}

/// Strictly sanitized view of `remote-connections.json` — ignores all secrets/tokens/keys.
#[derive(Debug, Deserialize)]
struct SanitizedConnectionsFile {
    #[serde(default)]
    connections: Vec<SanitizedLocalConnection>,
}

#[derive(Debug, Deserialize)]
struct SanitizedLocalConnection {
    client_instance_id: String,
    #[serde(default)]
    device_name: String,
    #[serde(default)]
    platform: String,
    #[serde(default)]
    relay_url: String,
    #[serde(default)]
    grant_mode: String,
    #[serde(default)]
    caller_fingerprint: String,
    #[serde(default)]
    connected_at: u64,
    #[serde(default)]
    auth_method: Option<String>,
    #[serde(default)]
    caller_ephemeral_pub: Option<String>,
    #[serde(default)]
    caller_long_term_fp: Option<String>,
    #[serde(default)]
    grant_session_expires_at: Option<String>,
    #[serde(default)]
    revoked: bool,
    #[serde(default)]
    status: Option<String>,
}

fn has_permanent_refresh_credentials(conn: &SanitizedLocalConnection) -> bool {
    !conn.relay_url.trim().is_empty()
        && conn
            .caller_ephemeral_pub
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        && (!conn.caller_fingerprint.trim().is_empty()
            || conn
                .caller_long_term_fp
                .as_deref()
                .is_some_and(|value| !value.trim().is_empty()))
}

fn is_connection_expired(
    conn: &SanitizedLocalConnection,
    now: chrono::DateTime<chrono::Utc>,
) -> bool {
    if conn.revoked
        || conn
            .status
            .as_deref()
            .is_some_and(|status| status.trim().eq_ignore_ascii_case("revoked"))
    {
        return true;
    }
    let session_expired = conn
        .grant_session_expires_at
        .as_deref()
        .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
        .is_some_and(|dt| dt.with_timezone(&chrono::Utc) <= now);
    if !session_expired {
        return false;
    }
    // Permanent grants auto-refresh their short-lived 24h v5 session token via
    // CallerRelayClient::find_reusable_grant when saved transport/identity metadata
    // is present, so a stale grant_session_expires_at alone does not expire them.
    !(conn.grant_mode.trim().eq_ignore_ascii_case("permanent")
        && has_permanent_refresh_credentials(conn))
}

pub(crate) fn local_device_name() -> String {
    if let Ok(name) = std::env::var("BIFROST_DEVICE_NAME") {
        if !name.trim().is_empty() {
            return name.trim().to_string();
        }
    }
    if let Ok(name) = std::env::var("HOSTNAME") {
        if !name.trim().is_empty() {
            return name.trim().to_string();
        }
    }
    "local".to_string()
}

/// List local device plus all paired Remote Invoke devices (strictly sanitized).
pub(crate) fn list_managed_devices(data_dir: &Path) -> Vec<ManagedDeviceInfo> {
    let mut devices = vec![ManagedDeviceInfo {
        id: "local".to_string(),
        device_name: local_device_name(),
        platform: std::env::consts::OS.to_string(),
        is_local: true,
        relay_url: None,
        grant_mode: Some("local".to_string()),
        auth_method: Some("local".to_string()),
        connected_at: None,
        expires_at: None,
        expired: false,
    }];

    let connections_path = bifrost_storage::remote_dir::RemoteDir::from_env().map_or_else(
        || data_dir.join(REMOTE_CONNECTIONS_FILE),
        |dir| dir.path().join(REMOTE_CONNECTIONS_FILE),
    );
    let Ok(raw) = std::fs::read_to_string(&connections_path) else {
        return devices;
    };
    let Ok(file) = serde_json::from_str::<SanitizedConnectionsFile>(&raw) else {
        return devices;
    };

    let now_rfc3339 = chrono::Utc::now();
    for conn in file.connections {
        let expired = is_connection_expired(&conn, now_rfc3339);
        devices.push(ManagedDeviceInfo {
            id: conn.client_instance_id,
            device_name: if conn.device_name.trim().is_empty() {
                "(unnamed)".to_string()
            } else {
                conn.device_name
            },
            platform: conn.platform,
            is_local: false,
            relay_url: (!conn.relay_url.trim().is_empty()).then_some(conn.relay_url),
            grant_mode: (!conn.grant_mode.trim().is_empty()).then_some(conn.grant_mode),
            auth_method: conn.auth_method,
            connected_at: Some(conn.connected_at),
            expires_at: conn.grant_session_expires_at,
            expired,
        });
    }
    devices
}

/// Resolve a remote device selector (`--device <id-or-name-prefix>`) uniquely.
pub(crate) fn resolve_remote_device_selector(
    data_dir: &Path,
    selector: &str,
) -> Result<ManagedDeviceInfo, String> {
    let trimmed = selector.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("local") {
        return Err("device selector must identify a paired remote device".to_string());
    }
    let remotes: Vec<ManagedDeviceInfo> = list_managed_devices(data_dir)
        .into_iter()
        .filter(|device| !device.is_local)
        .collect();
    let exact: Vec<ManagedDeviceInfo> = remotes
        .iter()
        .filter(|device| device.id == trimmed || device.device_name == trimmed)
        .cloned()
        .collect();
    let matches = if !exact.is_empty() {
        exact
    } else {
        remotes
            .into_iter()
            .filter(|device| {
                device.id.starts_with(trimmed) || device.device_name.starts_with(trimmed)
            })
            .collect()
    };
    match matches.len() {
        0 => Err(format!(
            "no paired remote device matches '{trimmed}'; run `bifrost agent devices` to inspect paired devices"
        )),
        1 => {
            let device = matches.into_iter().next().expect("single match");
            if device.expired {
                return Err(format!(
                    "remote device '{}' ({}) grant session has expired; re-pair before dispatching",
                    device.device_name, device.id
                ));
            }
            Ok(device)
        }
        _ => {
            let candidates = matches
                .iter()
                .map(|d| format!("{} ({})", d.device_name, &d.id[..d.id.len().min(12)]))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "ambiguous remote device selector '{trimmed}'; matches: {candidates}"
            ))
        }
    }
}

pub(crate) fn resolve_remote_dispatch_binary() -> PathBuf {
    if let Ok(explicit) = std::env::var(MANAGER_REMOTE_BIN_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    std::env::current_exe().unwrap_or_else(|_| PathBuf::from("bifrost"))
}

/// Build the argv passed to `bifrost remote --client-id <id> exec ...` for dispatching a
/// worker prompt to a paired remote device.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_remote_worker_exec_args(
    device_id: &str,
    work_dir: Option<&str>,
    runner_id: &str,
    worker_session_key: &str,
    model: Option<&str>,
    reasoning_effort: Option<&str>,
    prompt: &str,
    identity: (&str, &str, &str),
) -> Vec<String> {
    let mut args = vec![
        "remote".to_string(),
        "--client-id".to_string(),
        device_id.to_string(),
        "exec".to_string(),
    ];
    let trimmed_cwd = work_dir.map(str::trim).filter(|value| !value.is_empty());
    if let Some(cwd) = trimmed_cwd {
        args.push("--cwd".to_string());
        args.push(cwd.to_string());
    }
    let (task, parent, provider) = identity;
    for (key, val) in [
        (crate::im_gateway::MANAGER_TASK_ID_ENV, task),
        (crate::im_gateway::MANAGER_PARENT_SESSION_ENV, parent),
        (crate::im_gateway::MANAGER_PROVIDER_ENV, provider),
    ] {
        args.extend(["--env".to_string(), format!("{key}={val}")]);
    }
    args.push("--".to_string());
    args.push("bifrost".to_string());
    args.push("agent".to_string());
    args.push("run".to_string());
    args.push("--json".to_string());
    args.push("--runner".to_string());
    args.push(runner_id.to_string());
    args.push("--session".to_string());
    args.push(worker_session_key.to_string());
    if let Some(cwd) = trimmed_cwd {
        args.push("--cwd".to_string());
        args.push(cwd.to_string());
    }
    if let Some(m) = model.map(str::trim).filter(|value| !value.is_empty()) {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    if let Some(e) = reasoning_effort
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        args.push("--effort".to_string());
        args.push(e.to_string());
    }
    args.push(prompt.to_string());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_controller_device_picker_auto_inits_and_falls_back_on_invalid_remote_dir() {
        // Only the subprocess sees the profile override.
        if let Some(root) = std::env::var_os("BIFROST_TEST_PICKER_ROOT") {
            let root = PathBuf::from(root);
            // 1. Existing valid BIFROST_REMOTE_DIR reads shared pairings.
            let devices = list_managed_devices(&root);
            assert_eq!(devices.len(), 2);
            assert_eq!(devices[1].id, "shared");

            // 2. Missing BIFROST_REMOTE_DIR auto-initializes as an empty 0700 directory.
            std::fs::rename(root.join("nas"), root.join("offline")).unwrap();
            assert_eq!(list_managed_devices(&root).len(), 1);
            assert!(root.join("nas").is_dir());

            // 3. Invalid BIFROST_REMOTE_DIR (occupied by regular file) falls back to local data_dir.
            std::fs::remove_dir_all(root.join("nas")).unwrap();
            std::fs::write(root.join("nas"), b"not-a-directory").unwrap();
            let fallback_devices = list_managed_devices(&root);
            assert_eq!(fallback_devices.len(), 2);
            assert_eq!(fallback_devices[1].id, "private");
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let shared = temp.path().join("nas");
        std::fs::create_dir(&shared).unwrap();
        for (dir, id) in [(temp.path(), "private"), (shared.as_path(), "shared")] {
            std::fs::write(
                dir.join(REMOTE_CONNECTIONS_FILE),
                serde_json::json!({"connections": [{"client_instance_id": id}]}).to_string(),
            )
            .unwrap();
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("--nocapture")
            .arg("handlers::im_gateway::manager::devices::tests::shared_controller_device_picker_auto_inits_and_falls_back_on_invalid_remote_dir")
            .env("BIFROST_TEST_PICKER_ROOT", temp.path())
            .env("BIFROST_REMOTE_DIR", shared)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("Warning: BIFROST_REMOTE_DIR"),
            "expected fallback warning on stderr"
        );
    }

    #[test]
    fn list_and_resolve_devices_sanitizes_secrets_and_checks_expiry() {
        let temp = tempfile::tempdir().expect("temp data dir");
        let payload = serde_json::json!({
            "version": 2,
            "connections": [
                {
                    "client_instance_id": "client-sg-001",
                    "device_name": "sg-server",
                    "platform": "linux",
                    "relay_url": "https://relay.example.com",
                    "grant_id": "g1",
                    "grant_mode": "permanent",
                    "caller_fingerprint": "fp",
                    "connected_at": 1700000000,
                    "auth_method": "ssh_key",
                    "shared_secret_encrypted": "TOP_SECRET_MUST_NOT_LEAK",
                    "grant_session_token": "TOKEN_MUST_NOT_LEAK",
                    "grant_session_expires_at": "2099-01-01T00:00:00Z"
                },
                {
                    "client_instance_id": "client-hk-002",
                    "device_name": "hk-server",
                    "platform": "linux",
                    "relay_url": "https://relay.example.com",
                    "grant_id": "g2",
                    "grant_mode": "session",
                    "caller_fingerprint": "fp2",
                    "connected_at": 1700000001,
                    "grant_session_expires_at": "2020-01-01T00:00:00Z"
                }
            ]
        });
        std::fs::write(
            temp.path().join(REMOTE_CONNECTIONS_FILE),
            serde_json::to_string(&payload).unwrap(),
        )
        .unwrap();

        let devices = list_managed_devices(temp.path());
        assert_eq!(devices.len(), 3);
        assert!(devices[0].is_local);
        let serialized = serde_json::to_string(&devices).unwrap();
        assert!(!serialized.contains("TOP_SECRET_MUST_NOT_LEAK"));
        assert!(!serialized.contains("TOKEN_MUST_NOT_LEAK"));

        let sg = resolve_remote_device_selector(temp.path(), "sg").expect("resolve sg");
        assert_eq!(sg.id, "client-sg-001");
        assert!(!sg.expired);

        let hk_err = resolve_remote_device_selector(temp.path(), "hk").unwrap_err();
        assert!(hk_err.contains("expired"));

        let ambig_err = resolve_remote_device_selector(temp.path(), "client-").unwrap_err();
        assert!(ambig_err.contains("ambiguous"));

        let missing_err = resolve_remote_device_selector(temp.path(), "tokyo").unwrap_err();
        assert!(missing_err.contains("no paired remote device"));

        assert!(resolve_remote_device_selector(temp.path(), "local").is_err());
    }

    #[test]
    fn build_remote_worker_exec_args_preserves_cwd_runner_and_prompt() {
        let args = build_remote_worker_exec_args(
            "client-sg-001",
            Some("/srv/app"),
            "codex",
            "mgr-worker:feishu-main:wt_1",
            Some("gpt-5.4"),
            Some("high"),
            "check status",
            ("wt_1", "feishu-main:ou_owner", "feishu-main"),
        );
        assert_eq!(
            args,
            vec![
                "remote",
                "--client-id",
                "client-sg-001",
                "exec",
                "--cwd",
                "/srv/app",
                "--env",
                "BIFROST_MANAGER_TASK_ID=wt_1",
                "--env",
                "BIFROST_PARENT_SESSION=feishu-main:ou_owner",
                "--env",
                "BIFROST_MANAGER_PROVIDER=feishu-main",
                "--",
                "bifrost",
                "agent",
                "run",
                "--json",
                "--runner",
                "codex",
                "--session",
                "mgr-worker:feishu-main:wt_1",
                "--cwd",
                "/srv/app",
                "--model",
                "gpt-5.4",
                "--effort",
                "high",
                "check status"
            ]
        );
    }

    #[test]
    fn permanent_grant_with_expired_short_session_stays_ready_when_refreshable() {
        let temp = tempfile::tempdir().expect("temp data dir");
        let payload = serde_json::json!({
            "version": 2,
            "connections": [
                {
                    "client_instance_id": "perm-refreshable-01",
                    "device_name": "eden-macmini",
                    "platform": "macos",
                    "relay_url": "https://relay.example.com",
                    "grant_id": "",
                    "grant_mode": "permanent",
                    "caller_fingerprint": "",
                    "caller_ephemeral_pub": "eph-pub-b64",
                    "caller_long_term_fp": "lt-fp-1",
                    "connected_at": 1700000000,
                    "auth_method": "pair_code",
                    "grant_session_expires_at": "2020-01-01T00:00:00Z"
                },
                {
                    "client_instance_id": "perm-revoked-02",
                    "device_name": "revoked-box",
                    "platform": "linux",
                    "relay_url": "https://relay.example.com",
                    "grant_mode": "permanent",
                    "caller_fingerprint": "fp-caller-2",
                    "caller_ephemeral_pub": "eph-pub-b64-2",
                    "connected_at": 1700000001,
                    "revoked": true,
                    "grant_session_expires_at": "2099-01-01T00:00:00Z"
                },
                {
                    "client_instance_id": "perm-status-revoked-03",
                    "device_name": "status-revoked-box",
                    "platform": "linux",
                    "relay_url": "https://relay.example.com",
                    "grant_mode": "permanent",
                    "caller_fingerprint": "fp-caller-3",
                    "caller_ephemeral_pub": "eph-pub-b64-3",
                    "connected_at": 1700000002,
                    "status": "revoked",
                    "grant_session_expires_at": "2020-01-01T00:00:00Z"
                },
                {
                    "client_instance_id": "perm-no-refresh-04",
                    "device_name": "incomplete-perm-box",
                    "platform": "linux",
                    "relay_url": "https://relay.example.com",
                    "grant_mode": "permanent",
                    "caller_fingerprint": "fp-caller-4",
                    "connected_at": 1700000003,
                    "grant_session_expires_at": "2020-01-01T00:00:00Z"
                },
                {
                    "client_instance_id": "once-expired-05",
                    "device_name": "once-box",
                    "platform": "linux",
                    "relay_url": "https://relay.example.com",
                    "grant_mode": "once",
                    "caller_fingerprint": "fp-caller-5",
                    "caller_ephemeral_pub": "eph-pub-b64-5",
                    "connected_at": 1700000004,
                    "grant_session_expires_at": "2020-01-01T00:00:00Z"
                },
                {
                    "client_instance_id": "temp-expired-06",
                    "device_name": "temp-box",
                    "platform": "linux",
                    "relay_url": "https://relay.example.com",
                    "grant_mode": "temporary",
                    "caller_fingerprint": "fp-caller-6",
                    "caller_ephemeral_pub": "eph-pub-b64-6",
                    "connected_at": 1700000005,
                    "grant_session_expires_at": "2020-01-01T00:00:00Z"
                }
            ]
        });
        std::fs::write(
            temp.path().join(REMOTE_CONNECTIONS_FILE),
            serde_json::to_string(&payload).unwrap(),
        )
        .unwrap();

        let devices = list_managed_devices(temp.path());
        let by_id = |id: &str| {
            devices
                .iter()
                .find(|d| d.id == id)
                .cloned()
                .expect("device present")
        };

        assert!(!by_id("perm-refreshable-01").expired);
        let resolved =
            resolve_remote_device_selector(temp.path(), "eden-macmini").expect("permanent ready");
        assert_eq!(resolved.id, "perm-refreshable-01");
        assert!(!resolved.expired);

        assert!(by_id("perm-revoked-02").expired);
        assert!(resolve_remote_device_selector(temp.path(), "revoked-box")
            .unwrap_err()
            .contains("expired"));

        assert!(by_id("perm-status-revoked-03").expired);
        assert!(
            resolve_remote_device_selector(temp.path(), "status-revoked-box")
                .unwrap_err()
                .contains("expired")
        );

        assert!(by_id("perm-no-refresh-04").expired);
        assert!(
            resolve_remote_device_selector(temp.path(), "incomplete-perm-box")
                .unwrap_err()
                .contains("expired")
        );

        assert!(by_id("once-expired-05").expired);
        assert!(resolve_remote_device_selector(temp.path(), "once-box")
            .unwrap_err()
            .contains("expired"));

        assert!(by_id("temp-expired-06").expired);
        assert!(resolve_remote_device_selector(temp.path(), "temp-box")
            .unwrap_err()
            .contains("expired"));
    }
}
