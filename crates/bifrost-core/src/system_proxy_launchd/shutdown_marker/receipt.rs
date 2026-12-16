//! A process-local reservation for the exact restart marker we installed.
//! The journal generation alone is insufficient: a replacement can retain it.
use super::{
    open_marker, read_locked, ShutdownMarkerLock, SystemProxyShutdownMode, SHUTDOWN_MODE_FILE_NAME,
};
use crate::{BifrostError, Result};
use std::io::{Read, Write};
use std::path::Path;

pub struct RestartHandoffReceipt(uuid::Uuid);

impl RestartHandoffReceipt {
    pub fn reserve(data_dir: &Path) -> Result<Self> {
        let _lock = ShutdownMarkerLock::acquire(data_dir)?;
        if read_locked(data_dir)?.is_some() {
            return Err(BifrostError::Config(
                "Another shutdown or restart is already pending".into(),
            ));
        }

        let receipt = Self(uuid::Uuid::new_v4());
        let bytes = receipt.bytes();
        let mut file = tempfile::NamedTempFile::new_in(data_dir)?;
        super::set_marker_owner(file.as_file(), data_dir)?;
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        // Only install into a previously absent, locked slot. Do not follow
        // or replace a file planted between the inspection and publication.
        file.persist_noclobber(data_dir.join(SHUTDOWN_MODE_FILE_NAME))
            .map_err(|error| error.error)?;
        Ok(receipt)
    }

    /// A receipt only narrows the regular start path. It confers no authority.
    pub fn token(&self) -> String {
        self.0.simple().to_string()
    }

    pub fn from_token(token: &str) -> Result<Self> {
        uuid::Uuid::parse_str(token)
            .ok()
            .map(Self)
            .filter(|receipt| receipt.token() == token)
            .ok_or_else(|| BifrostError::Config("Invalid restart marker identity".into()))
    }

    fn bytes(&self) -> Vec<u8> {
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
        for byte in self.0.as_bytes() {
            for bit in (0..8).rev() {
                bytes.push(if byte & (1 << bit) == 0 { b' ' } else { b'\t' });
            }
        }
        bytes
    }

    pub fn is_current(&self, data_dir: &Path) -> Result<bool> {
        self.compare(data_dir, false, None)
    }

    pub fn consume(&self, data_dir: &Path) -> Result<bool> {
        self.compare(data_dir, true, None)
    }

    /// Park this handoff while its child may write to the OS. The waiting
    /// supervisor cannot consume the parked marker, including after a crash
    /// or a lost receipt. Only a verified, successful recovery hands it back.
    pub fn with_recovery_fence(
        &self,
        data_dir: &Path,
        recover: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<()> {
        let changed = || BifrostError::Config("Restart recovery superseded".into());
        let parked = Self(uuid::Uuid::new_v4());
        if !self.compare(data_dir, false, Some(&parked))? {
            return Err(changed());
        }
        // No marker lock is held when entering the OS-proxy lock.
        recover(&parked)?;
        if !parked.compare(data_dir, false, Some(self))? {
            return Err(changed());
        }
        Ok(())
    }

    fn compare(&self, data_dir: &Path, consume: bool, replace: Option<&Self>) -> Result<bool> {
        let _lock = ShutdownMarkerLock::acquire(data_dir)?;
        if read_locked(data_dir)? != Some(SystemProxyShutdownMode::PreserveForRestart) {
            return Ok(false);
        }
        let expected = self.bytes();
        let mut bytes = Vec::new();
        open_marker(data_dir, false)?
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut bytes)?;
        if bytes != expected {
            return Ok(false);
        }
        let path = data_dir.join(SHUTDOWN_MODE_FILE_NAME);
        if let Some(next) = replace {
            let mut file = tempfile::NamedTempFile::new_in(data_dir)?;
            super::set_marker_owner(file.as_file(), data_dir)?;
            file.write_all(&next.bytes())?;
            file.as_file().sync_all()?;
            file.persist(path).map_err(|err| err.error)?;
        } else if consume {
            std::fs::remove_file(path)?;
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
    fn recovery_holds_exact_marker_until_positive_confirmation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let old = RestartHandoffReceipt::reserve(path).unwrap();
        old.with_recovery_fence(path, |held| {
            assert!(!old.consume(path)?);
            assert!(held.is_current(path)?);
            Ok(())
        })
        .unwrap();
        assert!(old.is_current(path).unwrap());
        assert!(old
            .with_recovery_fence(path, |_| {
                write_system_proxy_shutdown_mode(path, SystemProxyShutdownMode::BackgroundCleanup)
            })
            .is_err());
        assert!(old
            .with_recovery_fence(path, |_| panic!("stale actor dispatched"))
            .is_err());
        assert_eq!(
            read_system_proxy_shutdown_mode_checked(path).unwrap(),
            Some(SystemProxyShutdownMode::BackgroundCleanup)
        );
    }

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
        let transferred = RestartHandoffReceipt::from_token(&receipt.token()).unwrap();
        assert!(transferred.is_current(path).unwrap());
        assert!(RestartHandoffReceipt::from_token("").is_err());
        assert!(RestartHandoffReceipt::from_token(&receipt.0.to_string()).is_err());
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
