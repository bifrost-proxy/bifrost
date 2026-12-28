//! Optional, pre-provisioned directory for a single trusted controller profile.
//! Never use this directory for the local daemon, device or proxy state.
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};

use bifrost_core::{BifrostError, Result};

#[derive(Clone, Debug)]
pub struct RemoteDir(PathBuf);

impl RemoteDir {
    pub fn from_env() -> Result<Option<Self>> {
        std::env::var_os("BIFROST_REMOTE_DIR")
            .map(PathBuf::from)
            .map(Self::open)
            .transpose()
    }

    fn open(path: PathBuf) -> Result<Self> {
        if !path.is_absolute() || !path.is_dir() {
            return Err(BifrostError::Config(
                "BIFROST_REMOTE_DIR must be an existing absolute directory".into(),
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if path.metadata()?.permissions().mode() & 0o022 != 0 {
                return Err(BifrostError::Config(
                    "BIFROST_REMOTE_DIR must not be group or world writable".into(),
                ));
            }
        }
        Ok(Self(path))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_dir_requires_explicit_existing_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path();
        assert!(RemoteDir::open("relative".into()).is_err());
        assert!(RemoteDir::open(path.join("unmounted")).is_err());
        let dir = RemoteDir::open(path.to_owned()).unwrap();
        let guard = dir.lock().unwrap();
        let other = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path.join(".bifrost-controller.lock"))
            .unwrap();
        assert!(fs2::FileExt::try_lock_exclusive(&other).is_err());
        drop(guard);
        fs2::FileExt::try_lock_exclusive(&other).unwrap();
        assert!(RemoteDir::open(path.join(".bifrost-controller.lock")).is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o770)).unwrap();
            assert!(RemoteDir::open(path.to_owned()).is_err());
        }
    }
}
