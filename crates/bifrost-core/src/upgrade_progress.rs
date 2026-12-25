//! Cross-process upgrade progress channel.
//!
//! The upgrade engine lives in `bifrost-cli`, but both the tray (also in
//! `bifrost-cli`) and the Admin server (in `bifrost-admin`) need to observe
//! upgrade progress. Because `bifrost-admin` cannot depend on `bifrost-cli`
//! (the dependency flows `bifrost-cli -> bifrost-admin -> bifrost-core`), the
//! shared state type and its file-backed channel live here in `bifrost-core`.
//!
//! The progress is persisted to `<data_dir>/upgrade-progress.json` using an
//! atomic `write tmp + rename` so readers never observe a half-written file.
//! Readers degrade to [`UpgradeProgress::idle`] on any missing/corrupt file so
//! the channel can never deadlock the UI.

use std::fs::OpenOptions;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};

/// Name of the progress file written under the data directory.
pub const PROGRESS_FILE_NAME: &str = "upgrade-progress.json";

const DESKTOP_UPGRADE_ORIGIN_PREFIX: &str = ".desktop-upgrade-origin-";
const DETACHED_UPGRADE_EXEC_PREFIX: &str = ".detached-upgrade-exec-";
const DESKTOP_UPGRADE_ORIGIN_MAX_AGE_SECS: i64 = 30;

/// One-time execution token passed from Admin to its detached upgrade child so
/// the detached updater proves it was already launched outside the caller's
/// worker process tree and does not recursively delegate back to Admin.
pub const DETACHED_UPGRADE_EXEC_TOKEN_ENV: &str = "BIFROST_DETACHED_UPGRADE_EXEC_TOKEN_INTERNAL";

/// Internal marker indicating that a detached CLI-delegated desktop updater
/// owns shutting down, replacing, and relaunching Desktop without waiting for a
/// WebView poll loop.
pub const DETACHED_DESKTOP_UPGRADE_ENV: &str = "BIFROST_DETACHED_DESKTOP_UPGRADE_INTERNAL";

/// Authoritative initiator of a desktop-channel Admin upgrade request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopUpgradeOriginKind {
    /// Triggered by the live Tauri WebView which polls progress and invokes
    /// `restart_desktop_after_update`.
    Webview,
    /// Delegated by a local CLI process running inside the Bifrost process tree
    /// where no WebView polling loop may be active.
    DetachedCli,
}

#[derive(Debug, Serialize, Deserialize)]
struct DesktopUpgradeOriginRecord {
    issued_at: String,
    kind: DesktopUpgradeOriginKind,
}

/// Default staleness threshold (seconds). An active progress whose `updated_at`
/// is older than this is considered an abandoned/crashed upgrade.
pub const DEFAULT_STALE_SECS: i64 = 120;

/// Lifecycle phases of a background upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpgradePhase {
    /// No upgrade in progress.
    Idle,
    /// Validating version / preparing.
    Checking,
    /// Downloading the release archive.
    Downloading,
    /// Extracting and atomically swapping the binary.
    Installing,
    /// Stopping the old proxy, waiting for ports, starting the new one.
    Restarting,
    /// Upgrade succeeded (new process started or awaiting UI refresh).
    Completed,
    /// Upgrade failed.
    Failed,
}

/// A snapshot of upgrade progress shared across processes via a file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpgradeProgress {
    pub phase: UpgradePhase,
    /// Download percentage in `0.0..=100.0`. Only meaningful while
    /// [`UpgradePhase::Downloading`]; `None` otherwise.
    #[serde(default)]
    pub percent: Option<f64>,
    /// Human-readable status line (English).
    #[serde(default)]
    pub message: String,
    /// Target version, e.g. `"0.0.104"`.
    #[serde(default)]
    pub target_version: Option<String>,
    /// Who initiated the upgrade: `"tray"` / `"admin"` / `"cli"`.
    #[serde(default)]
    pub source: Option<String>,
    /// Failure reason when `phase == Failed`.
    #[serde(default)]
    pub error: Option<String>,
    /// Last update timestamp (RFC3339).
    #[serde(default)]
    pub updated_at: String,
}

impl UpgradeProgress {
    /// An idle progress with the current timestamp.
    pub fn idle() -> Self {
        Self {
            phase: UpgradePhase::Idle,
            percent: None,
            message: String::new(),
            target_version: None,
            source: None,
            error: None,
            updated_at: Utc::now().to_rfc3339(),
        }
    }

    /// Build a fresh progress for the given phase, stamping `updated_at` now.
    pub fn new(phase: UpgradePhase, message: impl Into<String>) -> Self {
        Self {
            phase,
            percent: None,
            message: message.into(),
            target_version: None,
            source: None,
            error: None,
            updated_at: Utc::now().to_rfc3339(),
        }
    }

    pub fn with_target(mut self, target: Option<String>) -> Self {
        self.target_version = target;
        self
    }

    pub fn with_source(mut self, source: Option<String>) -> Self {
        self.source = source;
        self
    }

    pub fn with_percent(mut self, percent: Option<f64>) -> Self {
        self.percent = percent;
        self
    }

    pub fn with_error(mut self, error: Option<String>) -> Self {
        self.error = error;
        self
    }

    /// True when an upgrade is mid-flight (i.e. not a terminal/idle state).
    pub fn is_active(&self) -> bool {
        matches!(
            self.phase,
            UpgradePhase::Checking
                | UpgradePhase::Downloading
                | UpgradePhase::Installing
                | UpgradePhase::Restarting
        )
    }
}

impl Default for UpgradeProgress {
    fn default() -> Self {
        Self::idle()
    }
}

/// Path of the progress file under `data_dir`.
pub fn progress_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join(PROGRESS_FILE_NAME)
}

/// Read the current progress. Missing or corrupt files degrade to
/// [`UpgradeProgress::idle`].
pub fn read_progress(data_dir: &Path) -> UpgradeProgress {
    read_progress_inner(data_dir).unwrap_or_else(|_| UpgradeProgress::idle())
}

fn read_progress_inner(data_dir: &Path) -> std::io::Result<UpgradeProgress> {
    let content = read_progress_content(&progress_file_path(data_dir))?;
    serde_json::from_str(&content)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

#[cfg(not(windows))]
fn read_progress_content(path: &Path) -> std::io::Result<String> {
    std::fs::read_to_string(path)
}

#[cfg(windows)]
fn read_progress_content(path: &Path) -> std::io::Result<String> {
    for attempt in 0..WINDOWS_FILE_CONFLICT_MAX_ATTEMPTS {
        match std::fs::read_to_string(path) {
            Ok(content) => return Ok(content),
            Err(error) => {
                if !is_transient_windows_file_conflict(&error)
                    || attempt + 1 == WINDOWS_FILE_CONFLICT_MAX_ATTEMPTS
                {
                    return Err(error);
                }
                sleep_for_windows_file_conflict(attempt);
            }
        }
    }
    unreachable!("bounded Windows progress read loop must return")
}

/// Atomically write progress to `<data_dir>/upgrade-progress.json`.
///
/// Failures are swallowed: progress reporting must never break the upgrade.
pub fn write_progress(data_dir: &Path, progress: &UpgradeProgress) {
    if let Err(error) = write_progress_inner(data_dir, progress) {
        tracing::warn!(error = %error, "failed to write upgrade progress");
    }
}

fn write_progress_inner(data_dir: &Path, progress: &UpgradeProgress) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let path = progress_file_path(data_dir);
    let content = serde_json::to_string_pretty(progress)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    // Admin, CLI, the Windows replacement helper, and the relaunched desktop
    // core can briefly overlap while ownership is handed off. A fixed temp
    // name lets one writer rename another writer's file (or makes the rename
    // fail), leaving the Web UI with stale progress. NamedTempFile gives every
    // writer a unique file in the destination directory and `persist` performs
    // the platform-specific atomic replacement of an existing destination.
    let mut tmp = tempfile::NamedTempFile::new_in(data_dir)?;
    tmp.write_all(content.as_bytes())?;
    tmp.as_file().sync_all()?;
    persist_progress_temp(tmp, &path)?;
    Ok(())
}

#[cfg(not(windows))]
fn persist_progress_temp(tmp: tempfile::NamedTempFile, path: &Path) -> std::io::Result<()> {
    tmp.persist(path).map(|_| ()).map_err(|error| error.error)
}

#[cfg(windows)]
fn persist_progress_temp(mut tmp: tempfile::NamedTempFile, path: &Path) -> std::io::Result<()> {
    // MoveFileExW(MOVEFILE_REPLACE_EXISTING), used by tempfile::persist, can
    // transiently fail while another process is replacing or opening the same
    // progress file. Keep the unique source file and retry only Windows sharing
    // conflicts; permanent permission/path failures still surface immediately.
    for attempt in 0..WINDOWS_FILE_CONFLICT_MAX_ATTEMPTS {
        match tmp.persist(path) {
            Ok(_) => return Ok(()),
            Err(error) => {
                if !is_transient_windows_file_conflict(&error.error)
                    || attempt + 1 == WINDOWS_FILE_CONFLICT_MAX_ATTEMPTS
                {
                    return Err(error.error);
                }
                tmp = error.file;
                sleep_for_windows_file_conflict(attempt);
            }
        }
    }
    unreachable!("bounded Windows progress replacement loop must return")
}

#[cfg(windows)]
const WINDOWS_FILE_CONFLICT_MAX_ATTEMPTS: usize = 100;

#[cfg(windows)]
fn is_transient_windows_file_conflict(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

#[cfg(windows)]
fn sleep_for_windows_file_conflict(attempt: usize) {
    std::thread::sleep(std::time::Duration::from_millis(2 + (attempt as u64 % 7)));
}

/// Remove the progress file (best-effort).
pub fn clear_progress(data_dir: &Path) {
    let _ = std::fs::remove_file(progress_file_path(data_dir));
}

/// Issue a short-lived, one-time credential proving that a desktop Tauri
/// command initiated the next Admin upgrade request.
pub fn issue_desktop_upgrade_origin_token(data_dir: &Path) -> std::io::Result<String> {
    issue_desktop_upgrade_origin_token_with_kind(data_dir, DesktopUpgradeOriginKind::Webview)
}

/// Issue a short-lived, one-time credential proving that a local CLI process
/// with data-dir write authority delegated a desktop-owned upgrade to Admin
/// without an active WebView polling loop.
pub fn issue_detached_desktop_upgrade_origin_token(data_dir: &Path) -> std::io::Result<String> {
    issue_desktop_upgrade_origin_token_with_kind(data_dir, DesktopUpgradeOriginKind::DetachedCli)
}

fn issue_desktop_upgrade_origin_token_with_kind(
    data_dir: &Path,
    kind: DesktopUpgradeOriginKind,
) -> std::io::Result<String> {
    std::fs::create_dir_all(data_dir)?;
    clear_expired_scoped_tokens(data_dir, DESKTOP_UPGRADE_ORIGIN_PREFIX);

    let token = uuid::Uuid::new_v4().to_string();
    let path = scoped_token_path(data_dir, DESKTOP_UPGRADE_ORIGIN_PREFIX, &token);
    let payload = match kind {
        DesktopUpgradeOriginKind::Webview => Utc::now().to_rfc3339(),
        DesktopUpgradeOriginKind::DetachedCli => {
            serde_json::to_string(&DesktopUpgradeOriginRecord {
                issued_at: Utc::now().to_rfc3339(),
                kind,
            })
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?
        }
    };
    write_one_time_token_file(&path, payload.as_bytes())?;
    Ok(token)
}

/// Atomically consume a desktop-issued origin credential. Invalid, expired,
/// or already-consumed credentials are rejected.
pub fn consume_desktop_upgrade_origin_token(data_dir: &Path, token: &str) -> bool {
    consume_desktop_upgrade_origin_token_kind(data_dir, token).is_some()
}

/// Atomically consume a desktop origin credential and return its verified
/// initiator kind. Plain RFC3339 payloads remain accepted as `Webview` for
/// backwards compatibility with existing Desktop releases and tests.
pub fn consume_desktop_upgrade_origin_token_kind(
    data_dir: &Path,
    token: &str,
) -> Option<DesktopUpgradeOriginKind> {
    let content = consume_scoped_token_content(data_dir, DESKTOP_UPGRADE_ORIGIN_PREFIX, token)?;
    parse_desktop_upgrade_origin_payload(&content)
}

/// Issue a short-lived, one-time execution token for a detached upgrade child
/// spawned by Admin.
pub fn issue_detached_upgrade_exec_token(data_dir: &Path) -> std::io::Result<String> {
    std::fs::create_dir_all(data_dir)?;
    clear_expired_scoped_tokens(data_dir, DETACHED_UPGRADE_EXEC_PREFIX);

    let token = uuid::Uuid::new_v4().to_string();
    let path = scoped_token_path(data_dir, DETACHED_UPGRADE_EXEC_PREFIX, &token);
    write_one_time_token_file(&path, Utc::now().to_rfc3339().as_bytes())?;
    Ok(token)
}

/// Atomically consume an Admin-issued detached upgrade execution token.
pub fn consume_detached_upgrade_exec_token(data_dir: &Path, token: &str) -> bool {
    consume_scoped_token_content(data_dir, DETACHED_UPGRADE_EXEC_PREFIX, token)
        .and_then(|content| parse_token_timestamp_fresh(&content).then_some(()))
        .is_some()
}

fn write_one_time_token_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn consume_scoped_token_content(data_dir: &Path, prefix: &str, token: &str) -> Option<String> {
    let token = uuid::Uuid::parse_str(token).ok()?.to_string();
    let path = scoped_token_path(data_dir, prefix, &token);
    let claimed = path.with_extension(format!("claimed-{}", uuid::Uuid::new_v4()));
    if std::fs::rename(&path, &claimed).is_err() {
        return None;
    }

    let content = std::fs::read_to_string(&claimed);
    let _ = std::fs::remove_file(&claimed);
    content.ok()
}

fn parse_token_timestamp_fresh(raw: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .is_some_and(|issued_at| {
            let age = Utc::now().signed_duration_since(issued_at.with_timezone(&Utc));
            (0..=DESKTOP_UPGRADE_ORIGIN_MAX_AGE_SECS).contains(&age.num_seconds())
        })
}

fn parse_desktop_upgrade_origin_payload(content: &str) -> Option<DesktopUpgradeOriginKind> {
    let trimmed = content.trim();
    if let Ok(record) = serde_json::from_str::<DesktopUpgradeOriginRecord>(trimmed) {
        return parse_token_timestamp_fresh(&record.issued_at).then_some(record.kind);
    }
    parse_token_timestamp_fresh(trimmed).then_some(DesktopUpgradeOriginKind::Webview)
}

fn scoped_token_path(data_dir: &Path, prefix: &str, token: &str) -> PathBuf {
    data_dir.join(format!("{prefix}{token}.json"))
}

#[cfg(test)]
fn desktop_upgrade_origin_token_path(data_dir: &Path, token: &str) -> PathBuf {
    scoped_token_path(data_dir, DESKTOP_UPGRADE_ORIGIN_PREFIX, token)
}

fn clear_expired_scoped_tokens(data_dir: &Path, prefix: &str) {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(prefix) && name.ends_with(".json") {
            let valid = std::fs::read_to_string(entry.path())
                .ok()
                .is_some_and(|value| {
                    if prefix == DESKTOP_UPGRADE_ORIGIN_PREFIX {
                        parse_desktop_upgrade_origin_payload(&value).is_some()
                    } else {
                        parse_token_timestamp_fresh(&value)
                    }
                });
            if !valid {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

#[cfg(test)]
fn clear_expired_desktop_upgrade_origin_tokens(data_dir: &Path) {
    clear_expired_scoped_tokens(data_dir, DESKTOP_UPGRADE_ORIGIN_PREFIX);
}

/// True when an active progress has not advanced within `max_age_secs`,
/// indicating an abandoned or crashed upgrade process.
pub fn is_stale(progress: &UpgradeProgress, max_age_secs: i64) -> bool {
    if !progress.is_active() {
        return false;
    }
    let Ok(updated) = chrono::DateTime::parse_from_rfc3339(&progress.updated_at) else {
        // Unparseable timestamp on an active record => treat as stale.
        return true;
    };
    let age = Utc::now().signed_duration_since(updated.with_timezone(&Utc));
    age.num_seconds() > max_age_secs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let mut dir = std::env::temp_dir();
        let unique = format!(
            "bifrost-upgrade-progress-{}-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or_default(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        );
        dir.push(unique);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_read_round_trip_preserves_all_fields() {
        let dir = temp_dir();
        let progress = UpgradeProgress::new(UpgradePhase::Downloading, "Downloading… 42.0%")
            .with_target(Some("0.0.104".to_string()))
            .with_source(Some("admin".to_string()))
            .with_percent(Some(42.0));
        write_progress(&dir, &progress);

        let read = read_progress(&dir);
        assert_eq!(read.phase, UpgradePhase::Downloading);
        assert_eq!(read.percent, Some(42.0));
        assert_eq!(read.message, "Downloading… 42.0%");
        assert_eq!(read.target_version, Some("0.0.104".to_string()));
        assert_eq!(read.source, Some("admin".to_string()));

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn missing_file_reads_as_idle() {
        let dir = temp_dir();
        let read = read_progress(&dir);
        assert_eq!(read.phase, UpgradePhase::Idle);
        assert!(!read.is_active());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn corrupt_file_reads_as_idle() {
        let dir = temp_dir();
        std::fs::write(progress_file_path(&dir), "{not valid json").unwrap();
        let read = read_progress(&dir);
        assert_eq!(read.phase, UpgradePhase::Idle);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn clear_progress_removes_file() {
        let dir = temp_dir();
        write_progress(
            &dir,
            &UpgradeProgress::new(UpgradePhase::Installing, "Installing"),
        );
        assert!(progress_file_path(&dir).exists());
        clear_progress(&dir);
        assert!(!progress_file_path(&dir).exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn concurrent_progress_writers_never_publish_partial_json_or_leave_temp_files() {
        let dir = temp_dir();
        let mut writers = Vec::new();
        for writer in 0..16usize {
            let dir = dir.clone();
            writers.push(std::thread::spawn(move || {
                for iteration in 0..32usize {
                    let progress = UpgradeProgress::new(
                        UpgradePhase::Downloading,
                        format!("writer-{writer}-iteration-{iteration}"),
                    )
                    .with_target(Some("0.0.156".to_string()))
                    .with_source(Some(format!("writer-{writer}")));
                    write_progress_inner(&dir, &progress).expect("write progress");
                    let published = read_progress_inner(&dir).expect("read published progress");
                    assert_eq!(published.phase, UpgradePhase::Downloading);
                    assert_eq!(published.target_version.as_deref(), Some("0.0.156"));
                }
            }));
        }
        for writer in writers {
            writer.join().expect("progress writer thread");
        }

        let persisted = read_progress(&dir);
        assert_eq!(persisted.phase, UpgradePhase::Downloading);
        assert_eq!(persisted.target_version.as_deref(), Some("0.0.156"));
        let leftovers = std::fs::read_dir(&dir)
            .expect("read temp directory")
            .filter_map(Result::ok)
            .filter(|entry| entry.path() != progress_file_path(&dir))
            .collect::<Vec<_>>();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn desktop_upgrade_origin_token_is_one_time_and_rejects_wrong_values() {
        let dir = temp_dir();
        let token = issue_desktop_upgrade_origin_token(&dir).expect("issue desktop token");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(desktop_upgrade_origin_token_path(&dir, &token))
                .expect("origin token metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        assert!(!consume_desktop_upgrade_origin_token(
            &dir,
            "not-a-valid-token"
        ));
        assert_eq!(
            consume_desktop_upgrade_origin_token_kind(&dir, &token),
            Some(DesktopUpgradeOriginKind::Webview)
        );
        assert_eq!(
            consume_desktop_upgrade_origin_token_kind(&dir, &token),
            None
        );

        let detached = issue_detached_desktop_upgrade_origin_token(&dir)
            .expect("issue detached desktop origin token");
        assert_eq!(
            consume_desktop_upgrade_origin_token_kind(&dir, &detached),
            Some(DesktopUpgradeOriginKind::DetachedCli)
        );
        assert_eq!(
            consume_desktop_upgrade_origin_token_kind(&dir, &detached),
            None
        );

        let exec_token = issue_detached_upgrade_exec_token(&dir).expect("issue detached exec");
        assert!(consume_detached_upgrade_exec_token(&dir, &exec_token));
        assert!(!consume_detached_upgrade_exec_token(&dir, &exec_token));
        assert!(!consume_detached_upgrade_exec_token(&dir, "not-a-uuid"));

        let stale_exec = uuid::Uuid::new_v4().to_string();
        let stale_exec_path = scoped_token_path(&dir, DETACHED_UPGRADE_EXEC_PREFIX, &stale_exec);
        std::fs::write(
            &stale_exec_path,
            (Utc::now() - chrono::Duration::seconds(60)).to_rfc3339(),
        )
        .expect("write expired exec token");
        clear_expired_scoped_tokens(&dir, DETACHED_UPGRADE_EXEC_PREFIX);
        assert!(!stale_exec_path.exists());

        let stale_detached = uuid::Uuid::new_v4().to_string();
        let stale_detached_path = desktop_upgrade_origin_token_path(&dir, &stale_detached);
        std::fs::write(
            &stale_detached_path,
            serde_json::to_string(&DesktopUpgradeOriginRecord {
                issued_at: (Utc::now() - chrono::Duration::seconds(60)).to_rfc3339(),
                kind: DesktopUpgradeOriginKind::DetachedCli,
            })
            .expect("serialize stale detached record"),
        )
        .expect("write stale detached origin token");
        assert_eq!(
            consume_desktop_upgrade_origin_token_kind(&dir, &stale_detached),
            None
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn each_desktop_upgrade_origin_token_can_be_consumed_once() {
        let dir = temp_dir();
        let old = issue_desktop_upgrade_origin_token(&dir).expect("issue old token");
        let current = issue_desktop_upgrade_origin_token(&dir).expect("issue current token");

        assert!(consume_desktop_upgrade_origin_token(&dir, &old));
        assert!(consume_desktop_upgrade_origin_token(&dir, &current));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn expired_desktop_upgrade_origin_is_rejected_and_consumed() {
        let dir = temp_dir();
        let token = uuid::Uuid::new_v4().to_string();
        let path = desktop_upgrade_origin_token_path(&dir, &token);
        std::fs::write(
            path,
            (Utc::now() - chrono::Duration::seconds(60)).to_rfc3339(),
        )
        .expect("write expired token");

        assert!(!consume_desktop_upgrade_origin_token(&dir, &token));
        assert!(!consume_desktop_upgrade_origin_token(&dir, &token));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn malformed_desktop_upgrade_origin_artifacts_are_rejected_and_cleaned() {
        let dir = temp_dir();

        let directory_token = uuid::Uuid::new_v4().to_string();
        std::fs::create_dir(desktop_upgrade_origin_token_path(&dir, &directory_token))
            .expect("create directory-shaped token");
        assert!(!consume_desktop_upgrade_origin_token(
            &dir,
            &directory_token
        ));

        let malformed_token = uuid::Uuid::new_v4().to_string();
        std::fs::write(
            desktop_upgrade_origin_token_path(&dir, &malformed_token),
            "not-an-rfc3339-timestamp",
        )
        .expect("write malformed token");
        assert!(!consume_desktop_upgrade_origin_token(
            &dir,
            &malformed_token
        ));

        clear_expired_desktop_upgrade_origin_tokens(&dir.join("missing"));

        let stale_token = uuid::Uuid::new_v4().to_string();
        let stale_path = desktop_upgrade_origin_token_path(&dir, &stale_token);
        std::fs::write(&stale_path, "invalid timestamp").expect("write stale token");
        clear_expired_desktop_upgrade_origin_tokens(&dir);
        assert!(!stale_path.exists(), "invalid token must be removed");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn is_active_covers_phases() {
        for (phase, active) in [
            (UpgradePhase::Idle, false),
            (UpgradePhase::Checking, true),
            (UpgradePhase::Downloading, true),
            (UpgradePhase::Installing, true),
            (UpgradePhase::Restarting, true),
            (UpgradePhase::Completed, false),
            (UpgradePhase::Failed, false),
        ] {
            let p = UpgradeProgress::new(phase, "");
            assert_eq!(p.is_active(), active, "phase {phase:?}");
        }
    }

    #[test]
    fn stale_detection_respects_threshold_and_phase() {
        // Fresh active => not stale.
        let fresh = UpgradeProgress::new(UpgradePhase::Downloading, "x");
        assert!(!is_stale(&fresh, DEFAULT_STALE_SECS));

        // Old active => stale.
        let mut old = UpgradeProgress::new(UpgradePhase::Downloading, "x");
        old.updated_at =
            (Utc::now() - chrono::Duration::seconds(DEFAULT_STALE_SECS + 10)).to_rfc3339();
        assert!(is_stale(&old, DEFAULT_STALE_SECS));

        // Old but terminal => never stale.
        let mut done = UpgradeProgress::new(UpgradePhase::Completed, "x");
        done.updated_at =
            (Utc::now() - chrono::Duration::seconds(DEFAULT_STALE_SECS + 10)).to_rfc3339();
        assert!(!is_stale(&done, DEFAULT_STALE_SECS));

        // Unparseable timestamp on active => stale.
        let mut bad = UpgradeProgress::new(UpgradePhase::Installing, "x");
        bad.updated_at = "not-a-date".to_string();
        assert!(is_stale(&bad, DEFAULT_STALE_SECS));
    }
}
