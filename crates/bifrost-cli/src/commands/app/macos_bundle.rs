use super::*;
use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;

pub(crate) struct MacPackage {
    pub(crate) bundle: PathBuf,
    mount: Option<PathBuf>,
}

impl Drop for MacPackage {
    fn drop(&mut self) {
        if let Some(mount) = &self.mount {
            let _ = Command::new("hdiutil").arg("detach").arg(mount).status();
        }
    }
}

impl MacPackage {
    pub(crate) fn prepare(
        package: &Path,
        target: &Path,
        version: &str,
        source: &str,
    ) -> Result<Self, BifrostError> {
        let prepared =
            if package.is_dir() && package.file_name().is_some_and(|n| n == MACOS_APP_BUNDLE) {
                Self {
                    bundle: package.into(),
                    mount: None,
                }
            } else if package
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("dmg"))
            {
                let mount = mount_macos_dmg(package, version, source)?;
                Self {
                    bundle: mount.join(MACOS_APP_BUNDLE),
                    mount: Some(mount),
                }
            } else {
                return Err(BifrostError::Config(
                    "Expected a Bifrost.app or .dmg desktop package".into(),
                ));
            };
        verify_bundle(&prepared.bundle, target, version)?;
        Ok(prepared)
    }
}

pub(super) fn verify_bundle(
    bundle: &Path,
    target: &Path,
    version: &str,
) -> Result<(), BifrostError> {
    verify_installed_desktop_target_version(bundle, version)?;
    // Do not strand clients at a missing or redirected executable. Older
    // installs without a sidecar do not require one as a precondition.
    for relative in [
        "Contents/Resources/resources/bin/bifrost",
        "Contents/MacOS/bifrost-desktop",
    ] {
        if target.join(relative).try_exists()? {
            let path = bundle.canonicalize()?.join(relative);
            let meta = path.metadata()?;
            if !meta.is_file()
                || meta.len() == 0
                || meta.permissions().mode() & 0o111 == 0
                || path.canonicalize()? != path
            {
                return Err(BifrostError::Config(format!(
                    "Invalid desktop package executable: {relative}"
                )));
            }
        }
    }
    Ok(())
}

fn exchange(left: &Path, right: &Path) -> io::Result<()> {
    let left = CString::new(left.as_os_str().as_bytes())?;
    let right = CString::new(right.as_os_str().as_bytes())?;
    // SAFETY: both NUL-terminated paths live until renamex_np returns.
    if unsafe { libc::renamex_np(left.as_ptr(), right.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Publish the verified bundle atomically *before* closing stdio. Even a
/// synchronous respawn by Codex now opens the new executable. Only inspect
/// the displaced tree, and preserve it until every release has succeeded.
pub(super) fn publish(
    staging: &Path,
    target: &Path,
    allow_shell: bool,
) -> Result<(), BifrostError> {
    publish_with_release(staging, target, |retired| {
        super::super::upgrade::release_retired_mcp(retired, allow_shell)
    })
}

fn publish_with_release(
    staging: &Path,
    target: &Path,
    release: impl FnOnce(&Path) -> Result<(), BifrostError>,
) -> Result<(), BifrostError> {
    if !target.exists() {
        return Ok(fs::rename(staging, target)?);
    }
    exchange(staging, target).inspect_err(|_| {
        let _ = fs::remove_dir_all(staging);
    })?;
    if let Err(error) = release(staging) {
        exchange(staging, target).map_err(|rollback| {
            BifrostError::Config(format!(
                "{error}; unable to restore previous desktop from {}: {rollback}",
                staging.display()
            ))
        })?;
        let _ = fs::remove_dir_all(staging);
        return Err(error);
    }
    let _ = fs::remove_dir_all(staging);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_ambiguous_occupant_rolls_back_real_directory_exchange() {
        let root = tempfile::tempdir().unwrap();
        let app = root.path().join("Bifrost.app");
        let staging = root.path().join(".staging");
        fs::create_dir(&app).unwrap();
        fs::create_dir(&staging).unwrap();
        fs::write(app.join("old"), "").unwrap();
        fs::write(staging.join("new"), "").unwrap();
        // A nested bundle alias must never grant permission to signal an
        // executable from a different installation.
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&app, &alias).unwrap();
        assert!(
            super::super::super::upgrade::ensure_desktop_bundle_replaceable(&alias, true).is_err()
        );
        publish_with_release(&staging, &app, |retired| {
            assert!(retired.join("old").exists());
            assert!(app.join("new").exists());
            Err(BifrostError::Config("late unknown occupant".into()))
        })
        .unwrap_err();
        assert!(app.join("old").exists());
        assert!(!app.join("new").exists());
        assert!(!staging.exists());
    }
}
