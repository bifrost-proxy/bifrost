use std::collections::BTreeMap;
#[cfg(test)]
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use bifrost_core::{BifrostError, Result};
use bifrost_storage::LocalSecretKey;
use serde::{Deserialize, Serialize};

use super::RuntimeInfo;

pub const RUNTIME_ENV_FILE_NAME: &str = "runtime-env.json";

/// Environment variables that activate extra listeners (HTTPS, SS, Trojan,
/// Hysteria 2, TUIC, WireGuard, policy feeds, or dedicated Admin HTTPS).
/// Only key names are recorded in `runtime.json` (never values/secrets).
pub const ENV_CONFIGURED_LISTENER_KEYS: &[&str] = &[
    "BIFROST_POLICY_LISTEN",
    "BIFROST_POLICY_FEEDS",
    "BIFROST_HTTPS_LISTEN",
    "BIFROST_SS_LISTEN",
    "BIFROST_TROJAN_LISTEN",
    "BIFROST_HYSTERIA2_LISTEN",
    "BIFROST_TUIC_LISTEN",
    "BIFROST_WIREGUARD_LISTEN",
    "BIFROST_ADMIN_HTTPS_LISTEN",
    "BIFROST_ADMIN_HTTPS_NAME",
    "BIFROST_ADMIN_HTTPS_CERT",
    "BIFROST_ADMIN_HTTPS_KEY",
];

const PRESERVED_RUNTIME_ENV_PREFIXES: &[&str] = &[
    "BIFROST_HTTPS_",
    "BIFROST_SS_",
    "BIFROST_TROJAN_",
    "BIFROST_HYSTERIA2_",
    "BIFROST_TUIC_",
    "BIFROST_WIREGUARD_",
    "BIFROST_POLICY_",
    "BIFROST_ADMIN_HTTPS_",
    "BIFROST_PROXY_",
];

const PRESERVED_RUNTIME_ENV_EXACT_KEYS: &[&str] = &[
    "BIFROST_DATA_DIR",
    "BIFROST_REMOTE_DIR",
    "BIFROST_DISABLE_TRAY",
    "BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT",
    "BIFROST_PROCESS_ATTRIBUTION",
    "BIFROST_BACKGROUND_PROCESS_RESOLUTION_CONCURRENCY",
    "BIFROST_PROCESS_RESOLUTION_CONCURRENCY",
    "BIFROST_APP_POLICY_PROCESS_RESOLUTION_RETRIES",
    "BIFROST_APP_POLICY_PROCESS_RESOLUTION_DELAY_MS",
    "BIFROST_UPSTREAM_MAX_INFLIGHT_GLOBAL",
    "BIFROST_UPSTREAM_MAX_INFLIGHT_PER_PARTITION",
    "BIFROST_UPSTREAM_CONNECT_CONCURRENCY",
    "BIFROST_BODY_STORE_BACKGROUND_CONCURRENCY",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceManagerKind {
    Systemd,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeServiceManager {
    pub kind: ServiceManagerKind,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub unit: Option<String>,
    #[serde(default)]
    pub user_scope: bool,
}

impl RuntimeServiceManager {
    pub fn unit_display(&self) -> &str {
        self.unit.as_deref().unwrap_or("systemd service")
    }

    pub fn restart_command_display(&self) -> String {
        match (self.kind, self.unit.as_deref(), self.user_scope) {
            (ServiceManagerKind::Systemd, Some(unit), true) => {
                format!("systemctl --user restart {unit}")
            }
            (ServiceManagerKind::Systemd, Some(unit), false) => {
                format!("sudo systemctl restart {unit}")
            }
            (ServiceManagerKind::Systemd, None, true) => {
                "systemctl --user restart <your-bifrost-service>".to_string()
            }
            (ServiceManagerKind::Systemd, None, false) => {
                "sudo systemctl restart <your-bifrost-service>".to_string()
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeLaunchMetadata {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub service_manager: Option<RuntimeServiceManager>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_configured_listeners: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub access_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub whitelist: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub super_performance_mode: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub no_tray: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EncryptedRuntimeEnvSnapshot {
    pid: u32,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    started_at_ms: Option<u64>,
    encrypted_env: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SupervisedUpgradeRestartPlan {
    SkipDifferentExecutable {
        unit_display: String,
        running_binary: PathBuf,
        upgraded_binary: PathBuf,
        restart_command: String,
    },
    DelegateToServiceManager {
        manager: RuntimeServiceManager,
    },
}

pub fn is_preserved_runtime_env_key(key: &str) -> bool {
    PRESERVED_RUNTIME_ENV_EXACT_KEYS.contains(&key)
        || PRESERVED_RUNTIME_ENV_PREFIXES
            .iter()
            .any(|prefix| key.starts_with(prefix))
}

pub fn collect_preserved_runtime_env_from<I, K, V>(vars: I) -> BTreeMap<String, String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut collected = BTreeMap::new();
    for (key, value) in vars {
        let key = key.as_ref();
        if is_preserved_runtime_env_key(key) {
            collected.insert(key.to_string(), value.as_ref().to_string());
        }
    }
    collected
}

pub fn collect_current_preserved_runtime_env() -> BTreeMap<String, String> {
    collect_preserved_runtime_env_from(std::env::vars())
}

pub fn collect_env_configured_listener_keys_from<I, K, V>(vars: I) -> Vec<String>
where
    I: IntoIterator<Item = (K, V)>,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut keys: Vec<String> = vars
        .into_iter()
        .filter_map(|(key, _)| {
            let key = key.as_ref();
            ENV_CONFIGURED_LISTENER_KEYS
                .contains(&key)
                .then(|| key.to_string())
        })
        .collect();
    keys.sort();
    keys.dedup();
    keys
}

pub fn collect_current_env_configured_listener_keys() -> Vec<String> {
    collect_env_configured_listener_keys_from(std::env::vars())
}

#[cfg(any(target_os = "linux", test))]
pub fn parse_systemd_cgroup(content: &str) -> Option<(String, bool)> {
    for line in content.lines() {
        let mut parts = line.splitn(3, ':');
        let _hierarchy = parts.next()?;
        let controllers = parts.next()?;
        let path = parts.next()?.trim();
        if !(controllers.is_empty() || controllers.contains("systemd")) {
            continue;
        }
        let user_scope = path.contains("/user@") || path.starts_with("/user.slice/");
        for segment in path.rsplit('/') {
            if is_valid_systemd_service_unit(segment) {
                return Some((segment.to_string(), user_scope));
            }
        }
    }
    None
}

#[cfg(any(target_os = "linux", test))]
const IGNORED_SYSTEMD_SERVICE_UNITS: &[&str] = &[
    "sshd.service",
    "ssh.service",
    "cron.service",
    "crond.service",
    "docker.service",
    "containerd.service",
];

#[cfg(any(target_os = "linux", test))]
fn is_valid_systemd_service_unit(segment: &str) -> bool {
    segment.ends_with(".service")
        && !segment.starts_with("user@")
        && !segment.starts_with("actions.runner.")
        && !segment.starts_with("systemd-")
        && !IGNORED_SYSTEMD_SERVICE_UNITS.contains(&segment)
        && !segment.starts_with('-')
        && !segment.is_empty()
        && segment
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_' | '@' | ':'))
}

#[cfg(any(target_os = "linux", test))]
pub fn parse_proc_stat_ppid(stat: &str) -> Option<u32> {
    let after_comm = stat.rsplit_once(')')?.1;
    // Fields after ')': state (0), ppid (1), ...
    after_comm.split_whitespace().nth(1)?.parse::<u32>().ok()
}

#[cfg(any(target_os = "linux", test))]
pub fn is_systemd_parent(ppid: u32, parent_comm: Option<&str>) -> bool {
    ppid == 1 || parent_comm.is_some_and(|comm| comm.trim() == "systemd")
}

#[cfg(any(target_os = "linux", test))]
fn process_parent_is_systemd_with(
    pid: u32,
    read_stat: impl FnOnce(u32) -> Option<String>,
    read_comm: impl FnOnce(u32) -> Option<String>,
) -> bool {
    let Some(ppid) = read_stat(pid).and_then(|stat| parse_proc_stat_ppid(&stat)) else {
        return false;
    };
    ppid == 1 || is_systemd_parent(ppid, read_comm(ppid).as_deref())
}

#[cfg(target_os = "linux")]
fn process_parent_is_systemd(pid: u32) -> bool {
    process_parent_is_systemd_with(
        pid,
        |id| fs::read_to_string(format!("/proc/{id}/stat")).ok(),
        |ppid| fs::read_to_string(format!("/proc/{ppid}/comm")).ok(),
    )
}

#[cfg(any(target_os = "linux", test))]
pub fn parse_systemd_main_pid(output: &str) -> Option<u32> {
    output.trim().parse::<u32>().ok().filter(|pid| *pid > 0)
}

#[cfg(any(target_os = "linux", test))]
fn systemd_unit_owns_pid_with(
    unit: &str,
    user_scope: bool,
    pid: u32,
    run_show: impl FnOnce(&[&str]) -> Option<String>,
) -> bool {
    let args: Vec<&str> = if user_scope {
        vec!["--user", "show", "--property=MainPID", "--value", unit]
    } else {
        vec!["show", "--property=MainPID", "--value", unit]
    };
    run_show(&args).and_then(|out| parse_systemd_main_pid(&out)) == Some(pid)
}

#[cfg(target_os = "linux")]
fn systemd_unit_owns_pid(unit: &str, user_scope: bool, pid: u32) -> bool {
    systemd_unit_owns_pid_with(unit, user_scope, pid, |args| {
        let output = Command::new("systemctl").args(args).output().ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    })
}

#[cfg(test)]
pub fn detect_systemd_from(
    invocation_id: Option<&str>,
    cgroup_content: Option<&str>,
) -> Option<RuntimeServiceManager> {
    detect_systemd_from_with_owner(invocation_id, cgroup_content, |_, _| true)
}

#[cfg(any(target_os = "linux", test))]
pub fn detect_systemd_from_with_owner(
    invocation_id: Option<&str>,
    cgroup_content: Option<&str>,
    unit_owns_pid: impl FnOnce(&str, bool) -> bool,
) -> Option<RuntimeServiceManager> {
    if let Some((unit, user_scope)) = cgroup_content.and_then(parse_systemd_cgroup) {
        if unit_owns_pid(&unit, user_scope) {
            return Some(RuntimeServiceManager {
                kind: ServiceManagerKind::Systemd,
                unit: Some(unit),
                user_scope,
            });
        }
        return None;
    }
    let has_invocation = invocation_id.is_some_and(|value| !value.trim().is_empty());
    has_invocation.then_some(RuntimeServiceManager {
        kind: ServiceManagerKind::Systemd,
        unit: None,
        user_scope: false,
    })
}

pub fn detect_current_service_manager() -> Option<RuntimeServiceManager> {
    #[cfg(target_os = "linux")]
    {
        let pid = std::process::id();
        if !process_parent_is_systemd(pid) {
            return None;
        }
        let invocation_id = std::env::var("INVOCATION_ID").ok();
        let cgroup = fs::read_to_string("/proc/self/cgroup").ok();
        detect_systemd_from_with_owner(
            invocation_id.as_deref(),
            cgroup.as_deref(),
            |unit, user_scope| systemd_unit_owns_pid(unit, user_scope, pid),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

pub fn resolve_runtime_service_manager(runtime: &RuntimeInfo) -> Option<RuntimeServiceManager> {
    resolve_pid_service_manager(runtime.pid, Some(runtime))
}

pub fn resolve_pid_service_manager(
    pid: u32,
    runtime: Option<&RuntimeInfo>,
) -> Option<RuntimeServiceManager> {
    if let Some(manager) = runtime.and_then(|info| info.launch.service_manager.clone()) {
        return Some(manager);
    }
    if runtime.is_some_and(|info| {
        !matches!(
            info.start_mode,
            super::RuntimeStartMode::Foreground | super::RuntimeStartMode::Unknown
        )
    }) {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        if !process_parent_is_systemd(pid) {
            return None;
        }
        let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok();
        detect_systemd_from_with_owner(None, cgroup.as_deref(), |unit, user_scope| {
            systemd_unit_owns_pid(unit, user_scope, pid)
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

pub fn paths_refer_to_same_executable(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub fn plan_supervised_upgrade_restart(
    runtime: Option<&RuntimeInfo>,
    manager: &RuntimeServiceManager,
    restart_executable: &Path,
) -> SupervisedUpgradeRestartPlan {
    if let Some(running_binary) = runtime.and_then(|info| info.binary_path.as_ref()) {
        if !paths_refer_to_same_executable(running_binary, restart_executable) {
            return SupervisedUpgradeRestartPlan::SkipDifferentExecutable {
                unit_display: manager.unit_display().to_string(),
                running_binary: running_binary.clone(),
                upgraded_binary: restart_executable.to_path_buf(),
                restart_command: manager.restart_command_display(),
            };
        }
    }
    SupervisedUpgradeRestartPlan::DelegateToServiceManager {
        manager: manager.clone(),
    }
}

pub fn restart_systemd_service(manager: &RuntimeServiceManager) -> Result<()> {
    #[cfg(unix)]
    let is_root = unsafe { libc::geteuid() == 0 };
    #[cfg(not(unix))]
    let is_root = false;

    restart_systemd_service_with(manager, is_root, |program, args| {
        let output = Command::new(program).args(args).output()?;
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok((
            output.status.success(),
            if !stderr.is_empty() { stderr } else { stdout },
        ))
    })
}

pub fn restart_systemd_service_with<F>(
    manager: &RuntimeServiceManager,
    is_root: bool,
    mut run_command: F,
) -> Result<()>
where
    F: FnMut(&str, &[&str]) -> std::io::Result<(bool, String)>,
{
    let Some(unit) = manager.unit.as_deref() else {
        return Err(BifrostError::Config(format!(
            "Running proxy is managed by systemd, but its unit name could not be determined. Restart it via systemd instead: {}",
            manager.restart_command_display()
        )));
    };

    let (program, args): (&str, Vec<&str>) = if manager.user_scope {
        ("systemctl", vec!["--user", "restart", unit])
    } else if is_root {
        ("systemctl", vec!["restart", unit])
    } else {
        ("sudo", vec!["-n", "systemctl", "restart", unit])
    };

    match run_command(program, &args) {
        Ok((true, _)) => Ok(()),
        Ok((false, detail)) => {
            let detail_suffix = if detail.is_empty() {
                String::new()
            } else {
                format!(" ({detail})")
            };
            Err(BifrostError::Config(format!(
                "Could not restart systemd service `{unit}` automatically{detail_suffix}. Restart it with: {}",
                manager.restart_command_display()
            )))
        }
        Err(error) => Err(BifrostError::Config(format!(
            "Could not run `{program}` to restart systemd service `{unit}` ({error}). Restart it with: {}",
            manager.restart_command_display()
        ))),
    }
}

pub fn runtime_env_file_for(data_dir: &Path) -> PathBuf {
    data_dir.join(RUNTIME_ENV_FILE_NAME)
}

pub fn write_runtime_env_snapshot(
    data_dir: &Path,
    pid: u32,
    started_at_ms: Option<u64>,
    env_vars: &BTreeMap<String, String>,
) -> Result<()> {
    let env_file = runtime_env_file_for(data_dir);
    if env_vars.is_empty() {
        if env_file.exists() {
            let _ = fs::remove_file(&env_file);
        }
        return Ok(());
    }

    fs::create_dir_all(data_dir)?;
    let key = LocalSecretKey::for_data_dir(data_dir)?;
    let plaintext = serde_json::to_string(env_vars).map_err(|error| {
        BifrostError::Config(format!("serialize runtime launch environment: {error}"))
    })?;
    let snapshot = EncryptedRuntimeEnvSnapshot {
        pid,
        started_at_ms,
        encrypted_env: key.encrypt_string(&plaintext)?,
    };
    let payload = serde_json::to_string_pretty(&snapshot).map_err(|error| {
        BifrostError::Config(format!("serialize encrypted runtime env snapshot: {error}"))
    })?;

    let tmp_path = data_dir.join(format!(
        ".{RUNTIME_ENV_FILE_NAME}.tmp.{}.{}",
        std::process::id(),
        pid
    ));
    let _ = fs::remove_file(&tmp_path);

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> std::io::Result<()> {
        let mut file = options.open(&tmp_path)?;
        file.write_all(payload.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(BifrostError::Io(error));
    }
    if let Err(error) = fs::rename(&tmp_path, &env_file) {
        let _ = fs::remove_file(&tmp_path);
        return Err(BifrostError::Io(error));
    }
    Ok(())
}

pub fn remove_runtime_env_snapshot_at(env_file: &Path, expected_pid: u32) -> Result<bool> {
    let Ok(content) = fs::read_to_string(env_file) else {
        return Ok(false);
    };
    let matches = serde_json::from_str::<EncryptedRuntimeEnvSnapshot>(&content)
        .ok()
        .is_some_and(|snapshot| snapshot.pid == expected_pid);
    if !matches {
        return Ok(false);
    }
    if env_file.exists() {
        fs::remove_file(env_file)?;
    }
    Ok(true)
}

pub fn parse_proc_environ_bytes(bytes: &[u8]) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    for entry in bytes.split(|byte| *byte == 0) {
        let Ok(text) = std::str::from_utf8(entry) else {
            continue;
        };
        let Some((key, value)) = text.split_once('=') else {
            continue;
        };
        if is_preserved_runtime_env_key(key) {
            vars.insert(key.to_string(), value.to_string());
        }
    }
    vars
}

pub fn load_preserved_runtime_env_for_restart(
    data_dir: &Path,
    runtime: Option<&RuntimeInfo>,
) -> Result<BTreeMap<String, String>> {
    load_preserved_runtime_env_for_restart_with(
        data_dir,
        runtime,
        |pid| {
            #[cfg(target_os = "linux")]
            {
                fs::read(format!("/proc/{pid}/environ")).ok()
            }
            #[cfg(not(target_os = "linux"))]
            {
                let _ = pid;
                None
            }
        },
        |key| std::env::var_os(key).is_some(),
    )
}

pub fn load_preserved_runtime_env_for_restart_with(
    data_dir: &Path,
    runtime: Option<&RuntimeInfo>,
    read_proc_environ: impl FnOnce(u32) -> Option<Vec<u8>>,
    caller_has_env: impl Fn(&str) -> bool,
) -> Result<BTreeMap<String, String>> {
    let Some(runtime) = runtime else {
        return Ok(BTreeMap::new());
    };

    let mut recovered = read_matching_runtime_env_snapshot(data_dir, runtime)?;
    if recovered.is_none() {
        if let Some(raw) = read_proc_environ(runtime.pid) {
            let parsed = parse_proc_environ_bytes(&raw);
            if !parsed.is_empty() {
                recovered = Some(parsed);
            }
        }
    }

    let recovered = recovered.unwrap_or_default();
    let missing_listeners: Vec<&str> = runtime
        .launch
        .env_configured_listeners
        .iter()
        .map(String::as_str)
        .filter(|key| !recovered.contains_key(*key) && !caller_has_env(key))
        .collect();
    if !missing_listeners.is_empty() {
        return Err(BifrostError::Config(format!(
            "Running proxy (PID {}) uses environment-configured listeners ({}), but their startup environment could not be recovered. Refusing to restart without them; export those environment variables or restart via your process supervisor.",
            runtime.pid,
            missing_listeners.join(", ")
        )));
    }

    Ok(recovered)
}

fn read_matching_runtime_env_snapshot(
    data_dir: &Path,
    runtime: &RuntimeInfo,
) -> Result<Option<BTreeMap<String, String>>> {
    let env_file = runtime_env_file_for(data_dir);
    let content = match fs::read_to_string(&env_file) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(BifrostError::Io(error)),
    };
    let snapshot: EncryptedRuntimeEnvSnapshot =
        serde_json::from_str(&content).map_err(|error| {
            BifrostError::Config(format!(
                "parse runtime launch environment snapshot: {error}"
            ))
        })?;
    if snapshot.pid != runtime.pid
        || matches!(
            bifrost_core::start_times_match(runtime.started_at_ms, snapshot.started_at_ms),
            bifrost_core::StartTimeMatch::Mismatch { .. }
        )
    {
        return Ok(None);
    }
    let key = LocalSecretKey::for_data_dir(data_dir)?;
    let decrypted = key.decrypt_string(&snapshot.encrypted_env)?;
    let parsed: BTreeMap<String, String> = serde_json::from_str(&decrypted).map_err(|error| {
        BifrostError::Config(format!(
            "decode decrypted runtime launch environment snapshot: {error}"
        ))
    })?;
    Ok(Some(collect_preserved_runtime_env_from(parsed)))
}

pub fn apply_preserved_runtime_env(command: &mut Command, preserved: &BTreeMap<String, String>) {
    apply_preserved_runtime_env_with(command, preserved, |key| std::env::var_os(key).is_some());
}

pub fn apply_preserved_runtime_env_with(
    command: &mut Command,
    preserved: &BTreeMap<String, String>,
    caller_has_env: impl Fn(&str) -> bool,
) {
    for (key, value) in preserved {
        if !caller_has_env(key) {
            command.env(key, value);
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn apply_preserved_runtime_env_to_current_process(preserved: &BTreeMap<String, String>) {
    for (key, value) in preserved {
        if std::env::var_os(key).is_none() {
            std::env::set_var(key, value);
        }
    }
}

pub fn runtime_launch_extra_args(runtime: &RuntimeInfo) -> Vec<String> {
    let mut args = Vec::new();
    if let Some(mode) = runtime.listener_mode {
        args.push(
            match mode {
                bifrost_storage::ListenerMode::Vpn => "--vpn",
                bifrost_storage::ListenerMode::Https => "--https",
            }
            .to_string(),
        );
    }
    if let Some(ref access_mode) = runtime.launch.access_mode {
        args.push("--access-mode".to_string());
        args.push(access_mode.clone());
    }
    if let Some(ref whitelist) = runtime.launch.whitelist {
        if !whitelist.is_empty() {
            args.push("--whitelist".to_string());
            args.push(whitelist.join(","));
        }
    }
    if runtime.launch.super_performance_mode == Some(true) {
        args.push("--super-performance-mode".to_string());
    }
    #[cfg(not(target_os = "linux"))]
    if runtime.launch.no_tray == Some(true) {
        args.push("--no-tray".to_string());
    }
    args
}

pub fn append_runtime_launch_extra_args_os(argv: &mut Vec<OsString>, runtime: &RuntimeInfo) {
    for arg in runtime_launch_extra_args(runtime) {
        argv.push(OsString::from(arg));
    }
}

#[cfg(test)]
pub fn command_has_env_key(command: &Command, key: &str) -> bool {
    command
        .get_envs()
        .any(|(env_key, val)| env_key == OsStr::new(key) && val.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::RuntimeStartMode;

    #[test]
    fn parses_systemd_system_and_user_cgroups_and_ignores_interactive_sessions() {
        assert_eq!(
            parse_systemd_cgroup("0::/system.slice/bifrost.service\n"),
            Some(("bifrost.service".to_string(), false))
        );
        assert_eq!(
            parse_systemd_cgroup("1:name=systemd:/system.slice/bifrost-sg.service\n0::/\n"),
            Some(("bifrost-sg.service".to_string(), false))
        );
        assert_eq!(
            parse_systemd_cgroup(
                "0::/user.slice/user-1000.slice/user@1000.service/app.slice/bifrost.service\n"
            ),
            Some(("bifrost.service".to_string(), true))
        );
        assert_eq!(
            parse_systemd_cgroup("0::/user.slice/user-1000.slice/session-42.scope\n"),
            None
        );
        assert_eq!(
            parse_systemd_cgroup("0::/user.slice/user-1000.slice/user@1000.service/init.scope\n"),
            None
        );
        assert_eq!(
            parse_systemd_cgroup("0::/system.slice/bifrost@sg.service\n"),
            Some(("bifrost@sg.service".to_string(), false))
        );
        assert_eq!(
            parse_systemd_cgroup(
                "0::/system.slice/actions.runner.bifrost-proxy-bifrost.ubuntu.service\n"
            ),
            None
        );
        assert_eq!(
            parse_systemd_cgroup("0::/system.slice/sshd.service\n"),
            None
        );
        assert_eq!(
            parse_systemd_cgroup("0::/system.slice/systemd-journald.service\n"),
            None
        );
        assert_eq!(
            parse_systemd_cgroup("0::/system.slice/-invalid.service\n"),
            None
        );
        assert_eq!(
            parse_systemd_cgroup("0::/system.slice/bad unit.service\n"),
            None
        );
        assert_eq!(
            parse_systemd_cgroup("2:cpu:/system.slice/bifrost.service\n"),
            None
        );

        assert_eq!(
            parse_proc_stat_ppid("1234 (bifrost) S 1 1234 1234 0"),
            Some(1)
        );
        assert_eq!(
            parse_proc_stat_ppid("1234 (my (prog)) S 987 1234 1234 0"),
            Some(987)
        );
        assert_eq!(parse_proc_stat_ppid("malformed"), None);
        assert!(is_systemd_parent(1, None));
        assert!(is_systemd_parent(2048, Some("systemd\n")));
        assert!(!is_systemd_parent(2048, Some("Runner.Worker\n")));
        assert!(!is_systemd_parent(2048, None));
    }

    #[test]
    fn detects_systemd_from_cgroup_or_invocation_id() {
        let system =
            detect_systemd_from(Some("inv-123"), Some("0::/system.slice/bifrost.service\n"))
                .expect("system unit detected");
        assert_eq!(system.kind, ServiceManagerKind::Systemd);
        assert_eq!(system.unit.as_deref(), Some("bifrost.service"));
        assert!(!system.user_scope);
        assert_eq!(
            system.restart_command_display(),
            "sudo systemctl restart bifrost.service"
        );

        let user = detect_systemd_from(
            Some("inv-456"),
            Some("0::/user.slice/user-1000.slice/user@1000.service/app.slice/bifrost.service\n"),
        )
        .expect("user unit detected");
        assert!(user.user_scope);
        assert_eq!(
            user.restart_command_display(),
            "systemctl --user restart bifrost.service"
        );

        let invocation_only =
            detect_systemd_from(Some("inv-789"), None).expect("invocation fallback");
        assert_eq!(invocation_only.unit, None);
        assert_eq!(invocation_only.unit_display(), "systemd service");
        assert!(invocation_only
            .restart_command_display()
            .contains("sudo systemctl restart"));

        let user_unknown = RuntimeServiceManager {
            kind: ServiceManagerKind::Systemd,
            unit: None,
            user_scope: true,
        };
        assert!(user_unknown
            .restart_command_display()
            .contains("systemctl --user restart"));

        assert!(detect_systemd_from(Some("   "), None).is_none());
        assert!(detect_systemd_from(None, None).is_none());

        assert_eq!(parse_systemd_main_pid("1717447\n"), Some(1717447));
        assert_eq!(parse_systemd_main_pid("0\n"), None);
        assert_eq!(parse_systemd_main_pid("invalid"), None);
        assert!(detect_systemd_from_with_owner(
            Some("inv-runner"),
            Some("0::/system.slice/hosted-runner.service\n"),
            |_, _| false,
        )
        .is_none());

        assert!(process_parent_is_systemd_with(
            10,
            |_| Some("10 (bifrost) S 1 10 10 0".to_string()),
            |_| None
        ));
        assert!(process_parent_is_systemd_with(
            10,
            |_| Some("10 (bifrost) S 42 10 10 0".to_string()),
            |ppid| {
                assert_eq!(ppid, 42);
                Some("systemd\n".to_string())
            }
        ));
        assert!(!process_parent_is_systemd_with(10, |_| None, |_| None));
        assert!(!process_parent_is_systemd_with(
            10,
            |_| Some("10 (bifrost) S 42 10 10 0".to_string()),
            |_| Some("bash\n".to_string())
        ));

        assert!(systemd_unit_owns_pid_with(
            "bifrost.service",
            false,
            1717,
            |args| {
                assert_eq!(
                    args,
                    &["show", "--property=MainPID", "--value", "bifrost.service"]
                );
                Some("1717\n".to_string())
            }
        ));
        assert!(systemd_unit_owns_pid_with(
            "bifrost.service",
            true,
            1717,
            |args| {
                assert_eq!(
                    args,
                    &[
                        "--user",
                        "show",
                        "--property=MainPID",
                        "--value",
                        "bifrost.service"
                    ]
                );
                Some("1717\n".to_string())
            }
        ));
        assert!(!systemd_unit_owns_pid_with(
            "bifrost.service",
            false,
            1717,
            |_| Some("9999\n".to_string())
        ));
        assert!(!systemd_unit_owns_pid_with(
            "bifrost.service",
            false,
            1717,
            |_| None
        ));
        #[cfg(target_os = "linux")]
        {
            assert!(!systemd_unit_owns_pid(
                "bifrost-nonexistent-unit-coverage-check.service",
                false,
                std::process::id()
            ));
            assert!(!process_parent_is_systemd(u32::MAX));
            assert!(resolve_pid_service_manager(std::process::id(), None).is_none());
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            let key = "BIFROST_HYSTERIA2_COVERAGE_APPLY_ENV_TEST";
            std::env::remove_var(key);
            let vars = BTreeMap::from([(key.to_string(), "1".to_string())]);
            apply_preserved_runtime_env_to_current_process(&vars);
            assert_eq!(std::env::var(key).ok().as_deref(), Some("1"));
            let override_vars = BTreeMap::from([(key.to_string(), "2".to_string())]);
            apply_preserved_runtime_env_to_current_process(&override_vars);
            assert_eq!(
                std::env::var(key).ok().as_deref(),
                Some("1"),
                "existing caller env must not be overwritten"
            );
            std::env::remove_var(key);
        }
    }

    #[test]
    fn preserves_only_allowlisted_runtime_env_vars_and_listener_names() {
        let sample = [
            ("BIFROST_HTTPS_LISTEN", "0.0.0.0:443"),
            ("BIFROST_HYSTERIA2_LISTEN", "0.0.0.0:8445"),
            ("BIFROST_HYSTERIA2_USERS", r#"{"u":"secret"}"#),
            ("BIFROST_TUIC_LISTEN", "0.0.0.0:8446"),
            ("BIFROST_PROXY_SG_ENDPOINT", "trojan://1.2.3.4:8443"),
            ("BIFROST_DATA_DIR", "/var/lib/bifrost"),
            ("BIFROST_REMOTE_DIR", "/mnt/controller"),
            ("BIFROST_DISABLE_TRAY", "1"),
            ("BIFROST_DETACHED_DAEMON_CHILD", "1"),
            ("BIFROST_DESKTOP_CORE", "1"),
            ("BIFROST_SYSTEM_PROXY_INTENT_REVISION_INTERNAL", "5"),
            ("BIFROST_TEST_FOO", "bar"),
            ("PATH", "/usr/bin"),
        ];

        let preserved = collect_preserved_runtime_env_from(sample);
        assert_eq!(preserved.len(), 8);
        assert_eq!(preserved["BIFROST_REMOTE_DIR"], "/mnt/controller");
        assert_eq!(
            preserved.get("BIFROST_HYSTERIA2_USERS").map(String::as_str),
            Some(r#"{"u":"secret"}"#)
        );
        assert_eq!(
            preserved
                .get("BIFROST_PROXY_SG_ENDPOINT")
                .map(String::as_str),
            Some("trojan://1.2.3.4:8443")
        );
        assert!(!preserved.contains_key("BIFROST_DETACHED_DAEMON_CHILD"));
        assert!(!preserved.contains_key("BIFROST_DESKTOP_CORE"));
        assert!(!preserved.contains_key("BIFROST_TEST_FOO"));
        assert!(!preserved.contains_key("PATH"));

        let listener_keys = collect_env_configured_listener_keys_from(sample);
        assert_eq!(
            listener_keys,
            vec![
                "BIFROST_HTTPS_LISTEN",
                "BIFROST_HYSTERIA2_LISTEN",
                "BIFROST_TUIC_LISTEN",
            ]
        );
    }

    #[test]
    fn encrypted_runtime_env_snapshot_roundtrips_and_fails_closed_when_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut runtime = RuntimeInfo::new(
            4242,
            9900,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Daemon,
        );
        runtime.started_at_ms = Some(1_700_000_000_000);
        runtime.launch.env_configured_listeners = vec![
            "BIFROST_HYSTERIA2_LISTEN".to_string(),
            "BIFROST_TUIC_LISTEN".to_string(),
        ];

        let env_vars = BTreeMap::from([
            (
                "BIFROST_HYSTERIA2_LISTEN".to_string(),
                "0.0.0.0:8445".to_string(),
            ),
            (
                "BIFROST_HYSTERIA2_PASSWORD".to_string(),
                "super-secret-pw".to_string(),
            ),
            (
                "BIFROST_TUIC_LISTEN".to_string(),
                "0.0.0.0:8446".to_string(),
            ),
        ]);
        write_runtime_env_snapshot(dir.path(), runtime.pid, runtime.started_at_ms, &env_vars)
            .expect("write encrypted env snapshot");

        let raw = fs::read_to_string(runtime_env_file_for(dir.path())).expect("read env file");
        assert!(
            !raw.contains("super-secret-pw"),
            "runtime-env.json must encrypt secrets on disk"
        );
        assert!(raw.contains("bifrost-local-secret:"));

        let loaded = load_preserved_runtime_env_for_restart_with(
            dir.path(),
            Some(&runtime),
            |_| None,
            |_| false,
        )
        .expect("decrypt snapshot");
        assert_eq!(loaded, env_vars);

        let mut command = Command::new("bifrost");
        apply_preserved_runtime_env_with(&mut command, &loaded, |key| key == "BIFROST_TUIC_LISTEN");
        assert!(command_has_env_key(&command, "BIFROST_HYSTERIA2_LISTEN"));
        assert!(command_has_env_key(&command, "BIFROST_HYSTERIA2_PASSWORD"));
        assert!(
            !command_has_env_key(&command, "BIFROST_TUIC_LISTEN"),
            "explicit caller env must not be overwritten"
        );

        // Removing with wrong PID leaves file intact; matching PID deletes it.
        assert!(!remove_runtime_env_snapshot_at(&runtime_env_file_for(dir.path()), 9999).unwrap());
        assert!(runtime_env_file_for(dir.path()).exists());
        assert!(remove_runtime_env_snapshot_at(&runtime_env_file_for(dir.path()), 4242).unwrap());
        assert!(!runtime_env_file_for(dir.path()).exists());

        // Without snapshot or /proc fallback, fail closed when listeners were env-configured.
        let err = load_preserved_runtime_env_for_restart_with(
            dir.path(),
            Some(&runtime),
            |_| None,
            |_| false,
        )
        .expect_err("must refuse restart without env-configured listener vars");
        assert!(err.to_string().contains("BIFROST_HYSTERIA2_LISTEN"));
        assert!(err.to_string().contains("BIFROST_TUIC_LISTEN"));

        // If caller explicitly provides the listener vars, restart is allowed.
        let caller_ok = load_preserved_runtime_env_for_restart_with(
            dir.path(),
            Some(&runtime),
            |_| None,
            |key| key == "BIFROST_HYSTERIA2_LISTEN" || key == "BIFROST_TUIC_LISTEN",
        )
        .expect("caller env satisfies required listener keys");
        assert!(caller_ok.is_empty());

        // /proc/<pid>/environ fallback recovers env for legacy processes.
        let proc_bytes = b"BIFROST_HYSTERIA2_LISTEN=0.0.0.0:8445\0BIFROST_TUIC_LISTEN=0.0.0.0:8446\0UNRELATED=1\0\xff\xfe\0";
        let from_proc = load_preserved_runtime_env_for_restart_with(
            dir.path(),
            Some(&runtime),
            |_| Some(proc_bytes.to_vec()),
            |_| false,
        )
        .expect("proc environ fallback");
        assert_eq!(from_proc.len(), 2);
        assert_eq!(
            from_proc
                .get("BIFROST_HYSTERIA2_LISTEN")
                .map(String::as_str),
            Some("0.0.0.0:8445")
        );

        // Empty write removes stale snapshot.
        write_runtime_env_snapshot(dir.path(), runtime.pid, runtime.started_at_ms, &env_vars)
            .unwrap();
        assert!(runtime_env_file_for(dir.path()).exists());
        write_runtime_env_snapshot(
            dir.path(),
            runtime.pid,
            runtime.started_at_ms,
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(!runtime_env_file_for(dir.path()).exists());
    }

    #[test]
    fn mismatched_snapshot_pid_or_start_time_is_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env_vars = BTreeMap::from([(
            "BIFROST_HTTPS_LISTEN".to_string(),
            "0.0.0.0:443".to_string(),
        )]);
        write_runtime_env_snapshot(dir.path(), 100, Some(10_000), &env_vars).unwrap();

        let mut runtime = RuntimeInfo::new(100, 9900, None, None, RuntimeStartMode::Daemon);
        runtime.started_at_ms = Some(99_999);
        let loaded = load_preserved_runtime_env_for_restart_with(
            dir.path(),
            Some(&runtime),
            |_| None,
            |_| false,
        )
        .unwrap();
        assert!(loaded.is_empty());

        let loaded_none =
            load_preserved_runtime_env_for_restart_with(dir.path(), None, |_| None, |_| false)
                .unwrap();
        assert!(loaded_none.is_empty());
    }

    #[test]
    fn supervised_upgrade_plan_distinguishes_same_vs_different_executable() {
        let temp = tempfile::tempdir().expect("tempdir");
        let release_bin = temp.path().join("release-bifrost");
        let local_bin = temp.path().join("local-bifrost");
        fs::write(&release_bin, b"a").unwrap();
        fs::write(&local_bin, b"b").unwrap();

        let manager = RuntimeServiceManager {
            kind: ServiceManagerKind::Systemd,
            unit: Some("bifrost.service".to_string()),
            user_scope: false,
        };
        let mut runtime = RuntimeInfo::new(100, 9900, None, None, RuntimeStartMode::Foreground);
        runtime.binary_path = Some(release_bin.clone());

        assert_eq!(
            plan_supervised_upgrade_restart(Some(&runtime), &manager, &local_bin),
            SupervisedUpgradeRestartPlan::SkipDifferentExecutable {
                unit_display: "bifrost.service".to_string(),
                running_binary: release_bin.clone(),
                upgraded_binary: local_bin,
                restart_command: "sudo systemctl restart bifrost.service".to_string(),
            }
        );

        assert_eq!(
            plan_supervised_upgrade_restart(Some(&runtime), &manager, &release_bin),
            SupervisedUpgradeRestartPlan::DelegateToServiceManager {
                manager: manager.clone(),
            }
        );

        runtime.binary_path = None;
        assert_eq!(
            plan_supervised_upgrade_restart(Some(&runtime), &manager, &release_bin),
            SupervisedUpgradeRestartPlan::DelegateToServiceManager {
                manager: manager.clone(),
            }
        );
        assert_eq!(
            plan_supervised_upgrade_restart(None, &manager, &release_bin),
            SupervisedUpgradeRestartPlan::DelegateToServiceManager { manager }
        );
    }

    #[test]
    fn restart_systemd_service_with_handles_user_root_nonroot_and_errors() {
        let system_manager = RuntimeServiceManager {
            kind: ServiceManagerKind::Systemd,
            unit: Some("bifrost.service".to_string()),
            user_scope: false,
        };
        restart_systemd_service_with(&system_manager, true, |program, args| {
            assert_eq!(program, "systemctl");
            assert_eq!(args, &["restart", "bifrost.service"]);
            Ok((true, String::new()))
        })
        .expect("root restart succeeds");

        restart_systemd_service_with(&system_manager, false, |program, args| {
            assert_eq!(program, "sudo");
            assert_eq!(args, &["-n", "systemctl", "restart", "bifrost.service"]);
            Ok((true, String::new()))
        })
        .expect("passwordless sudo restart succeeds");

        let err = restart_systemd_service_with(&system_manager, false, |_, _| {
            Ok((false, "sudo: a password is required".to_string()))
        })
        .expect_err("non-interactive sudo failure returns actionable error");
        assert!(err
            .to_string()
            .contains("sudo systemctl restart bifrost.service"));

        let spawn_err = restart_systemd_service_with(&system_manager, true, |_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "systemctl missing",
            ))
        })
        .expect_err("spawn failure returns actionable error");
        assert!(spawn_err
            .to_string()
            .contains("sudo systemctl restart bifrost.service"));

        let user_manager = RuntimeServiceManager {
            kind: ServiceManagerKind::Systemd,
            unit: Some("bifrost.service".to_string()),
            user_scope: true,
        };
        restart_systemd_service_with(&user_manager, false, |program, args| {
            assert_eq!(program, "systemctl");
            assert_eq!(args, &["--user", "restart", "bifrost.service"]);
            Ok((true, String::new()))
        })
        .expect("user scope restart succeeds");

        let unknown_unit = RuntimeServiceManager {
            kind: ServiceManagerKind::Systemd,
            unit: None,
            user_scope: false,
        };
        assert!(
            restart_systemd_service_with(&unknown_unit, true, |_, _| Ok((true, String::new())))
                .is_err()
        );
    }

    #[test]
    fn runtime_launch_extra_args_emits_listener_mode_and_runtime_flags() {
        let mut runtime = RuntimeInfo::new(
            10,
            9900,
            None,
            Some("127.0.0.1".to_string()),
            RuntimeStartMode::Daemon,
        )
        .with_listener_mode(Some(bifrost_storage::ListenerMode::Vpn));
        runtime.launch.access_mode = Some("whitelist".to_string());
        runtime.launch.whitelist = Some(vec!["10.3.0.3".to_string(), "127.0.0.1".to_string()]);
        runtime.launch.super_performance_mode = Some(true);
        runtime.launch.no_tray = Some(true);

        #[allow(unused_mut)]
        let mut expected = vec![
            "--vpn",
            "--access-mode",
            "whitelist",
            "--whitelist",
            "10.3.0.3,127.0.0.1",
            "--super-performance-mode",
        ];
        #[cfg(not(target_os = "linux"))]
        expected.push("--no-tray");
        assert_eq!(runtime_launch_extra_args(&runtime), expected);

        let mut argv = vec![OsString::from("bifrost")];
        append_runtime_launch_extra_args_os(&mut argv, &runtime);
        assert_eq!(argv.len(), expected.len() + 1);

        let https_only = RuntimeInfo::new(11, 9900, None, None, RuntimeStartMode::Daemon)
            .with_listener_mode(Some(bifrost_storage::ListenerMode::Https));
        assert_eq!(runtime_launch_extra_args(&https_only), vec!["--https"]);
    }

    #[test]
    fn launch_env_edge_paths_cover_symlinks_corrupt_snapshots_and_helpers() {
        let temp = tempfile::tempdir().expect("tempdir");
        let real_bin = temp.path().join("real-bifrost");
        fs::write(&real_bin, b"bin").unwrap();
        let missing_bin = temp.path().join("missing-bifrost");
        assert!(paths_refer_to_same_executable(&real_bin, &real_bin));
        assert!(!paths_refer_to_same_executable(&real_bin, &missing_bin));
        #[cfg(unix)]
        {
            let link_bin = temp.path().join("link-bifrost");
            std::os::unix::fs::symlink(&real_bin, &link_bin).unwrap();
            assert!(paths_refer_to_same_executable(&real_bin, &link_bin));
        }

        let unknown_unit = RuntimeServiceManager {
            kind: ServiceManagerKind::Systemd,
            unit: None,
            user_scope: false,
        };
        assert!(restart_systemd_service(&unknown_unit).is_err());

        let runtime = RuntimeInfo::new(321, 9900, None, None, RuntimeStartMode::Daemon);
        fs::write(runtime_env_file_for(temp.path()), "not-json").unwrap();
        assert!(load_preserved_runtime_env_for_restart(temp.path(), Some(&runtime)).is_err());

        let key = LocalSecretKey::for_data_dir(temp.path()).unwrap();
        let bad_payload = EncryptedRuntimeEnvSnapshot {
            pid: runtime.pid,
            started_at_ms: runtime.started_at_ms,
            encrypted_env: key.encrypt_string("not-a-json-map").unwrap(),
        };
        fs::write(
            runtime_env_file_for(temp.path()),
            serde_json::to_string(&bad_payload).unwrap(),
        )
        .unwrap();
        assert!(load_preserved_runtime_env_for_restart(temp.path(), Some(&runtime)).is_err());

        fs::remove_file(runtime_env_file_for(temp.path())).unwrap();
        assert!(!remove_runtime_env_snapshot_at(&runtime_env_file_for(temp.path()), 321).unwrap());

        let mut cmd = Command::new("bifrost");
        let vars = BTreeMap::from([(
            "BIFROST_HYSTERIA2_TEST_UNIQUE_KEY".to_string(),
            "val".to_string(),
        )]);
        apply_preserved_runtime_env(&mut cmd, &vars);
        assert!(command_has_env_key(
            &cmd,
            "BIFROST_HYSTERIA2_TEST_UNIQUE_KEY"
        ));
        let _ = collect_current_preserved_runtime_env();
        let _ = collect_current_env_configured_listener_keys();
        let _ = detect_current_service_manager();
        assert!(resolve_runtime_service_manager(&runtime).is_none());
    }
}
