//! In-process fixture wiring for the Rust CLI test binary, not an upgrade option.

use super::{
    get_target_triple,
    integrity::read_acceptance_checksums,
    manual::{resolve_upgrade_assets, upgrade_manual_with_assets},
    BifrostError, Path, PathBuf, UpgradeInstallOutcome,
};
use std::{cell::RefCell, net::SocketAddr};

thread_local! {
    static FIXTURE: RefCell<Option<Fixture>> = const { RefCell::new(None) };
}

pub(super) struct Fixture {
    checksums: PathBuf,
    mirror: SocketAddr,
}

pub fn install(checksums: PathBuf, mirror: SocketAddr) {
    assert!(mirror.ip().is_loopback());
    FIXTURE.with(|fixture| {
        assert!(fixture
            .replace(Some(Fixture { checksums, mirror }))
            .is_none());
    });
}

pub fn native_target() -> Option<&'static str> {
    get_target_triple()
}

pub(super) fn take() -> Option<Fixture> {
    FIXTURE.with(|fixture| fixture.take())
}

impl Fixture {
    pub(super) fn upgrade(
        self,
        target: &str,
        target_path: &Path,
        version: &str,
    ) -> Result<UpgradeInstallOutcome, BifrostError> {
        let assets = resolve_upgrade_assets(version, None, |_, _| {
            read_acceptance_checksums(&self.checksums)
        })?;
        upgrade_manual_with_assets(target, target_path, version, &assets, &|_, _| {
            vec![format!("http://{}", self.mirror)]
        })
    }
}
