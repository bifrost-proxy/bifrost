use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;

use crate::config::{AutomationError, Result};

const RATE_LIMIT_WINDOW_MS: u64 = 60_000;
const LOCK_STALE_AGE: Duration = Duration::from_secs(5);
const LOCK_RETRY_ATTEMPTS: usize = 50;
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(4);

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn sanitize_domain(domain: &str) -> String {
    let cleaned: String = domain
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "automation".to_string()
    } else {
        cleaned
    }
}

pub fn rate_limit_state_path(data_dir: &Path, domain: &str) -> PathBuf {
    data_dir
        .join("run")
        .join(format!("rate-limit-{}.json", sanitize_domain(domain)))
}

struct FileLockGuard {
    path: PathBuf,
}

impl FileLockGuard {
    fn acquire(state_path: &Path) -> Option<Self> {
        let lock_path = state_path.with_extension("lock");
        if let Some(parent) = lock_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        for _ in 0..LOCK_RETRY_ATTEMPTS {
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock_path)
            {
                Ok(_) => return Some(Self { path: lock_path }),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Ok(meta) = std::fs::metadata(&lock_path) {
                        if let Ok(modified) = meta.modified() {
                            if modified.elapsed().unwrap_or_default() >= LOCK_STALE_AGE {
                                let _ = std::fs::remove_file(&lock_path);
                                continue;
                            }
                        }
                    }
                    std::thread::sleep(LOCK_RETRY_DELAY);
                }
                Err(_) => return None,
            }
        }
        None
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn read_persisted_timestamps(path: &Path) -> VecDeque<u64> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return VecDeque::new();
    };
    let Ok(parsed) = serde_json::from_str::<Vec<u64>>(&raw) else {
        return VecDeque::new();
    };
    VecDeque::from(parsed)
}

fn write_persisted_timestamps(path: &Path, timestamps: &VecDeque<u64>) {
    let Some(parent) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(raw) = serde_json::to_string(timestamps) else {
        return;
    };
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(
        "{}.tmp.{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("rate-limit"),
        std::process::id(),
        seq
    ));
    if std::fs::write(&tmp, raw).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(path);
        if std::fs::rename(&tmp, path).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn prune_window(timestamps: &mut VecDeque<u64>, now_ms: u64) {
    while let Some(&front) = timestamps.front() {
        if now_ms.saturating_sub(front) >= RATE_LIMIT_WINDOW_MS {
            timestamps.pop_front();
        } else {
            break;
        }
    }
}

/// Sliding-window per-minute rate limiter shared by Computer Use and Browser Use.
/// Supports both in-process enforcement and lightweight atomic file persistence under
/// `data_dir/run/` so consecutive standalone CLI invocations share the same 60-second window.
#[derive(Debug, Default)]
pub struct ActionRateLimiter {
    timestamps: Mutex<VecDeque<u64>>,
}

impl ActionRateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check_and_record(&self, max_per_minute: u32) -> Result<()> {
        self.check_and_record_for("computer_use", max_per_minute, None)
    }

    pub fn check_and_record_for(
        &self,
        domain: &str,
        max_per_minute: u32,
        data_dir: Option<&Path>,
    ) -> Result<()> {
        self.check_and_record_at(domain, max_per_minute, data_dir, now_epoch_ms())
    }

    pub(crate) fn check_and_record_at(
        &self,
        domain: &str,
        max_per_minute: u32,
        data_dir: Option<&Path>,
        now_ms: u64,
    ) -> Result<()> {
        if max_per_minute == 0 {
            return Ok(());
        }
        let mut guard = self.timestamps.lock();
        if let Some(dir) = data_dir {
            let state_path = rate_limit_state_path(dir, domain);
            let _file_lock = FileLockGuard::acquire(&state_path);
            let mut persisted = read_persisted_timestamps(&state_path);
            prune_window(&mut persisted, now_ms);
            if persisted.len() >= max_per_minute as usize {
                write_persisted_timestamps(&state_path, &persisted);
                *guard = persisted;
                return Err(AutomationError::PolicyDenied(format!(
                    "{domain} rate limit exceeded ({max_per_minute} control actions/minute)"
                )));
            }
            persisted.push_back(now_ms);
            write_persisted_timestamps(&state_path, &persisted);
            *guard = persisted;
            return Ok(());
        }

        prune_window(&mut guard, now_ms);
        if guard.len() >= max_per_minute as usize {
            return Err(AutomationError::PolicyDenied(format!(
                "{domain} rate limit exceeded ({max_per_minute} control actions/minute)"
            )));
        }
        guard.push_back(now_ms);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn persisted_sliding_window_enforces_limit_across_separate_instances_and_expires() {
        let dir = tempdir().expect("tempdir");
        let l1 = ActionRateLimiter::new();
        let l2 = ActionRateLimiter::new();

        l1.check_and_record_at("computer_use", 2, Some(dir.path()), 10_000)
            .expect("first action allowed");
        l2.check_and_record_at("computer_use", 2, Some(dir.path()), 20_000)
            .expect("second action allowed in second process");
        let err = l1
            .check_and_record_at("computer_use", 2, Some(dir.path()), 30_000)
            .expect_err("third action in 60s window must fail");
        assert_eq!(err.error_code(), "RATE_LIMITED");
        assert!(err.to_string().contains("computer_use rate limit exceeded"));

        // Separate domain (browser_use) maintains its own persisted window.
        l1.check_and_record_at("browser_use", 1, Some(dir.path()), 30_000)
            .expect("browser_use first action allowed");
        let b_err = l2
            .check_and_record_at("browser_use", 1, Some(dir.path()), 31_000)
            .expect_err("browser_use second action must fail");
        assert_eq!(b_err.error_code(), "RATE_LIMITED");
        assert!(b_err
            .to_structured()
            .hint
            .unwrap_or_default()
            .contains("browser_use.max_actions_per_minute"));

        // After 60 seconds from the earliest entry (10_000 + 60_000 = 70_000), slot reopens.
        l2.check_and_record_at("computer_use", 2, Some(dir.path()), 70_000)
            .expect("slot reopens once oldest entry expires");

        // Zero means unlimited.
        l2.check_and_record_at("computer_use", 0, Some(dir.path()), 70_001)
            .expect("zero disables rate limiting");
    }

    #[test]
    fn corrupt_state_file_and_empty_domain_recover_cleanly() {
        let dir = tempdir().expect("tempdir");
        let path = rate_limit_state_path(dir.path(), "");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not valid json").unwrap();

        let limiter = ActionRateLimiter::new();
        limiter
            .check_and_record_at("", 1, Some(dir.path()), 5_000)
            .expect("corrupt file resets cleanly");
        assert!(limiter
            .check_and_record_at("", 1, Some(dir.path()), 5_100)
            .is_err());
    }

    #[test]
    fn in_memory_limit_special_domain_and_lock_contention_work() {
        let limiter = ActionRateLimiter::new();
        limiter.check_and_record(1).unwrap();
        let err = limiter.check_and_record(1).unwrap_err();
        assert_eq!(err.error_code(), "RATE_LIMITED");

        let dir = tempdir().expect("tempdir");
        let state_path = rate_limit_state_path(dir.path(), "Browser Use/v1");
        assert!(state_path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .contains("browser_use_v1"));

        // Pre-create a lock file and release it concurrently so retry backoff executes cleanly.
        std::fs::create_dir_all(state_path.parent().unwrap()).unwrap();
        let lock_path = state_path.with_extension("lock");
        std::fs::write(&lock_path, "").unwrap();
        let lp = lock_path.clone();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(12));
            let _ = std::fs::remove_file(&lp);
        });
        limiter
            .check_and_record_at("Browser Use/v1", 2, Some(dir.path()), 99_000)
            .expect("acquires lock once released");
        releaser.join().unwrap();
    }
}
