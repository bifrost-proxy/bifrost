#![cfg(any(target_os = "linux", target_os = "macos"))]

use std::sync::Arc;
use std::time::Duration;

use bifrost_admin::AdminState;
use bifrost_proxy::{AdminHttps, ProxyConfig, ProxyRuntime, ProxyServer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn proxy_runtime_from_admin(state: &Arc<AdminState>) -> Arc<ProxyRuntime> {
    Arc::new(ProxyRuntime {
        usage: Arc::clone(&state.usage),
        traffic_db_store: state.traffic_db_store.clone(),
        async_traffic_writer: state.async_traffic_writer.clone(),
        metrics_collector: Arc::clone(&state.metrics_collector),
        process_resolver_diagnostics: state.process_resolver_diagnostics_arc(),
        values_storage: state.values_storage.clone(),
        access_control: state.access_control.clone(),
        body_store: state.body_store.clone(),
        frame_store: state.frame_store.clone(),
        ws_payload_store: state.ws_payload_store.clone(),
        start_time: state.start_time,
        port: state.port_arc(),
        policies: Arc::clone(&state.policies),
        vpn_listeners: Arc::clone(&state.vpn_listeners),
        quic_metrics: Arc::clone(&state.quic_metrics),
        vpn: Arc::clone(&state.vpn),
        proxy_certificates: Arc::clone(&state.proxy_certificates),
        connection_monitor: Arc::clone(&state.connection_monitor),
        sse_hub: Arc::clone(&state.sse_hub),
        runtime_config: Arc::clone(&state.runtime_config),
        connection_registry: Arc::clone(&state.connection_registry),
        config_manager: state.config_manager.clone(),
        max_body_buffer_size: Arc::clone(&state.max_body_buffer_size),
        max_body_probe_size: Arc::clone(&state.max_body_probe_size),
        super_performance_mode: Arc::clone(&state.super_performance_mode),
        binary_traffic_performance_mode: Arc::clone(&state.binary_traffic_performance_mode),
        script_manager: state.script_manager.clone(),
        ip_tls_pending_manager: state.ip_tls_pending_manager.clone(),
        client_trust_tracker: state.client_trust_tracker.clone(),
        devtools_broker: Arc::clone(&state.devtools_broker),
        breakpoint_manager: Arc::clone(&state.breakpoint_manager),
        temporary_port_manager: state.temporary_port_manager_arc(),
        admin_handler: Some(state.as_request_handler()),
    })
}

#[tokio::test]
async fn admin_https_enforces_auth_db_and_secure_cookies() {
    bifrost_tls::init_crypto_provider();
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let mut params = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    params.is_ca = rcgen::IsCa::NoCa;
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = params.self_signed(&key).unwrap();
    std::fs::write(dir.join("leaf.crt"), cert.pem()).unwrap();
    std::fs::write(dir.join("leaf.key"), key.serialize_pem()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join("leaf.key"), std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }

    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = probe.local_addr().unwrap();
    drop(probe);

    const SETTINGS: [&str; 4] = [
        "BIFROST_ADMIN_HTTPS_LISTEN",
        "BIFROST_ADMIN_HTTPS_NAME",
        "BIFROST_ADMIN_HTTPS_CERT",
        "BIFROST_ADMIN_HTTPS_KEY",
    ];
    let settings = [
        addr.to_string(),
        "localhost".into(),
        dir.join("leaf.crt").display().to_string(),
        dir.join("leaf.key").display().to_string(),
    ];
    let read = |key: &str| {
        SETTINGS
            .iter()
            .position(|&k| k == key)
            .map(|i| settings[i].clone())
    };
    let listener = AdminHttps::bind(&read).await.unwrap().unwrap();
    let mut state = AdminState::new(addr.port());
    let auth = Arc::new(bifrost_admin::admin_auth_db::AuthDb::open(&dir.join("auth.db")).unwrap());
    state.auth_db = Some(auth.clone());
    let state = Arc::new(state);
    let server = ProxyServer::new(ProxyConfig::default())
        .with_admin_state_shared(proxy_runtime_from_admin(&state));
    let task = tokio::spawn(async move { listener.serve(&server).await });

    let mut roots = rustls::RootCertStore::empty();
    roots.add(cert.der().clone()).unwrap();
    let client = tokio_rustls::TlsConnector::from(Arc::new(
        bifrost_tls::client_config_builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ));
    let request = |method: &'static str, path: &'static str| {
        let client = client.clone();
        async move {
            let socket = TcpStream::connect(addr).await.unwrap();
            let mut tls = client
                .connect("localhost".try_into().unwrap(), socket)
                .await
                .unwrap();
            let payload = format!(
                "{method} /_bifrost/api/{path} HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
                addr.port()
            );
            tls.write_all(payload.as_bytes()).await.unwrap();
            let mut reply = String::new();
            tls.read_to_string(&mut reply).await.unwrap();
            reply
        }
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        auth.enable_remote_access(true).unwrap();
        assert!(request("GET", "auth/status")
            .await
            .starts_with("HTTP/1.1 403"));
        auth.set_password_hash("test-only-placeholder").unwrap();
        auth.enable_remote_access(false).unwrap();
        assert!(request("GET", "auth/status")
            .await
            .starts_with("HTTP/1.1 403"));
        auth.enable_remote_access(true).unwrap();
        assert!(request("GET", "auth/status")
            .await
            .contains("\"auth_required\":true"));
        assert!(request("GET", "config/performance")
            .await
            .starts_with("HTTP/1.1 401"));
        assert!(request("POST", "auth/logout")
            .await
            .contains("SameSite=Strict; Secure"));
        auth.set_remote_access_enabled(false).unwrap();
        assert!(request("GET", "auth/status")
            .await
            .starts_with("HTTP/1.1 403"));
    })
    .await
    .unwrap();
    task.abort();
    let _ = task.await;
    drop(auth);
}
