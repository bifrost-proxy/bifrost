use super::{make_release_tag, BifrostError, DownloadTuning};
use ring::digest::{Context, SHA256};
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

const MAX_MANIFEST_BYTES: usize = 128 * 1024;
const MAX_REDIRECTS: usize = 5;

pub(super) type ReleaseChecksums = HashMap<String, String>;

fn official_manifest_url(version: &str) -> Result<String, BifrostError> {
    if version.is_empty()
        || version.len() > 128
        || !version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+' | b'_'))
        || matches!(version, "." | "..")
    {
        return Err(BifrostError::Config(
            "Invalid version for official release checksums".to_string(),
        ));
    }
    let tag = make_release_tag(version);
    Ok(format!(
        "https://github.com/bifrost-proxy/bifrost/releases/download/{tag}/bifrost-v{version}-checksums.txt"
    ))
}

fn is_official_manifest_host(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
            )
        )
}

pub(super) fn load_release_checksums(
    version: &str,
    tuning: DownloadTuning,
) -> Result<ReleaseChecksums, BifrostError> {
    let url = official_manifest_url(version)?;
    let response = official_manifest_client(tuning)?
        .get(url)
        .send()
        .map_err(official_manifest_error)?;
    checksums_from_response(response.status(), response)
}

fn official_manifest_client(
    tuning: DownloadTuning,
) -> Result<reqwest::blocking::Client, BifrostError> {
    // The configured download mirror and opt-in TLS overrides are transport
    // settings. Neither may influence the authorization to install an archive.
    bifrost_core::direct_blocking_reqwest_client_builder()
        .https_only(true)
        .tls_built_in_root_certs(true)
        .tls_built_in_webpki_certs(true)
        .tls_built_in_native_certs(false)
        .connect_timeout(Duration::from_secs(tuning.connect_timeout_secs))
        .timeout(Duration::from_secs(tuning.download_timeout_secs))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if allow_manifest_redirect(attempt.previous().len(), attempt.url()) {
                attempt.follow()
            } else {
                attempt.error("redirect from official release checksum source not allowed")
            }
        }))
        .build()
        .map_err(official_manifest_error)
}

fn allow_manifest_redirect(history_len: usize, url: &reqwest::Url) -> bool {
    history_len <= MAX_REDIRECTS && is_official_manifest_host(url)
}

fn checksums_from_response(
    status: reqwest::StatusCode,
    body: impl Read,
) -> Result<ReleaseChecksums, BifrostError> {
    if status != reqwest::StatusCode::OK {
        return Err(BifrostError::Network(format!(
            "Could not fetch official release checksums: HTTP {status}"
        )));
    }
    read_release_checksums(body)
}

fn official_manifest_error(error: reqwest::Error) -> BifrostError {
    // GitHub CDN redirect URLs can contain signed query parameters.
    BifrostError::Network(format!(
        "Could not fetch official release checksums: {}",
        error.without_url()
    ))
}

fn read_release_checksums(reader: impl Read) -> Result<ReleaseChecksums, BifrostError> {
    let mut text = String::new();
    reader
        .take((MAX_MANIFEST_BYTES + 1) as u64)
        .read_to_string(&mut text)
        .map_err(|e| {
            BifrostError::Parse(format!("Could not read release SHA-256 checksums: {e}"))
        })?;
    if text.len() > MAX_MANIFEST_BYTES {
        return Err(BifrostError::Parse(
            "Official release SHA-256 manifest is too large".to_string(),
        ));
    }

    let mut checksums = HashMap::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let mut fields = line.split_ascii_whitespace();
        let (Some(digest), Some(filename), None) = (fields.next(), fields.next(), fields.next())
        else {
            return Err(BifrostError::Parse(
                "Invalid line in official release SHA-256 manifest".to_string(),
            ));
        };
        // GNU sha256sum may mark a binary input by prefixing its filename with `*`.
        let filename = filename.strip_prefix('*').unwrap_or(filename);
        if filename.is_empty()
            || digest.len() != 64
            || !digest.bytes().all(|byte| byte.is_ascii_hexdigit())
            || checksums
                .insert(filename.to_owned(), digest.to_ascii_lowercase())
                .is_some()
        {
            return Err(BifrostError::Parse(
                "Invalid or duplicate entry in official release SHA-256 manifest".to_string(),
            ));
        }
    }
    if checksums.is_empty() {
        return Err(BifrostError::Parse(
            "Official release SHA-256 manifest is empty".to_string(),
        ));
    }
    Ok(checksums)
}

#[cfg(test)]
pub(super) fn read_acceptance_checksums(path: &Path) -> Result<ReleaseChecksums, BifrostError> {
    let file = File::open(path).map_err(|error| {
        BifrostError::Network(format!(
            "Could not fetch release checksums (test fixture): {error}"
        ))
    })?;
    read_release_checksums(file)
}

pub(super) fn verify_release_archive_checksum(
    path: &Path,
    filename: &str,
    expected_sha256: &str,
) -> Result<(), BifrostError> {
    let mut file = File::open(path)?;
    let mut context = Context::new(&SHA256);
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        context.update(&buffer[..count]);
    }
    let actual = context
        .finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    if actual != expected_sha256 {
        return Err(BifrostError::Parse(format!(
            "SHA-256 mismatch against the official release checksums for {filename}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::upgrade::download::{
        download_file_with_progress, validate_downloaded_archive,
    };
    use std::{env, fs, path::PathBuf};

    const ABC_SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const ARCHIVE: &str = "bifrost-v0.0.205-x86_64-unknown-linux-gnu.tar.gz";

    #[test]
    fn release_manifest_selects_exact_version_platform_and_format() {
        let other = "bifrost-v0.0.205-x86_64-unknown-linux-musl.tar.gz";
        let checksums = format!(
            "{} *{ARCHIVE}\r\n{ABC_SHA256}  {other}\r\n",
            ABC_SHA256.to_ascii_uppercase()
        );
        let entries = read_release_checksums(checksums.as_bytes()).unwrap();
        assert_eq!(entries.get(ARCHIVE).map(String::as_str), Some(ABC_SHA256));
        assert_eq!(entries.get(other).map(String::as_str), Some(ABC_SHA256));
        assert!(!entries.contains_key("bifrost-v0.0.206-x86_64-unknown-linux-gnu.tar.gz"));
        assert!(!entries.contains_key("bifrost-v0.0.205-x86_64-unknown-linux-gnu.tar.xz"));
    }

    #[test]
    fn release_manifest_rejects_invalid_ambiguous_and_oversized_data() {
        let duplicate = format!("{ABC_SHA256}  {ARCHIVE}\n{ABC_SHA256} *{ARCHIVE}\n");
        assert!(read_release_checksums(duplicate.as_bytes()).is_err());
        assert!(read_release_checksums(b"".as_slice()).is_err());
        assert!(read_release_checksums(b"not a checksum".as_slice()).is_err());
        let oversized = vec![b' '; MAX_MANIFEST_BYTES + 1];
        assert!(read_release_checksums(oversized.as_slice()).is_err());
        let unreadable = std::io::repeat(255).take(1);
        assert!(read_release_checksums(unreadable).is_err());
    }

    #[test]
    fn release_archive_checks_bytes_before_extraction() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(ARCHIVE);
        fs::write(&path, b"abc").unwrap();
        verify_release_archive_checksum(&path, ARCHIVE, ABC_SHA256).unwrap();
        fs::write(&path, b"different normal content").unwrap();
        let error = verify_release_archive_checksum(&path, ARCHIVE, ABC_SHA256).unwrap_err();
        assert!(error.to_string().contains("SHA-256 mismatch"));
    }

    #[test]
    fn missing_platform_digest_leaves_the_current_cli_and_backup_untouched() {
        use crate::commands::upgrade::{
            binary_backup_path, manual::upgrade_manual_with_assets, CliUpgradeAssets,
        };
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("bifrost");
        let backup = binary_backup_path(&target);
        fs::write(&target, b"current CLI").unwrap();
        fs::write(&backup, b"older private backup").unwrap();
        let manifest = format!("{ABC_SHA256}  {ARCHIVE}\n");
        let assets =
            CliUpgradeAssets::VerifiedRelease(read_release_checksums(manifest.as_bytes()).unwrap());

        // A different architecture has no usable entry even if the archive
        // extension or the GNU/musl variant changes. No download is attempted.
        for platform in ["aarch64-unknown-linux-gnu", "aarch64-apple-darwin"] {
            let result =
                upgrade_manual_with_assets(platform, &target, "0.0.205", &assets, &|_, _| {
                    panic!("missing digest must not cause network requests")
                });
            assert!(matches!(result, Err(BifrostError::NotFound(_))));
            assert_eq!(fs::read(&target).unwrap(), b"current CLI");
            assert_eq!(fs::read(&backup).unwrap(), b"older private backup");
        }

        // If the destination was already absent, existing recovery still
        // restores the locally held backup, not a downloaded artifact.
        fs::remove_file(&target).unwrap();
        let result = upgrade_manual_with_assets(
            "aarch64-apple-darwin",
            &target,
            "0.0.205",
            &assets,
            &|_, _| panic!("missing digest must not cause network requests"),
        );
        assert!(matches!(result, Err(BifrostError::NotFound(_))));
        assert_eq!(fs::read(&target).unwrap(), b"older private backup");
        assert!(!backup.exists());
    }

    #[test]
    fn official_manifest_url_and_redirect_scope_are_fixed() {
        for version in ["0.0.205", "0.0.206-beta.1", "0.0.206-nightly.1"] {
            let url = official_manifest_url(version).unwrap();
            assert_eq!(url, format!("https://github.com/bifrost-proxy/bifrost/releases/download/v{version}/bifrost-v{version}-checksums.txt"));
        }
        assert!(official_manifest_url("").is_err());
        for url in [
            "https://github.com/",
            "https://release-assets.githubusercontent.com/",
            "https://objects.githubusercontent.com/",
        ] {
            assert!(is_official_manifest_host(&url.parse().unwrap()));
        }
        for url in [
            "http://github.com/",
            "https://github.com:444/",
            "https://example.com/",
        ] {
            assert!(!is_official_manifest_host(&url.parse().unwrap()));
        }

        let official = "https://release-assets.githubusercontent.com/"
            .parse()
            .unwrap();
        assert!(allow_manifest_redirect(MAX_REDIRECTS, &official));
        assert!(!allow_manifest_redirect(MAX_REDIRECTS + 1, &official));
    }

    #[test]
    fn official_manifest_transport_rejects_plain_http_and_non_200_metadata() {
        let client = official_manifest_client(DownloadTuning::default()).unwrap();
        let error = client.get("http://localhost/").send().unwrap_err();
        let reason = official_manifest_error(error).to_string();
        assert!(reason.contains("official release checksums"));
        assert!(!reason.contains("http://localhost/"));

        let manifest = format!("{ABC_SHA256}  {ARCHIVE}\n");
        for status in [
            reqwest::StatusCode::NOT_FOUND,
            reqwest::StatusCode::PARTIAL_CONTENT,
            reqwest::StatusCode::NO_CONTENT,
        ] {
            let error = checksums_from_response(status, manifest.as_bytes()).unwrap_err();
            assert!(error.to_string().contains(status.as_str()));
        }
        let entries =
            checksums_from_response(reqwest::StatusCode::OK, manifest.as_bytes()).unwrap();
        assert_eq!(entries.get(ARCHIVE).map(String::as_str), Some(ABC_SHA256));
    }

    #[test]
    #[ignore = "requires the loopback private CA fixture from test_upgrade_tls_trust_e2e.sh"]
    fn mirrored_release_archive_transport_with_independent_trust_fixture() {
        let _guard = crate::commands::UPGRADE_ENV_LOCK.lock().unwrap();
        let ca = PathBuf::from(env::var_os("UPGRADE_TLS_FIXTURE_CA").unwrap());
        let manifest = File::open(env::var_os("UPGRADE_TLS_FIXTURE_MANIFEST").unwrap()).unwrap();
        let checksums = read_release_checksums(manifest).unwrap();
        let expected = checksums.get(ARCHIVE).unwrap();
        let base = env::var("UPGRADE_TLS_FIXTURE_MIRROR").unwrap();
        let url = format!("{base}/{ARCHIVE}");
        let tuning = DownloadTuning {
            connect_timeout_secs: 2,
            download_timeout_secs: 8,
            mirror_probe_timeout_secs: 2,
            download_tries: 1,
        };
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join(ARCHIVE);

        let no_ca = download_file_with_progress(&url, &output, tuning).unwrap_err();
        assert!(no_ca.to_string().to_lowercase().contains("cert"));

        env::set_var("BIFROST_GITHUB_CA_BUNDLE", ca);
        download_file_with_progress(&url, &output, tuning).unwrap();
        verify_release_archive_checksum(&output, ARCHIVE, expected).unwrap();
        validate_downloaded_archive(&output, "tar.gz").unwrap();
        env::remove_var("BIFROST_GITHUB_CA_BUNDLE");

        env::set_var("BIFROST_UPGRADE_UNSAFE_SSL", "1");
        download_file_with_progress(&url, &output, tuning).unwrap();
        verify_release_archive_checksum(&output, ARCHIVE, expected).unwrap();
        validate_downloaded_archive(&output, "tar.gz").unwrap();
        env::remove_var("BIFROST_UPGRADE_UNSAFE_SSL");
    }
}
