//! A process-local reservation for the exact restart marker we installed.
//! The journal generation alone is insufficient: a replacement can retain it.
use super::{
    open_marker, read_locked, ShutdownMarkerLock, SystemProxyShutdownMode, SHUTDOWN_MODE_FILE_NAME,
};
use crate::{BifrostError, Result};
use std::io::{Read, Write};
use std::path::Path;

pub struct RestartHandoffReceipt(Vec<u8>);

impl RestartHandoffReceipt {
    pub fn reserve(data_dir: &Path) -> Result<Self> {
        let _lock = ShutdownMarkerLock::acquire(data_dir)?;
        if read_locked(data_dir)?.is_some() {
            return Err(BifrostError::Config(
                "Another shutdown or restart is already pending".into(),
            ));
        }

        // The legacy/downgrade reader compares value.trim() to the mode. Use
        // one newline, then 128 ASCII spaces/tabs (UUID bits, MSB first).
        // An older writer truncates the file, invalidating this receipt even
        // for a same-mode rewrite. No sidecar, mtime or inode races. This is
        // an equality token, not an authorization or a secret.
        let mut bytes = SystemProxyShutdownMode::PreserveForRestart
            .as_str()
            .as_bytes()
            .to_vec();
        bytes.push(b'\n');
        for byte in uuid::Uuid::new_v4().as_bytes() {
            for bit in (0..8).rev() {
                bytes.push(if byte & (1 << bit) == 0 { b' ' } else { b'\t' });
            }
        }
        let mut file = tempfile::NamedTempFile::new_in(data_dir)?;
        super::set_marker_owner(file.as_file(), data_dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        // Only install into a previously absent, locked slot. Do not follow
        // or replace a file planted between the inspection and publication.
        file.persist_noclobber(data_dir.join(SHUTDOWN_MODE_FILE_NAME))
            .map_err(|error| error.error)?;
        Ok(Self(bytes))
    }

    pub fn is_current(&self, data_dir: &Path) -> Result<bool> {
        self.compare(data_dir, false)
    }

    pub fn consume(&self, data_dir: &Path) -> Result<bool> {
        self.compare(data_dir, true)
    }

    fn compare(&self, data_dir: &Path, consume: bool) -> Result<bool> {
        let _lock = ShutdownMarkerLock::acquire(data_dir)?;
        if read_locked(data_dir)? != Some(SystemProxyShutdownMode::PreserveForRestart) {
            return Ok(false);
        }
        let mut bytes = Vec::new();
        open_marker(data_dir, false)?
            .take(self.0.len() as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes != self.0 {
            return Ok(false);
        }
        if consume {
            std::fs::remove_file(data_dir.join(SHUTDOWN_MODE_FILE_NAME))?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system_proxy_launchd::{
        read_system_proxy_shutdown_mode_checked, write_system_proxy_shutdown_mode,
    };

    #[test]
    fn exact_receipt_preserves_legacy_mode_and_rejects_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let receipt = RestartHandoffReceipt::reserve(path).unwrap();
        let mode = SystemProxyShutdownMode::PreserveForRestart;
        let raw = std::fs::read_to_string(path.join(SHUTDOWN_MODE_FILE_NAME)).unwrap();
        assert_eq!(raw.trim(), "preserve_for_restart");
        let bits = raw.strip_prefix("preserve_for_restart\n").unwrap();
        assert_eq!(bits.len(), 128);
        assert!(bits.bytes().all(|b| matches!(b, b' ' | b'\t')));
        assert_eq!(
            read_system_proxy_shutdown_mode_checked(path).unwrap(),
            Some(mode)
        );
        assert!(receipt.is_current(path).unwrap());
        assert!(RestartHandoffReceipt::reserve(path).is_err());
        assert!(receipt.consume(path).unwrap());
        let newer = RestartHandoffReceipt::reserve(path).unwrap();
        assert!(!receipt.consume(path).unwrap());
        assert!(newer.is_current(path).unwrap());
        write_system_proxy_shutdown_mode(path, mode).unwrap();
        assert!(!newer.consume(path).unwrap());
        assert_eq!(
            read_system_proxy_shutdown_mode_checked(path).unwrap(),
            Some(mode)
        );
        write_system_proxy_shutdown_mode(path, SystemProxyShutdownMode::ForegroundCleanup).unwrap();
        assert!(!newer.consume(path).unwrap());
        assert!(RestartHandoffReceipt::reserve(path).is_err());
        assert_eq!(
            read_system_proxy_shutdown_mode_checked(path).unwrap(),
            Some(SystemProxyShutdownMode::ForegroundCleanup)
        );
    }
}
