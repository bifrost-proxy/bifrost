//! Optional directory for a single trusted controller profile.
//! Never use this directory for the local daemon, device or proxy state.
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use bifrost_core::{BifrostError, Result};

const REMOTE_DIR_ENV: &str = "BIFROST_REMOTE_DIR";

static WARNED_FALLBACKS: OnceLock<Mutex<HashSet<(PathBuf, String)>>> = OnceLock::new();

#[derive(Clone, Debug)]
pub struct RemoteDir(PathBuf);

impl RemoteDir {
    /// Resolve `BIFROST_REMOTE_DIR` if set.
    ///
    /// - Unset, empty, or whitespace-only values return `None` silently.
    /// - Missing absolute directories are automatically initialized with `0700` permissions.
    /// - Invalid, uncreatable, non-directory (including symlinks), or group/world-writable
    ///   paths emit a warning and return `None` so callers smoothly fall back to `data_dir()`.
    pub fn from_env() -> Option<Self> {
        let raw = std::env::var_os(REMOTE_DIR_ENV)?;
        Self::resolve_from_env_os(&raw)
    }

    fn resolve_from_env_os(raw: &OsStr) -> Option<Self> {
        if raw.is_empty() || raw.to_str().is_some_and(|s| s.trim().is_empty()) {
            return None;
        }
        let path = PathBuf::from(raw);
        match Self::open(path.clone()) {
            Ok(dir) => Some(dir),
            Err(error) => {
                emit_fallback_warning(&path, &error.to_string());
                None
            }
        }
    }

    fn open(path: PathBuf) -> Result<Self> {
        if !path.is_absolute() {
            return Err(BifrostError::Config(
                "BIFROST_REMOTE_DIR must be an absolute path".into(),
            ));
        }

        // Normalize trailing separators / `.` so POSIX `lstat` (`symlink_metadata`)
        // inspects the target entry itself instead of following a trailing-slash symlink.
        let normalized = normalize_leaf_path(&path);

        let meta = match std::fs::symlink_metadata(&normalized) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                create_remote_dir_private(&normalized)?;
                std::fs::symlink_metadata(&normalized)?
            }
            Err(err) => return Err(err.into()),
        };

        validate_remote_dir_metadata(&meta)?;
        Ok(Self(normalized))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Hold only around a local read/modify/write, never over a network request.
    /// The lock inode must survive atomic replacement of the data file.
    pub fn lock(&self) -> Result<File> {
        let mut options = OpenOptions::new();
        options.create(true).read(true).write(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(self.path().join(".bifrost-controller.lock"))?;
        fs2::FileExt::lock_exclusive(&file)?;
        Ok(file)
    }
}

fn normalize_leaf_path(path: &Path) -> PathBuf {
    path.components().collect()
}

fn create_parent_dirs(parent: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(parent)
}

fn create_remote_dir_private(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_parent_dirs(parent)?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(err) => Err(err.into()),
    }
}

fn validate_remote_dir_metadata(meta: &std::fs::Metadata) -> Result<()> {
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        return Err(BifrostError::Config(
            "BIFROST_REMOTE_DIR must not be a symlink".into(),
        ));
    }
    if !file_type.is_dir() {
        return Err(BifrostError::Config(
            "BIFROST_REMOTE_DIR must be a real directory".into(),
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o022 != 0 {
            return Err(BifrostError::Config(format!(
                "BIFROST_REMOTE_DIR has unsafe permissions {mode:04o} (must not be group or world writable)"
            )));
        }
    }

    Ok(())
}

fn emit_fallback_warning(path: &Path, reason: &str) {
    tracing::warn!(
        path = %path.display(),
        reason = %reason,
        "BIFROST_REMOTE_DIR is unavailable; falling back to default data directory"
    );
    let key = (path.to_path_buf(), reason.to_string());
    let warned = WARNED_FALLBACKS.get_or_init(|| Mutex::new(HashSet::new()));
    let should_print = warned
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key);
    if should_print {
        eprintln!(
            "Warning: BIFROST_REMOTE_DIR '{}' is unavailable ({}); falling back to default data directory",
            path.display(),
            reason
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};

    struct CaptureWarnSubscriber {
        messages: Arc<StdMutex<Vec<String>>>,
    }

    impl tracing::Subscriber for CaptureWarnSubscriber {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            metadata.level() <= &tracing::Level::WARN
        }

        fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            struct MsgVisitor(Vec<String>);
            impl tracing::field::Visit for MsgVisitor {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0.push(format!("{}={:?}", field.name(), value));
                }
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    self.0.push(format!("{}={}", field.name(), value));
                }
            }
            let mut visitor = MsgVisitor(Vec::new());
            event.record(&mut visitor);
            self.messages.lock().unwrap().push(visitor.0.join(" "));
        }

        fn enter(&self, _span: &tracing::span::Id) {}
        fn exit(&self, _span: &tracing::span::Id) {}
    }

    fn capture_warnings<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
        let messages = Arc::new(StdMutex::new(Vec::new()));
        let subscriber = CaptureWarnSubscriber {
            messages: Arc::clone(&messages),
        };
        let result = tracing::subscriber::with_default(subscriber, f);
        let captured = messages.lock().unwrap().clone();
        (result, captured)
    }

    #[test]
    fn shared_dir_auto_initializes_missing_directory_with_0700_and_supports_locking() {
        let tmp = tempfile::tempdir().unwrap();
        let nested = tmp.path().join("level1").join("controller");
        assert!(!nested.exists());

        let dir = RemoteDir::open(nested.clone()).unwrap();
        assert_eq!(dir.path(), nested);
        let meta = std::fs::symlink_metadata(&nested).unwrap();
        assert!(meta.file_type().is_dir());
        assert!(!meta.file_type().is_symlink());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        }

        let guard = dir.lock().unwrap();
        let other = OpenOptions::new()
            .read(true)
            .write(true)
            .open(nested.join(".bifrost-controller.lock"))
            .unwrap();
        assert_eq!(
            fs2::FileExt::try_lock_exclusive(&other).unwrap_err().kind(),
            fs2::lock_contended_error().kind()
        );
        drop(guard);
        // A concurrent fork can briefly hold the descriptor until exec. Wait
        // for release as a real caller does, but fail if the lock leaks.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(fs2::FileExt::lock_exclusive(&other));
        });
        rx.recv_timeout(std::time::Duration::from_secs(2))
            .expect("controller lock was not released")
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn shared_dir_allows_0777_parent_for_missing_and_existing_0700_child() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::tempdir().unwrap();
        let world_parent = tmp.path().join("flux-user-root");
        std::fs::create_dir(&world_parent).unwrap();
        std::fs::set_permissions(&world_parent, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert_eq!(
            std::fs::symlink_metadata(&world_parent)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o777
        );

        let missing_child = world_parent.join("bifrost-remote");
        let (opened_missing, warnings) =
            capture_warnings(|| RemoteDir::resolve_from_env_os(missing_child.as_os_str()));
        assert!(warnings.is_empty());
        let opened_missing = opened_missing.expect("missing child under 0777 parent should work");
        assert_eq!(opened_missing.path(), missing_child);
        assert_eq!(
            std::fs::symlink_metadata(&missing_child)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        // Parent directory permissions must remain untouched.
        assert_eq!(
            std::fs::symlink_metadata(&world_parent)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o777
        );

        // Re-opening the existing 0700 directory under the 0777 parent also succeeds.
        let (opened_existing, warnings) =
            capture_warnings(|| RemoteDir::resolve_from_env_os(missing_child.as_os_str()));
        assert!(warnings.is_empty());
        assert_eq!(
            opened_existing
                .expect("existing 0700 child should work")
                .path(),
            missing_child
        );
    }

    #[test]
    fn shared_dir_empty_whitespace_and_relative_paths_fall_back() {
        let (empty, warnings) = capture_warnings(|| RemoteDir::resolve_from_env_os(OsStr::new("")));
        assert!(empty.is_none());
        assert!(warnings.is_empty());

        let (spaces, warnings) =
            capture_warnings(|| RemoteDir::resolve_from_env_os(OsStr::new("   \t ")));
        assert!(spaces.is_none());
        assert!(warnings.is_empty());

        let rel = PathBuf::from("relative-bifrost-remote-dir-should-not-exist");
        let (resolved, warnings) =
            capture_warnings(|| RemoteDir::resolve_from_env_os(rel.as_os_str()));
        assert!(resolved.is_none());
        assert!(!rel.exists());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("absolute"));
    }

    #[test]
    fn shared_dir_regular_file_and_blocked_parent_warn_and_fall_back() {
        let tmp = tempfile::tempdir().unwrap();
        let file_path = tmp.path().join("occupied-by-file");
        std::fs::write(&file_path, b"not a dir").unwrap();

        let (direct_file, warnings) =
            capture_warnings(|| RemoteDir::resolve_from_env_os(file_path.as_os_str()));
        assert!(direct_file.is_none());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("real directory"));

        let child_under_file = file_path.join("nested").join("remote");
        let (blocked_child, warnings) =
            capture_warnings(|| RemoteDir::resolve_from_env_os(child_under_file.as_os_str()));
        assert!(blocked_child.is_none());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains(&child_under_file.display().to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn shared_dir_symlink_and_unsafe_permissions_warn_and_fall_back() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let tmp = tempfile::tempdir().unwrap();

        // Symlink to a valid 0700 directory (both with and without trailing slash)
        let real_target = tmp.path().join("real-target");
        std::fs::create_dir(&real_target).unwrap();
        std::fs::set_permissions(&real_target, std::fs::Permissions::from_mode(0o700)).unwrap();

        let link_path = tmp.path().join("link-to-dir");
        symlink(&real_target, &link_path).unwrap();

        let (res, warnings) =
            capture_warnings(|| RemoteDir::resolve_from_env_os(link_path.as_os_str()));
        assert!(res.is_none());
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("symlink"));

        let link_with_slash = format!("{}/", link_path.display());
        let (res_slash, warnings_slash) =
            capture_warnings(|| RemoteDir::resolve_from_env_os(OsStr::new(&link_with_slash)));
        assert!(res_slash.is_none());
        assert_eq!(warnings_slash.len(), 1);
        assert!(warnings_slash[0].contains("symlink"));

        let link_with_dot = format!("{}/.", link_path.display());
        let (res_dot, warnings_dot) =
            capture_warnings(|| RemoteDir::resolve_from_env_os(OsStr::new(&link_with_dot)));
        assert!(res_dot.is_none());
        assert_eq!(warnings_dot.len(), 1);
        assert!(warnings_dot[0].contains("symlink"));

        // Dangling symlink must also be rejected without creating its target.
        let dangling_target = tmp.path().join("dangling-target");
        let dangling_link = tmp.path().join("dangling-link");
        symlink(&dangling_target, &dangling_link).unwrap();
        let (res_dangling, warnings_dangling) =
            capture_warnings(|| RemoteDir::resolve_from_env_os(dangling_link.as_os_str()));
        assert!(res_dangling.is_none());
        assert!(!dangling_target.exists());
        assert_eq!(warnings_dangling.len(), 1);
        assert!(warnings_dangling[0].contains("symlink"));

        // Unsafe modes containing g+w or o+w must warn, fall back, and never be chmodded.
        for mode in [0o770u32, 0o775, 0o757, 0o777] {
            let unsafe_dir = tmp.path().join(format!("unsafe-{mode:o}"));
            std::fs::create_dir(&unsafe_dir).unwrap();
            std::fs::set_permissions(&unsafe_dir, std::fs::Permissions::from_mode(mode)).unwrap();
            let (res, warnings) =
                capture_warnings(|| RemoteDir::resolve_from_env_os(unsafe_dir.as_os_str()));
            assert!(res.is_none(), "mode {mode:04o} should be rejected");
            assert_eq!(warnings.len(), 1);
            assert!(warnings[0].contains("unsafe permissions"));
            assert_eq!(
                std::fs::symlink_metadata(&unsafe_dir)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                mode,
                "existing directory mode must not be altered"
            );
        }

        // Read-only parent directory prevents direct and nested creation (skipped as root).
        if unsafe { libc::geteuid() } != 0 {
            let ro_parent = tmp.path().join("ro-parent");
            std::fs::create_dir(&ro_parent).unwrap();
            std::fs::set_permissions(&ro_parent, std::fs::Permissions::from_mode(0o500)).unwrap();

            let direct_uncreatable = ro_parent.join("remote");
            let (res_direct, warnings_direct) =
                capture_warnings(|| RemoteDir::resolve_from_env_os(direct_uncreatable.as_os_str()));
            let nested_uncreatable = ro_parent.join("sub").join("remote");
            let (res_nested, warnings_nested) =
                capture_warnings(|| RemoteDir::resolve_from_env_os(nested_uncreatable.as_os_str()));

            // Restore permissions before tempdir cleanup.
            let _ = std::fs::set_permissions(&ro_parent, std::fs::Permissions::from_mode(0o700));
            assert!(res_direct.is_none());
            assert_eq!(warnings_direct.len(), 1);
            assert!(res_nested.is_none());
            assert_eq!(warnings_nested.len(), 1);
        }
    }

    #[test]
    fn shared_dir_concurrent_auto_init_is_safe() {
        let tmp = tempfile::tempdir().unwrap();
        let shared = tmp.path().join("race-parent").join("race-controller");
        let barrier = Arc::new(std::sync::Barrier::new(8));

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let target = shared.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    RemoteDir::open(target)
                })
            })
            .collect();

        for handle in handles {
            let dir = handle
                .join()
                .expect("worker thread panicked")
                .expect("concurrent open should succeed");
            assert_eq!(dir.path(), shared);
        }

        let meta = std::fs::symlink_metadata(&shared).unwrap();
        assert!(meta.file_type().is_dir());
        assert!(!meta.file_type().is_symlink());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(meta.permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn shared_dir_from_env_subprocess_auto_init_and_stderr_warning() {
        if let Some(mode) = std::env::var_os("BIFROST_TEST_REMOTE_DIR_SUBPROC") {
            let mode = mode.to_string_lossy();
            match mode.as_ref() {
                "auto_init" => {
                    let dir = RemoteDir::from_env().expect("missing dir should auto-init");
                    assert!(dir.path().is_dir());
                }
                "fallback" => {
                    assert!(RemoteDir::from_env().is_none());
                    // Second call for the same path+reason should not duplicate stderr output.
                    assert!(RemoteDir::from_env().is_none());
                }
                "unset" => {
                    assert!(RemoteDir::from_env().is_none());
                }
                other => panic!("unexpected mode: {other}"),
            }
            return;
        }

        let tmp = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();

        // 1. Missing directory -> auto-initialized with 0700, no stderr warning.
        let missing = tmp.path().join("auto-created").join("remote");
        let output = std::process::Command::new(&exe)
            .arg("--exact")
            .arg("--nocapture")
            .arg("remote_dir::tests::shared_dir_from_env_subprocess_auto_init_and_stderr_warning")
            .env("BIFROST_TEST_REMOTE_DIR_SUBPROC", "auto_init")
            .env("BIFROST_REMOTE_DIR", &missing)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(missing.is_dir());
        assert!(
            !String::from_utf8_lossy(&output.stderr).contains("Warning: BIFROST_REMOTE_DIR"),
            "unexpected warning on valid auto-init"
        );

        // 2. Invalid path (occupied by regular file) -> falls back to None and emits stderr warning once.
        let file = tmp.path().join("not-a-dir");
        std::fs::write(&file, b"x").unwrap();
        let output = std::process::Command::new(&exe)
            .arg("--exact")
            .arg("--nocapture")
            .arg("remote_dir::tests::shared_dir_from_env_subprocess_auto_init_and_stderr_warning")
            .env("BIFROST_TEST_REMOTE_DIR_SUBPROC", "fallback")
            .env("BIFROST_REMOTE_DIR", &file)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.matches("Warning: BIFROST_REMOTE_DIR").count(),
            1,
            "expected exactly one deduplicated stderr warning, got: {stderr}"
        );
        assert!(stderr.contains(&file.display().to_string()));

        // 3. Unset BIFROST_REMOTE_DIR -> returns None silently.
        let output = std::process::Command::new(&exe)
            .arg("--exact")
            .arg("--nocapture")
            .arg("remote_dir::tests::shared_dir_from_env_subprocess_auto_init_and_stderr_warning")
            .env("BIFROST_TEST_REMOTE_DIR_SUBPROC", "unset")
            .env_remove("BIFROST_REMOTE_DIR")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!String::from_utf8_lossy(&output.stderr).contains("Warning: BIFROST_REMOTE_DIR"));
    }
}
