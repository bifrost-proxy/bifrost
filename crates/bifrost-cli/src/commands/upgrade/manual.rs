use super::{integrity::load_release_checksums, *};

fn is_write_denied(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    )
}

pub(super) fn install_error(target: &Path, error: BifrostError) -> BifrostError {
    match error {
        BifrostError::Io(e) if is_write_denied(&e) => BifrostError::Io(io::Error::new(
            e.kind(),
            format!(
                "Cannot replace {}: {e}. The installation directory must be writable. Ask the installation owner to update Bifrost or use the original deployment method.",
                target.display()
            ),
        )),
        other => other,
    }
}

#[cfg(unix)]
pub(super) fn check_install_directory(target: &Path) -> Result<(), BifrostError> {
    // Atomic replacement needs a sibling file, even when the executable itself is writable.
    let dir = target.parent().unwrap_or_else(|| Path::new("."));
    tempfile::NamedTempFile::new_in(dir)
        .and_then(|probe| probe.close())
        .map_err(|e| install_error(target, BifrostError::Io(e)))
}

pub(super) fn upgrade_manual(
    target_path: &Path,
    version: &str,
) -> Result<UpgradeInstallOutcome, BifrostError> {
    let target = get_target_triple().ok_or_else(|| {
        BifrostError::Config("Unsupported platform for automatic upgrade".to_string())
    })?;

    #[cfg(test)]
    if let Some(fixture) = super::acceptance_fixture::take() {
        return fixture.upgrade(target, target_path, version);
    }

    let assets = resolve_upgrade_assets(
        version,
        test_upgrade_archive_override()?,
        load_release_checksums,
    )?;
    upgrade_manual_with_assets(
        target,
        target_path,
        version,
        &assets,
        &ordered_download_bases,
    )
}

/// The public command always supplies the fixed official GitHub loader here.
/// Accepting a function keeps manual-upgrade tests offline without introducing
/// a production environment variable or alternate trust endpoint.
pub(super) fn resolve_upgrade_assets(
    version: &str,
    local_archive: Option<(PathBuf, &'static str)>,
    load_checksums: impl FnOnce(&str, DownloadTuning) -> Result<ReleaseChecksums, BifrostError>,
) -> Result<CliUpgradeAssets, BifrostError> {
    Ok(match local_archive {
        Some((archive, extension)) => CliUpgradeAssets::LocalArchive(archive, extension),
        None => {
            println!("{}", "Fetching official release checksums...".bright_cyan());
            CliUpgradeAssets::VerifiedRelease(load_checksums(version, DownloadTuning::from_env())?)
        }
    })
}

pub(super) fn upgrade_manual_with_assets(
    target: &str,
    target_path: &Path,
    version: &str,
    assets: &CliUpgradeAssets,
    download_bases: &impl Fn(&str, DownloadTuning) -> Vec<String>,
) -> Result<UpgradeInstallOutcome, BifrostError> {
    let temp_dir = tempfile::tempdir().map_err(|e| BifrostError::Io(std::io::Error::other(e)))?;

    let mut effective_target = target.to_string();

    let install_result = download_and_install(
        target,
        version,
        target_path,
        &temp_dir,
        assets,
        download_bases,
    );

    let needs_musl_fallback = match &install_result {
        Ok(UpgradeInstallOutcome::Installed) => !verify_binary(target_path),
        #[cfg(windows)]
        Ok(UpgradeInstallOutcome::DeferredWindows(_)) => false,
        // A different libc cannot fix local access errors after preflight.
        Err(BifrostError::Io(e)) if is_write_denied(e) => false,
        Err(_) => true,
    };

    let install_outcome = if needs_musl_fallback {
        if let Some(musl_target) = get_musl_fallback_triple(target) {
            let reason = match &install_result {
                Err(error) => format!("download/install failed: {error}"),
                Ok(_) => "binary failed to run — likely a glibc version mismatch".to_owned(),
            };
            println!(
                "{}",
                format!("⚠ {} binary {}", target, reason).bright_yellow()
            );
            println!(
                "{}",
                format!("  Retrying with musl build: {}", musl_target).bright_cyan()
            );

            let fallback_result = match download_and_install(
                &musl_target,
                version,
                target_path,
                &temp_dir,
                assets,
                download_bases,
            ) {
                Ok(outcome) => outcome,
                Err(error) => {
                    if install_result.is_ok() || !target_path.exists() {
                        restore_binary_backup_best_effort(target_path);
                    }
                    return Err(error);
                }
            };

            if matches!(fallback_result, UpgradeInstallOutcome::Installed)
                && !verify_binary(target_path)
            {
                restore_binary_backup_best_effort(target_path);
                return Err(BifrostError::Config(
                    "Fallback musl binary also failed to run. Try installing manually with:\n  curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash".to_string(),
                ));
            }

            effective_target = musl_target;
            println!("{}", "✓ musl fallback succeeded".bright_green());
            fallback_result
        } else if let Err(e) = install_result {
            // A download or integrity failure does not replace the installed
            // binary. Do not consume a stale backup in that case.
            if !target_path.exists() {
                restore_binary_backup_best_effort(target_path);
            }
            return Err(e);
        } else {
            restore_binary_backup_best_effort(target_path);
            return Err(BifrostError::Config(
                "Installed binary failed verification (`bifrost --version` returned non-zero). Try installing manually with:\n  curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash".to_string(),
            ));
        }
    } else {
        install_result?
    };

    println!(
        "{}",
        format!("✓ Upgrade completed successfully! ({})", effective_target)
            .bright_green()
            .bold()
    );
    Ok(install_outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn official_checksum_loader_is_required_for_network_upgrade() {
        let assets = resolve_upgrade_assets("99.0.1", None, |version, _tuning| {
            assert_eq!(version, "99.0.1");
            Ok(ReleaseChecksums::new())
        })
        .unwrap();
        assert!(matches!(assets, CliUpgradeAssets::VerifiedRelease(_)));
        assert!(matches!(
            resolve_upgrade_assets("99.0.1", None, |_, _| Err(BifrostError::Network(
                "official fixture unavailable".to_owned()
            ))),
            Err(BifrostError::Network(_))
        ));
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use ring::digest::{digest, SHA256};
        use std::net::TcpListener;
        use std::os::unix::fs::PermissionsExt;

        const FIXTURE_VERSION: &str = "99.0.1";
        const GNU: &str = "x86_64-unknown-linux-gnu";
        const MUSL: &str = "x86_64-unknown-linux-musl";
        const MAC: &str = "aarch64-apple-darwin";

        fn fixture_archive(platform: &str, exit: u8) -> (String, Vec<u8>) {
            let tmp = tempfile::tempdir().unwrap();
            let root = format!("bifrost-v{FIXTURE_VERSION}-{platform}");
            let binary = tmp.path().join(&root).join("bifrost");
            fs::create_dir(binary.parent().unwrap()).unwrap();
            fs::write(
                &binary,
                format!("#!/bin/sh\nprintf '%s\\n' 'bifrost {FIXTURE_VERSION}'\nexit {exit}\n"),
            )
            .unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
            let name = format!("{root}.tar.gz");
            let archive = tmp.path().join(&name);
            assert!(Command::new("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(tmp.path())
                .arg(root)
                .status()
                .unwrap()
                .success());
            (name, fs::read(archive).unwrap())
        }

        fn manifest(name: &str, archive: &[u8]) -> CliUpgradeAssets {
            let hash = digest(&SHA256, archive)
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            CliUpgradeAssets::VerifiedRelease(ReleaseChecksums::from([(name.to_owned(), hash)]))
        }

        // Only test code supplies a local transport; the production command has
        // no setting that can choose the official manifest trust source.
        fn serve_archive(name: String, archive: Vec<u8>) -> (String, thread::JoinHandle<()>) {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let handle = thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(10);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "archive was not requested");
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("accept loopback archive request: {error}"),
                    }
                };
                use std::io::{BufRead, BufReader};
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut request = String::new();
                let mut reader = BufReader::new(&mut stream);
                reader.read_line(&mut request).unwrap();
                let mut header = String::new();
                while reader.read_line(&mut header).unwrap() != 0 && header != "\r\n" {
                    header.clear();
                }
                assert_eq!(
                    request.split_ascii_whitespace().nth(1),
                    Some(
                        format!(
                            "/bifrost-proxy/bifrost/releases/download/v{FIXTURE_VERSION}/{name}"
                        )
                        .as_str()
                    ),
                );
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    archive.len()
                )
                .unwrap();
                stream.write_all(&archive).unwrap();
            });
            (base, handle)
        }

        #[test]
        fn install_directory_probe_leaves_no_files_and_preserves_missing_directory_error() {
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("bifrost");
            fs::write(&target, b"installed CLI").unwrap();
            check_install_directory(&target).unwrap();
            assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
            let missing = tmp.path().join("missing/bifrost");
            let error = check_install_directory(&missing).unwrap_err();
            assert!(matches!(error, BifrostError::Io(e) if e.kind() == io::ErrorKind::NotFound));
            assert!(!missing.parent().unwrap().exists());
        }

        #[test]
        fn manual_upgrade_preserves_late_permission_denial_instead_of_retrying_musl() {
            let _guard = crate::commands::UPGRADE_ENV_LOCK.lock().unwrap();
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("bifrost");
            fs::write(&target, b"installed CLI").unwrap();
            check_install_directory(&target).unwrap();
            // Simulate losing access between preflight and atomic replacement.
            let (name, bytes) = fixture_archive(GNU, 0);
            let assets = manifest(&name, &bytes);
            fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o555)).unwrap();
            if tempfile::NamedTempFile::new_in(tmp.path()).is_ok() {
                // Privileged test runners can bypass directory mode bits.
                fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();
                return;
            }
            let (base, handle) = serve_archive(name, bytes);
            let result =
                upgrade_manual_with_assets(GNU, &target, FIXTURE_VERSION, &assets, &|_, _| {
                    vec![base.clone()]
                });
            fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();
            handle.join().unwrap();
            let error = result.expect_err("the GNU install must fail");
            assert!(
                matches!(&error, BifrostError::Io(e) if e.kind() == io::ErrorKind::PermissionDenied)
            );
            assert!(error.to_string().contains(&target.display().to_string()));
            assert_eq!(fs::read(&target).unwrap(), b"installed CLI");
            assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 1);
        }

        #[test]
        fn manual_upgrade_accepts_only_verified_fixture_on_gnu_musl_fallback() {
            let _guard = crate::commands::UPGRADE_ENV_LOCK.lock().unwrap();
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("bifrost");
            fs::write(&target, b"installed CLI").unwrap();
            let (name, bytes) = fixture_archive(MUSL, 0);
            let assets = manifest(&name, &bytes);
            let (base, handle) = serve_archive(name, bytes);
            let outcome =
                upgrade_manual_with_assets(GNU, &target, FIXTURE_VERSION, &assets, &|_, _| {
                    vec![base.clone()]
                })
                .unwrap();
            handle.join().unwrap();
            assert!(matches!(outcome, UpgradeInstallOutcome::Installed));
            verify_installed_cli_target_version(&target, FIXTURE_VERSION).unwrap();
            assert_eq!(
                fs::read(binary_backup_path(&target)).unwrap(),
                b"installed CLI"
            );
        }

        #[test]
        fn manual_upgrade_rejects_another_normal_archive_without_replacing_cli() {
            let _guard = crate::commands::UPGRADE_ENV_LOCK.lock().unwrap();
            let tmp = tempfile::tempdir().unwrap();
            let target = tmp.path().join("bifrost");
            fs::write(&target, b"installed CLI").unwrap();
            let (name, expected) = fixture_archive(MAC, 0);
            let (_, different_normal_build) = fixture_archive(MAC, 1);
            let assets = manifest(&name, &expected);
            let (base, handle) = serve_archive(name, different_normal_build);
            let result =
                upgrade_manual_with_assets(MAC, &target, FIXTURE_VERSION, &assets, &|_, _| {
                    vec![base.clone()]
                });
            handle.join().unwrap();
            assert!(matches!(result, Err(error) if error.to_string().contains("SHA-256 mismatch")));
            assert_eq!(fs::read(&target).unwrap(), b"installed CLI");
            assert!(!binary_backup_path(&target).exists());
        }

        #[test]
        fn manual_upgrade_restores_original_if_verified_fixture_cannot_run() {
            let _guard = crate::commands::UPGRADE_ENV_LOCK.lock().unwrap();
            for (platform, fixture_platform) in [(MAC, MAC), (GNU, MUSL), (GNU, GNU)] {
                let tmp = tempfile::tempdir().unwrap();
                let target = tmp.path().join("bifrost");
                fs::write(&target, b"installed CLI").unwrap();
                let (name, bytes) = fixture_archive(fixture_platform, 1);
                let assets = manifest(&name, &bytes);
                let (base, handle) = serve_archive(name, bytes);
                let result = upgrade_manual_with_assets(
                    platform,
                    &target,
                    FIXTURE_VERSION,
                    &assets,
                    &|_, _| vec![base.clone()],
                );
                handle.join().unwrap();
                assert!(result.is_err());
                assert_eq!(fs::read(&target).unwrap(), b"installed CLI");
                assert!(!binary_backup_path(&target).exists());
            }
        }
    }
}
