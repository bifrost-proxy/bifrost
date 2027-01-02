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
    let response = fetch_manifest_response(&url, tuning)?;
    checksums_from_response(response.status(), response)
}

fn fetch_manifest_response(
    url: &str,
    tuning: DownloadTuning,
) -> Result<reqwest::blocking::Response, BifrostError> {
    // Prefer direct connections so local TLS interception does not break
    // working upgrades. A configured forwarding proxy is only a retry
    // transport; it never supplies release metadata or certificate roots.
    with_forwarding_proxy(
        |proxy| official_manifest_client(tuning, proxy)?.get(url).send(),
        official_manifest_proxy,
    )
    .map_err(official_manifest_error)
}

fn with_forwarding_proxy<T>(
    mut request: impl FnMut(Option<reqwest::Proxy>) -> Result<T, reqwest::Error>,
    configured_proxy: impl FnOnce() -> Option<reqwest::Proxy>,
) -> Result<T, reqwest::Error> {
    match request(None) {
        Err(error) if error.is_connect() || error.is_timeout() => {
            if let Some(proxy) = configured_proxy() {
                request(Some(proxy))
            } else {
                Err(error)
            }
        }
        result => result,
    }
}

fn official_manifest_proxy() -> Option<reqwest::Proxy> {
    let value = ["https_proxy", "HTTPS_PROXY"]
        .into_iter()
        .find_map(|name| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
        })?;
    parse_forwarding_proxy(value.trim(), reqwest::NoProxy::from_env())
}

fn parse_forwarding_proxy(
    value: &str,
    no_proxy: Option<reqwest::NoProxy>,
) -> Option<reqwest::Proxy> {
    let route = reqwest::Url::parse(value).ok()?;
    if !matches!(route.scheme(), "http" | "https") || route.host_str().is_none() {
        return None;
    }
    reqwest::Proxy::https(route)
        .ok()
        .map(|proxy| proxy.no_proxy(no_proxy))
}

fn official_manifest_client(
    tuning: DownloadTuning,
    proxy: Option<reqwest::Proxy>,
) -> Result<reqwest::blocking::Client, reqwest::Error> {
    // The configured download mirror and opt-in TLS overrides are transport
    // settings. Neither may influence the authorization to install an archive.
    let builder = bifrost_core::http_client::webpki_blocking_client_builder();
    let builder = if let Some(proxy) = proxy {
        builder.proxy(proxy)
    } else {
        builder
    };
    builder
        .https_only(true)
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
    fn manifest_retry_uses_configured_proxy_only_for_connection_errors() {
        use std::net::TcpListener;
        let client = bifrost_core::direct_blocking_reqwest_client_builder()
            .timeout(Duration::from_millis(250))
            .build()
            .unwrap();
        let direct_error = || {
            // Hold a listener open without sending any response. Unlike a
            // released port this cannot be picked up by another CI test.
            let local = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = local.local_addr().unwrap();
            client.get(format!("http://{address}")).send().unwrap_err()
        };
        let configured = || parse_forwarding_proxy("http://127.0.0.1:8080", None);
        let mut attempts = Vec::new();
        let value = with_forwarding_proxy(
            |proxy| {
                attempts.push(proxy.is_some());
                if proxy.is_some() {
                    Ok("second route")
                } else {
                    Err(direct_error())
                }
            },
            configured,
        )
        .unwrap();
        assert_eq!(value, "second route");
        assert_eq!(attempts, [false, true]);

        let error = with_forwarding_proxy::<()>(
            |proxy| {
                assert!(proxy.is_none());
                Err(direct_error())
            },
            || None,
        )
        .unwrap_err();
        assert!(error.is_connect() || error.is_timeout(), "{error:?}");
        let error = with_forwarding_proxy::<()>(
            |proxy| {
                assert!(proxy.is_none());
                Err(client.get("invalid URL").send().unwrap_err())
            },
            || panic!("invalid requests must not attempt proxy fallback"),
        )
        .unwrap_err();
        assert!(error.is_builder());
        assert_eq!(
            with_forwarding_proxy(
                |proxy| {
                    assert!(proxy.is_none());
                    Ok("direct")
                },
                || panic!("working direct connections must not use the proxy"),
            )
            .unwrap(),
            "direct"
        );
    }

    #[test]
    fn manifest_transport_connects_via_proxy_in_an_isolated_process() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::process::Command;
        use std::sync::mpsc;
        use std::thread;
        const CHILD: &str = "BIFROST_TEST_MANIFEST_PROXY_CHILD";
        if env::var_os(CHILD).is_none() {
            let result = Command::new(env::current_exe().unwrap())
                .args([
                    "--exact",
                    "commands::upgrade::integrity::tests::manifest_transport_connects_via_proxy_in_an_isolated_process",
                ])
                .env(CHILD, "1")
                .env_remove("https_proxy")
                .env_remove("HTTPS_PROXY")
                .env_remove("no_proxy")
                .env_remove("NO_PROXY")
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{}{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }

        let unused = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = unused.local_addr().unwrap();
        drop(unused);
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        env::set_var(
            "HTTPS_PROXY",
            format!("http://{}", proxy.local_addr().unwrap()),
        );
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let (mut connection, _) = proxy.accept().unwrap();
            connection
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = String::new();
            BufReader::new(&connection).read_line(&mut request).unwrap();
            sender.send(request).unwrap();
            // An unavailable tunnel is an error, never substitute release data.
            connection
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n")
                .unwrap();
        });

        let tuning = DownloadTuning {
            connect_timeout_secs: 2,
            download_timeout_secs: 4,
            ..Default::default()
        };
        let error = fetch_manifest_response(&format!("https://{origin}/"), tuning).unwrap_err();
        assert!(error
            .to_string()
            .contains("Could not fetch official release checksums"));
        let request = receiver.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(
            request.starts_with(&format!("CONNECT {origin} ")),
            "{request}"
        );
    }

    #[test]
    fn checksum_forwarding_proxy_allows_http_connect_transports_only() {
        for value in ["http://127.0.0.1:8080", "https://proxy.example.com"] {
            assert!(parse_forwarding_proxy(value, None).is_some());
        }
        for value in [
            "not a uri",
            "file:///tmp/socket",
            "socks5://proxy.example.com",
        ] {
            assert!(parse_forwarding_proxy(value, None).is_none());
        }
    }

    #[test]
    fn official_manifest_transport_rejects_plain_http_and_non_200_metadata() {
        let client = official_manifest_client(DownloadTuning::default(), None).unwrap();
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

        // A local CA can authenticate an Admin endpoint but must not be
        // allowed to authorize release checksums, even when already cached.
        let previous = env::var_os("SSL_CERT_FILE");
        env::set_var("SSL_CERT_FILE", &ca);
        bifrost_core::invalidate_native_certificate_cache();
        let direct = bifrost_core::direct_blocking_reqwest_client_builder()
            .timeout(Duration::from_secs(8))
            .build()
            .unwrap()
            .get(&url)
            .send();
        let official = official_manifest_client(tuning, None)
            .unwrap()
            .get(&url)
            .send();
        match previous {
            Some(value) => env::set_var("SSL_CERT_FILE", value),
            None => env::remove_var("SSL_CERT_FILE"),
        }
        bifrost_core::invalidate_native_certificate_cache();
        assert!(direct.unwrap().status().is_success());
        assert!(bifrost_core::http_client::is_unknown_ca_tls_error(
            &official.unwrap_err()
        ));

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
