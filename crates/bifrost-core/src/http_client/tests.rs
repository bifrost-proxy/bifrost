use super::{
    apply_remote_relay_headers, direct_blocking_plaintext_reqwest_client_builder,
    direct_blocking_reqwest_client_builder, direct_reqwest_client_builder, direct_ureq_agent,
    direct_ureq_agent_builder, github_blocking_reqwest_client_builder,
    github_ca_file_paths_from_env, github_reqwest_client_builder, github_unsafe_ssl_from_env,
    is_unknown_ca_error_message, is_unknown_ca_tls_error, load_reqwest_certificate,
    load_reqwest_certificate_bundle, outbound_blocking_reqwest_client_builder,
    outbound_ca_file_paths_from_env, outbound_reqwest_client_builder, outbound_unsafe_ssl_from_env,
    parse_native_root_certificates, parse_remote_relay_headers, proxied_reqwest_client_builder,
    remote_relay_ca_file_paths_from_env, remote_relay_reqwest_client_builder,
    remote_relay_reqwest_client_builder_with_native_certs,
    remote_relay_sse_reqwest_client_builder_with_native_certs, remote_relay_unsafe_ssl_from_env,
    remote_relay_uses_native_certs_eagerly, should_eagerly_load_native_certs,
    SharedHttpClientCache, BIFROST_CA_BUNDLE_ENV, BIFROST_CA_DIR_ENV, BIFROST_UNSAFE_SSL_ENV,
    BIFROST_USE_NATIVE_CERTS_ENV, COMMON_CA_DIR_ENVS, COMMON_CA_FILE_ENVS, GITHUB_CA_BUNDLE_ENV,
    GITHUB_CA_DIR_ENV, GITHUB_UNSAFE_SSL_ENV, REMOTE_RELAY_CA_BUNDLE_ENV, REMOTE_RELAY_HEADERS_ENV,
    REMOTE_RELAY_TRUST_PROFILE, REMOTE_UNSAFE_SSL_ENV, UPGRADE_CA_BUNDLE_ENV, UPGRADE_CA_DIR_ENV,
    UPGRADE_UNSAFE_SSL_ENV,
};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

fn proxy_env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[test]
fn shared_http_client_reuses_generation_and_rebuilds_after_change() {
    let cache = SharedHttpClientCache::default();
    let first = cache
        .get_or_build(1, || reqwest::Client::builder().build())
        .unwrap();
    let same = cache
        .get_or_build(1, || panic!("same generation must not rebuild"))
        .unwrap();
    let next = cache
        .get_or_build(2, || reqwest::Client::builder().build())
        .unwrap();

    assert!(Arc::ptr_eq(&first, &same));
    assert!(!Arc::ptr_eq(&first, &next));
}

#[test]
fn cached_native_certificate_der_is_wrapped_for_reqwest() {
    let certificates = parse_native_root_certificates(&[b"cached-native-root".to_vec()]);

    assert_eq!(certificates.len(), 1);
}

fn with_invalid_proxy_env<T>(f: impl FnOnce() -> T) -> T {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let vars = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"];
    let saved: Vec<(String, Option<String>)> = vars
        .iter()
        .map(|key| (key.to_string(), std::env::var(key).ok()))
        .collect();

    for key in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"] {
        std::env::set_var(key, "http://127.0.0.1:1");
    }
    std::env::remove_var("NO_PROXY");

    let result = f();

    for (key, value) in saved {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    result
}

fn ca_env_vars() -> Vec<&'static str> {
    let mut vars = vec![
        REMOTE_RELAY_CA_BUNDLE_ENV,
        REMOTE_UNSAFE_SSL_ENV,
        BIFROST_CA_BUNDLE_ENV,
        BIFROST_CA_DIR_ENV,
        BIFROST_UNSAFE_SSL_ENV,
        BIFROST_USE_NATIVE_CERTS_ENV,
        GITHUB_CA_BUNDLE_ENV,
        GITHUB_CA_DIR_ENV,
        GITHUB_UNSAFE_SSL_ENV,
        UPGRADE_CA_BUNDLE_ENV,
        UPGRADE_CA_DIR_ENV,
        UPGRADE_UNSAFE_SSL_ENV,
    ];
    vars.extend(COMMON_CA_FILE_ENVS.iter().copied());
    vars.extend(COMMON_CA_DIR_ENVS.iter().copied());
    vars
}

fn env_name_matches(actual: &str, expected: &str) -> bool {
    if cfg!(windows) {
        actual.eq_ignore_ascii_case(expected)
    } else {
        actual == expected
    }
}

fn with_ca_envs_cleared<T>(f: impl FnOnce() -> T) -> T {
    let vars = ca_env_vars();
    let saved: Vec<(&'static str, Option<std::ffi::OsString>)> = vars
        .iter()
        .map(|key| (*key, std::env::var_os(key)))
        .collect();
    for key in &vars {
        std::env::remove_var(key);
    }

    let result = f();

    for (key, value) in saved {
        match value {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    result
}

fn spawn_local_http_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0_u8; 1024];
        let _ = stream.read(&mut buffer);
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        let _ = stream.flush();
    });
    format!("http://{addr}")
}

#[test]
fn blocking_reqwest_builder_bypasses_proxy_env() {
    with_invalid_proxy_env(|| {
        let url = spawn_local_http_server();
        let response = direct_blocking_reqwest_client_builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap()
            .get(url)
            .send()
            .unwrap()
            .text()
            .unwrap();
        assert_eq!(response, "ok");
    });
}

#[test]
fn async_reqwest_builder_bypasses_proxy_env() {
    with_invalid_proxy_env(|| {
        let url = spawn_local_http_server();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let response = runtime.block_on(async move {
            direct_reqwest_client_builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap()
                .get(url)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        });
        assert_eq!(response, "ok");
    });
}

#[test]
fn ureq_builder_bypasses_proxy_env() {
    with_invalid_proxy_env(|| {
        let url = spawn_local_http_server();
        let response = direct_ureq_agent_builder()
            .timeout(Duration::from_secs(2))
            .build()
            .get(&url)
            .call()
            .unwrap()
            .into_string()
            .unwrap();
        assert_eq!(response, "ok");
    });
}

#[test]
fn direct_ureq_agent_builds() {
    // Just ensure construction succeeds and returns a usable agent.
    let _agent = direct_ureq_agent();
}

#[test]
fn format_reqwest_error_includes_top_level_message() {
    let error = direct_blocking_reqwest_client_builder()
        .build()
        .unwrap()
        .get("http://")
        .send()
        .unwrap_err();

    let message = super::format_reqwest_error(&error);

    assert!(message.contains("builder error") || message.contains("relative URL"));
}

#[test]
fn load_certificate_errors_on_missing_file() {
    let err = load_reqwest_certificate(std::path::Path::new("/nonexistent/ca.pem")).unwrap_err();
    assert!(err.contains("read CA certificate"));
}

#[test]
fn load_certificate_ok_branch_with_empty_bundle() {
    // reqwest accepts a PEM file with no certificate blocks, exercising the
    // Ok arm of load_reqwest_certificate without needing a real cert.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.pem");
    std::fs::write(&path, b"# no certificates here\n").unwrap();
    assert!(load_reqwest_certificate(&path).is_ok());
}

#[test]
fn load_certificate_bundle_accepts_valid_pem_bundle() {
    let pem = include_bytes!("../../../bifrost-tls/testdata/test-rsa-ca.crt");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ca-bundle.pem");
    std::fs::write(&path, pem).unwrap();

    let certs = load_reqwest_certificate_bundle(&path).unwrap();

    assert!(!certs.is_empty());
}

#[test]
fn remote_relay_ca_bundle_env_accepts_path_lists() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    with_ca_envs_cleared(|| {
        let dir = tempfile::tempdir().unwrap();
        let ca1 = dir.path().join("ca1.pem");
        let ca2 = dir.path().join("ca2.pem");
        std::fs::write(&ca1, b"# empty bundle\n").unwrap();
        std::fs::write(&ca2, b"# empty bundle\n").unwrap();
        let joined = std::env::join_paths([&ca1, &ca2]).unwrap();
        std::env::set_var(REMOTE_RELAY_CA_BUNDLE_ENV, joined);

        let paths = remote_relay_ca_file_paths_from_env()
            .into_iter()
            .filter(|(source, _)| source == REMOTE_RELAY_CA_BUNDLE_ENV)
            .map(|(_, path)| path)
            .collect::<Vec<_>>();

        assert_eq!(paths, vec![ca1, ca2]);
    });
}

#[test]
fn remote_relay_ca_file_envs_include_common_tooling_overrides() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    with_ca_envs_cleared(|| {
        let dir = tempfile::tempdir().unwrap();
        for env_name in COMMON_CA_FILE_ENVS {
            let ca = dir.path().join(format!("{env_name}.pem"));
            std::fs::write(&ca, b"# empty bundle\n").unwrap();
            std::env::set_var(env_name, &ca);
            let paths = remote_relay_ca_file_paths_from_env();
            assert!(
                paths
                    .iter()
                    .any(|(source, path)| env_name_matches(source, env_name) && path == &ca),
                "{env_name} should be accepted as an extra CA bundle source"
            );
            std::env::remove_var(env_name);
        }
    });
}

#[test]
fn github_ca_file_envs_include_scoped_global_and_common_overrides() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    with_ca_envs_cleared(|| {
        let dir = tempfile::tempdir().unwrap();
        let envs = [
            GITHUB_CA_BUNDLE_ENV,
            UPGRADE_CA_BUNDLE_ENV,
            BIFROST_CA_BUNDLE_ENV,
            "SSL_CERT_FILE",
            "REQUESTS_CA_BUNDLE",
            "CURL_CA_BUNDLE",
            "NODE_EXTRA_CA_CERTS",
            "GIT_SSL_CAINFO",
            "AWS_CA_BUNDLE",
            "PIP_CERT",
            "NPM_CONFIG_CAFILE",
            "npm_config_cafile",
            "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
        ];
        for env_name in envs {
            let ca = dir.path().join(format!("{env_name}.pem"));
            std::fs::write(&ca, b"# empty bundle\n").unwrap();
            std::env::set_var(env_name, &ca);
            let paths = github_ca_file_paths_from_env();
            assert!(
                paths
                    .iter()
                    .any(|(source, path)| env_name_matches(source, env_name) && path == &ca),
                "{env_name} should be accepted as a GitHub CA bundle source"
            );
            std::env::remove_var(env_name);
        }
    });
}

#[test]
fn outbound_ca_file_envs_include_global_and_common_overrides() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    with_ca_envs_cleared(|| {
        let dir = tempfile::tempdir().unwrap();
        let envs = [
            BIFROST_CA_BUNDLE_ENV,
            "SSL_CERT_FILE",
            "REQUESTS_CA_BUNDLE",
            "CURL_CA_BUNDLE",
            "NODE_EXTRA_CA_CERTS",
            "GIT_SSL_CAINFO",
            "AWS_CA_BUNDLE",
            "PIP_CERT",
            "NPM_CONFIG_CAFILE",
            "npm_config_cafile",
            "GRPC_DEFAULT_SSL_ROOTS_FILE_PATH",
        ];
        for env_name in envs {
            let ca = dir.path().join(format!("{env_name}.pem"));
            std::fs::write(&ca, b"# empty bundle\n").unwrap();
            std::env::set_var(env_name, &ca);
            let paths = outbound_ca_file_paths_from_env();
            assert!(
                paths
                    .iter()
                    .any(|(source, path)| env_name_matches(source, env_name) && path == &ca),
                "{env_name} should be accepted as an outbound CA bundle source"
            );
            std::env::remove_var(env_name);
        }
    });
}

#[test]
fn remote_relay_builder_bypasses_proxy_env() {
    with_invalid_proxy_env(|| {
        let url = spawn_local_http_server();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let response = runtime.block_on(async move {
            remote_relay_reqwest_client_builder()
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap()
                .get(url)
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap()
        });
        assert_eq!(response, "ok");
    });
}

#[test]
fn remote_relay_builder_builds_with_explicit_ca_bundle() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let saved = std::env::var_os(REMOTE_RELAY_CA_BUNDLE_ENV);
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("ca.pem");
    std::fs::write(
        &ca,
        include_bytes!("../../../bifrost-tls/testdata/test-rsa-ca.crt"),
    )
    .unwrap();
    std::env::set_var(REMOTE_RELAY_CA_BUNDLE_ENV, &ca);

    let result = remote_relay_reqwest_client_builder().build();

    match saved {
        Some(value) => std::env::set_var(REMOTE_RELAY_CA_BUNDLE_ENV, value),
        None => std::env::remove_var(REMOTE_RELAY_CA_BUNDLE_ENV),
    }
    assert!(result.is_ok());
}

#[test]
fn github_builders_build_with_explicit_ca_bundle() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    with_ca_envs_cleared(|| {
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(
            &ca,
            include_bytes!("../../../bifrost-tls/testdata/test-rsa-ca.crt"),
        )
        .unwrap();
        std::env::set_var(GITHUB_CA_BUNDLE_ENV, &ca);

        assert!(github_reqwest_client_builder().build().is_ok());
        assert!(github_blocking_reqwest_client_builder().build().is_ok());
    });
}

#[test]
fn outbound_builders_build_with_explicit_ca_bundle() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    with_ca_envs_cleared(|| {
        let dir = tempfile::tempdir().unwrap();
        let ca = dir.path().join("ca.pem");
        std::fs::write(
            &ca,
            include_bytes!("../../../bifrost-tls/testdata/test-rsa-ca.crt"),
        )
        .unwrap();
        std::env::set_var(BIFROST_CA_BUNDLE_ENV, &ca);

        assert!(outbound_reqwest_client_builder().build().is_ok());
        assert!(outbound_blocking_reqwest_client_builder().build().is_ok());
    });
}

#[test]
fn remote_relay_unsafe_ssl_env_parses_true_false_and_invalid_values() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    with_ca_envs_cleared(|| {
        for value in ["1", "true", "TRUE", "yes", "on"] {
            std::env::set_var(REMOTE_UNSAFE_SSL_ENV, value);
            assert!(
                remote_relay_unsafe_ssl_from_env(),
                "{value} should enable remote unsafe SSL"
            );
        }

        for value in ["", "0", "false", "FALSE", "no", "off", "maybe"] {
            std::env::set_var(REMOTE_UNSAFE_SSL_ENV, value);
            assert!(
                !remote_relay_unsafe_ssl_from_env(),
                "{value:?} should not enable remote unsafe SSL"
            );
        }
    });
}

#[test]
fn github_unsafe_ssl_env_accepts_github_and_upgrade_aliases() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    with_ca_envs_cleared(|| {
        for env_name in [
            GITHUB_UNSAFE_SSL_ENV,
            UPGRADE_UNSAFE_SSL_ENV,
            BIFROST_UNSAFE_SSL_ENV,
        ] {
            std::env::set_var(env_name, "true");
            assert!(
                github_unsafe_ssl_from_env(),
                "{env_name} should enable GitHub unsafe SSL"
            );
            std::env::set_var(env_name, "false");
            assert!(
                !github_unsafe_ssl_from_env(),
                "{env_name}=false should disable GitHub unsafe SSL"
            );
            std::env::remove_var(env_name);
        }
    });
}

#[test]
fn outbound_unsafe_ssl_env_accepts_global_alias() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    with_ca_envs_cleared(|| {
        std::env::set_var(BIFROST_UNSAFE_SSL_ENV, "true");
        assert!(outbound_unsafe_ssl_from_env());

        std::env::set_var(BIFROST_UNSAFE_SSL_ENV, "false");
        assert!(!outbound_unsafe_ssl_from_env());
    });
}

#[test]
fn proxied_builder_rejects_invalid_proxy_url() {
    let err = proxied_reqwest_client_builder("not a url", None).unwrap_err();
    assert!(err.contains("invalid proxy URL"));
}

#[test]
fn proxied_builder_ok_without_ca() {
    let builder = proxied_reqwest_client_builder("http://127.0.0.1:8080", None);
    assert!(builder.is_ok());
    // builds into a client
    assert!(builder.unwrap().build().is_ok());
}

#[test]
fn proxied_builder_with_ca_path_succeeds() {
    // Provide a CA path so the Some(path) branch runs; the loaded (empty)
    // bundle is accepted and the client still builds.
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("ca.pem");
    std::fs::write(&ca, b"# empty bundle\n").unwrap();
    let builder = proxied_reqwest_client_builder("http://127.0.0.1:8080", Some(&ca)).unwrap();
    assert!(builder.build().is_ok());
}

#[test]
fn relay_headers_preserve_utf8_without_accepting_line_breaks() {
    let headers = parse_remote_relay_headers("x-note=中文").unwrap();
    assert_eq!(headers["x-note"].as_bytes(), "中文".as_bytes());
    assert!(parse_remote_relay_headers("x-note=a\r\nb").is_err());
}

#[test]
fn parse_remote_relay_headers_accepts_ppe_headers() {
    let headers = parse_remote_relay_headers("x-tt-env=ppe_ticket_system, x-use-ppe=1").unwrap();

    assert_eq!(headers.get("x-tt-env").unwrap(), "ppe_ticket_system");
    assert_eq!(headers.get("x-use-ppe").unwrap(), "1");
}

#[test]
fn parse_remote_relay_headers_rejects_restricted_headers() {
    let err = parse_remote_relay_headers("Authorization=Bearer token").unwrap_err();

    assert!(err.contains(REMOTE_RELAY_HEADERS_ENV));
    assert!(err.contains("restricted"));
}

#[test]
fn apply_remote_relay_headers_adds_headers_to_request() {
    let headers = parse_remote_relay_headers("x-use-ppe=1").unwrap();
    let client = direct_reqwest_client_builder().build().unwrap();
    let request = apply_remote_relay_headers(client.get("http://example.test"), &headers)
        .build()
        .unwrap();

    assert_eq!(request.headers().get("x-use-ppe").unwrap(), "1");
}

#[test]
fn remote_relay_lazy_native_certs_skips_keychain_by_default_and_respects_env() {
    let _guard = proxy_env_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let _cache_guard = crate::native_cert_cache::native_cert_cache_test_lock()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    with_ca_envs_cleared(|| {
        crate::invalidate_native_certificate_cache();
        assert!(!should_eagerly_load_native_certs(
            REMOTE_RELAY_TRUST_PROFILE
        ));
        assert!(!remote_relay_uses_native_certs_eagerly());

        // Building the default remote relay client must NOT warm the native cert cache.
        let _ = remote_relay_reqwest_client_builder().build().unwrap();
        assert!(crate::native_cert_cache::cached_native_certificates_der().is_none());

        // Custom CA env triggers eager native cert loading.
        std::env::set_var("SSL_CERT_FILE", "/nonexistent/custom-ca.pem");
        assert!(should_eagerly_load_native_certs(REMOTE_RELAY_TRUST_PROFILE));
        assert!(remote_relay_uses_native_certs_eagerly());

        // Explicit BIFROST_USE_NATIVE_CERTS=0 overrides custom CA env for eager keychain scan.
        std::env::set_var(BIFROST_USE_NATIVE_CERTS_ENV, "0");
        assert!(!should_eagerly_load_native_certs(
            REMOTE_RELAY_TRUST_PROFILE
        ));

        // Invalid value falls back to custom CA env detection.
        std::env::set_var(BIFROST_USE_NATIVE_CERTS_ENV, "invalid");
        assert!(should_eagerly_load_native_certs(REMOTE_RELAY_TRUST_PROFILE));

        std::env::remove_var("SSL_CERT_FILE");
        std::env::set_var(BIFROST_USE_NATIVE_CERTS_ENV, "true");
        assert!(should_eagerly_load_native_certs(REMOTE_RELAY_TRUST_PROFILE));
        // Lazy builder respects BIFROST_USE_NATIVE_CERTS=true and warms the cache eagerly.
        let _ = remote_relay_reqwest_client_builder().build().unwrap();
        assert!(crate::native_cert_cache::cached_native_certificates_der().is_some());

        // Fallback builder explicitly loads native certs and warms the cache.
        let _ = remote_relay_reqwest_client_builder_with_native_certs()
            .build()
            .unwrap();
        let _ = remote_relay_sse_reqwest_client_builder_with_native_certs()
            .build()
            .unwrap();
        assert!(crate::native_cert_cache::cached_native_certificates_der().is_some());

        // Once warm, lazy builder reuses cached native certs without re-scanning.
        std::env::remove_var(BIFROST_USE_NATIVE_CERTS_ENV);
        assert!(remote_relay_uses_native_certs_eagerly());
        let _ = remote_relay_reqwest_client_builder().build().unwrap();
    });
}

#[test]
fn unknown_ca_tls_error_classifier_matches_cert_errors_only() {
    for msg in [
        "error sending request: invalid peer certificate: UnknownIssuer",
        "tls handshake failed: unknown issuer",
        "certificate verify failed: self-signed certificate",
        "ssl error: unknown ca",
        "x509: certificate signed by unknown_ca",
        "peer certificate is untrusted",
    ] {
        assert!(
            is_unknown_ca_error_message(msg),
            "expected unknown CA classification for: {msg}"
        );
    }

    for msg in [
        "connection refused",
        "operation timed out",
        "dns error: failed to lookup address information",
        "http2 error: stream reset",
    ] {
        assert!(
            !is_unknown_ca_error_message(msg),
            "did not expect unknown CA classification for: {msg}"
        );
    }

    let builder_err = direct_blocking_reqwest_client_builder()
        .build()
        .unwrap()
        .get("http://")
        .send()
        .unwrap_err();
    assert!(!is_unknown_ca_tls_error(&builder_err));
}

#[test]
fn direct_blocking_plaintext_client_handles_loopback_http_without_native_roots() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let body = r#"{"ok":true}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream
            .write_all(response.as_bytes())
            .expect("write response");
    });

    let client = direct_blocking_plaintext_reqwest_client_builder()
        .http1_only()
        .build()
        .expect("build plaintext client");
    let resp = client
        .get(format!("http://{addr}/health"))
        .send()
        .expect("send loopback request");
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.text().expect("body"), r#"{"ok":true}"#);
    server.join().expect("server thread");
}
