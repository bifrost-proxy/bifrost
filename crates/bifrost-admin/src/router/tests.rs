use super::*;

#[test]
fn resource_pressure_guard_targets_heavy_admin_surfaces_only() {
    for path in [
        "/api/traffic",
        "/api/traffic/query",
        "/api/traffic/statistics",
        "/api/traffic/batch",
        "/api/search",
        "/api/app-icon/Safari",
    ] {
        assert!(is_heavy_admin_request(path), "{path}");
    }
    for (method, path) in [
        (Method::GET, "/api/proxy/system/support"),
        (Method::GET, "/api/system/overview"),
        (Method::GET, "/api/traffic/record-id"),
        (Method::GET, "/api/metrics"),
        (Method::POST, "/api/replay/execute"),
        (Method::GET, "/api/replay/groups"),
        (Method::GET, "/api/scripts"),
        (Method::POST, "/api/scripts/test"),
        (Method::GET, "/api/asr/capabilities"),
        (Method::GET, "/api/asr/status"),
        (Method::GET, "/api/asr/init-stream"),
        (Method::GET, "/api/asr/moss/init-stream"),
        (Method::GET, "/api/asr/diarization/init-stream"),
        (Method::POST, "/api/asr/service/start"),
        (Method::POST, "/api/asr/offline-jobs"),
        (Method::POST, "/api/asr/transcribe-stream"),
        (Method::GET, "/api/asr/tasks"),
        (Method::GET, "/api/asr/tasks/task"),
        (Method::GET, "/api/asr/tasks/task/watch"),
        (Method::GET, "/api/asr/tasks/task/files/file/source"),
        (Method::GET, "/api/asr/tasks/task/daily-agent"),
        (Method::GET, "/api/asr/tasks/task/daily-agent/runs"),
        (Method::GET, "/api/asr/jobs"),
        (Method::GET, "/api/asr/models"),
        (Method::GET, "/api/asr/speaker-profiles"),
        (Method::POST, "/api/asr/tasks"),
        (Method::PATCH, "/api/asr/tasks/task"),
        (Method::DELETE, "/api/asr/tasks/task"),
        (Method::POST, "/api/asr/tasks/task/pause"),
        (Method::POST, "/api/asr/tasks/task/cleanup-source-audio"),
        (Method::POST, "/api/asr/tasks/task/files/file/labels"),
        (Method::POST, "/api/asr/tasks/task/run"),
        (Method::POST, "/api/asr/tasks/task/resume"),
        (Method::POST, "/api/asr/tasks/task/retry-failed-chunks"),
        (Method::POST, "/api/asr/tasks/task/retry-failed-files"),
        (Method::POST, "/api/asr/tasks/task/compress-source-audio"),
        (Method::POST, "/api/asr/service/stop"),
        (Method::POST, "/api/asr/speaker-profiles"),
        (Method::POST, "/api/asr/speaker-profiles/assisted-sessions"),
        (
            Method::POST,
            "/api/asr/speaker-profiles/enrollment-sessions",
        ),
        (Method::GET, "/api/speech/pipelines/status"),
        (Method::GET, "/api/speech/pipelines"),
        (Method::GET, "/api/speech/resources"),
        (Method::GET, "/api/speech/decision"),
        (Method::GET, "/api/voice/sources"),
        (Method::GET, "/api/voice/status"),
        (Method::GET, "/api/voice/vocabulary"),
        (Method::PUT, "/api/voice/vocabulary"),
        (Method::GET, "/api/voice/listen-ws"),
        (Method::POST, "/api/voice/sessions"),
        (Method::POST, "/api/voice/wake/kws/init"),
        (Method::POST, "/api/voice/wake/listener/start"),
        (Method::GET, "/api/voice/wake/status"),
        (Method::GET, "/api/voice/wake/kws/status"),
        (Method::GET, "/api/voice/wake/profiles"),
        (Method::POST, "/api/voice/wake/profiles"),
        (Method::GET, "/api/voice/wake/bindings"),
        (Method::POST, "/api/voice/wake/bindings"),
        (Method::POST, "/api/voice/wake/trigger"),
        (Method::POST, "/api/voice/wake/listener/progress"),
        (Method::POST, "/api/voice/wake/listener/stop"),
        (Method::GET, "/api/voice/wake/events"),
        (Method::PUT, "/api/scripts/request/example"),
        (Method::DELETE, "/api/scripts/request/example"),
        (Method::POST, "/api/scripts/rename/request/example"),
        (Method::GET, "/api/im-gateway/providers"),
        (Method::PATCH, "/api/im-gateway/chat/config"),
        (
            Method::GET,
            "/api/im-gateway/chat/config/channels/feishu-main",
        ),
        (Method::POST, "/api/im-gateway/schedules"),
        (Method::GET, "/api/remote-invoke/status"),
        (Method::POST, "/api/remote-invoke/discovery/enter"),
        (Method::GET, "/api/worker-jobs"),
        (Method::POST, "/api/im-gateway/messages/send"),
        (Method::POST, "/api/im-gateway/messages/upload"),
        (Method::POST, "/api/im-gateway/chat/stream"),
        (Method::POST, "/api/im-gateway/schedules/schedule/run"),
    ] {
        assert!(!is_heavy_admin_request(path), "{method} {path}");
    }
}

#[tokio::test]
async fn critical_pressure_rejects_heavy_admin_route_but_preserves_replay() {
    const MARKER: &str = "BIFROST_ROUTER_PRESSURE_CHILD";
    if std::env::var_os(MARKER).is_none() {
        let status = std::process::Command::new(
            std::env::current_exe().expect("current test executable"),
        )
        .arg("--exact")
        .arg("router::tests::critical_pressure_rejects_heavy_admin_route_but_preserves_replay")
        .arg("--nocapture")
        .env(MARKER, "1")
        .status()
        .expect("run isolated pressure test");
        assert!(status.success());
        return;
    }

    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::net::TcpListener;

    bifrost_core::publish_resource_pressure(bifrost_core::ResourcePressureLevel::Critical);
    let harness = TestAdminState::builder().build();
    let state = harness.state();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind router test listener");
    let addr = listener.local_addr().expect("router test listener addr");
    let server = tokio::spawn(async move {
        loop {
            let (stream, peer_addr) = listener.accept().await.expect("accept router request");
            let io = TokioIo::new(stream);
            let state = state.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| {
                    let state = state.clone();
                    async move {
                        Ok::<_, hyper::Error>(
                            AdminRouter::handle(req, state, None, Some(peer_addr)).await,
                        )
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, service).await;
            });
        }
    });

    let response = reqwest::get(format!(
        "http://{addr}{ADMIN_PATH_PREFIX}/api/traffic/query"
    ))
    .await
    .expect("request heavy admin route");
    assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    drop(response);

    let replay_response = reqwest::get(format!(
        "http://{addr}{ADMIN_PATH_PREFIX}/api/replay/groups"
    ))
    .await
    .expect("request interactive replay route");
    assert_eq!(replay_response.status(), reqwest::StatusCode::OK);
    drop(replay_response);

    let worker_jobs_response =
        reqwest::get(format!("http://{addr}{ADMIN_PATH_PREFIX}/api/worker-jobs"))
            .await
            .expect("request worker job list");
    assert_eq!(worker_jobs_response.status(), reqwest::StatusCode::OK);
    drop(worker_jobs_response);

    let previous_scheduler_state =
        crate::handlers::asr_jobs::set_scheduler_started_for_test(false).await;
    for path in [
        "/api/asr/capabilities",
        "/api/asr/status",
        "/api/asr/moss/status",
        "/api/asr/diarization/status",
        "/api/asr/tasks",
        "/api/asr/external-volumes",
        "/api/asr/speaker-profiles",
        "/api/speech/pipelines/status",
        "/api/voice/wake/status",
        "/api/voice/wake/profiles",
        "/api/voice/wake/bindings",
        "/api/voice/wake/events",
    ] {
        let response = reqwest::get(format!("http://{addr}{ADMIN_PATH_PREFIX}{path}"))
            .await
            .expect("request lightweight AI control-plane route");
        assert_eq!(response.status(), reqwest::StatusCode::OK, "{path}");
    }
    let scheduler_started = crate::handlers::asr_jobs::set_scheduler_started_for_test(false).await;
    assert!(
        scheduler_started,
        "Parent pressure must not prevent the ASR scheduler from starting"
    );
    crate::handlers::asr_jobs::set_scheduler_started_for_test(previous_scheduler_state).await;

    server.abort();
    let _ = server.await;
}
use crate::admin_auth_db::AuthDb;
use crate::state::AdminState;
use crate::test_support::TestAdminState;

fn new_state_remote_enabled() -> (SharedAdminState, tempfile::TempDir) {
    let (state, tmp) = new_state_remote_disabled();
    state
        .auth_db
        .as_ref()
        .unwrap()
        .set_remote_access_enabled(true)
        .expect("enable remote access");
    (state, tmp)
}

fn new_state_remote_disabled() -> (SharedAdminState, tempfile::TempDir) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let auth_db_path = tmp.path().join("auth.db");
    let auth_db = AuthDb::open(&auth_db_path).expect("auth db");
    let rules_storage =
        bifrost_storage::RulesStorage::with_dir(tmp.path().join("rules")).expect("rules db");

    let state = AdminState::new_for_test(19998, rules_storage).with_auth_db(auth_db);
    let state = std::sync::Arc::new(state);
    (state, tmp)
}

fn remote_peer() -> Option<SocketAddr> {
    Some("192.168.1.100:12345".parse().unwrap())
}

fn loopback_peer() -> Option<SocketAddr> {
    Some("127.0.0.1:12345".parse().unwrap())
}

#[test]
fn test_share_env_exit_page_suppresses_cors() {
    assert!(!should_apply_cors("/share-env/exit"));
    assert!(should_apply_cors("/api/rules/share-env/exit"));
    assert!(should_apply_cors("/api/rules/share-env/status"));
    assert!(should_apply_cors("/"));
}

#[test]
fn test_share_env_exit_api_allows_business_origin_cors() {
    let mut resp = Response::builder()
        .status(200)
        .body(crate::handlers::empty_body())
        .unwrap();
    apply_share_env_exit_cors(&mut resp, Some("https://www.coze.cn"));

    assert_eq!(
        resp.headers()
            .get("Access-Control-Allow-Origin")
            .and_then(|value| value.to_str().ok()),
        Some("https://www.coze.cn")
    );
    assert_eq!(
        resp.headers()
            .get("Access-Control-Allow-Methods")
            .and_then(|value| value.to_str().ok()),
        Some("POST, OPTIONS")
    );
    assert_eq!(
        resp.headers()
            .get("Access-Control-Allow-Headers")
            .and_then(|value| value.to_str().ok()),
        Some("Content-Type")
    );
}

#[test]
fn test_admin_page_frame_protection_applies_to_html() {
    let mut resp = Response::builder()
        .status(200)
        .header("Content-Type", "text/html; charset=utf-8")
        .body(crate::handlers::empty_body())
        .unwrap();

    apply_admin_page_frame_protection(&mut resp);

    assert_eq!(
        resp.headers()
            .get("X-Frame-Options")
            .and_then(|value| value.to_str().ok()),
        Some("DENY")
    );
    assert_eq!(
        resp.headers()
            .get("Content-Security-Policy")
            .and_then(|value| value.to_str().ok()),
        Some("frame-ancestors 'none'")
    );
}

#[test]
fn test_admin_page_frame_protection_preserves_existing_csp() {
    let mut resp = Response::builder()
        .status(200)
        .header("Content-Type", "text/html")
        .header("Content-Security-Policy", "default-src 'none'")
        .body(crate::handlers::empty_body())
        .unwrap();

    apply_admin_page_frame_protection(&mut resp);

    let csp = resp
        .headers()
        .get("Content-Security-Policy")
        .and_then(|value| value.to_str().ok())
        .expect("csp");
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("frame-ancestors 'none'"));
}

#[test]
fn test_admin_page_frame_protection_skips_non_html() {
    let mut resp = Response::builder()
        .status(200)
        .header("Content-Type", "application/json")
        .body(crate::handlers::empty_body())
        .unwrap();

    apply_admin_page_frame_protection(&mut resp);

    assert!(resp.headers().get("X-Frame-Options").is_none());
    assert!(resp.headers().get("Content-Security-Policy").is_none());
}

#[test]
fn asr_scheduler_activation_requires_asr_task_workflow() {
    for path in [
        "/api/system/overview",
        "/api/proxy/address",
        "/api/asr/capabilities",
        "/api/asr/status",
        "/api/asr/moss/status",
        "/api/asr/init-stream",
        "/api/asr/service/start",
        "/api/asr/tasksmith",
        "/api/asr/diarization-preview",
        "/api/asr/speaker-profiles-backup",
    ] {
        assert!(
            !should_activate_asr_scheduler(path),
            "read-only or unrelated path must not activate ASR tasks: {path}"
        );
    }

    for path in [
        "/api/asr/tasks",
        "/api/asr/tasks/task-1",
        "/api/asr/tasks/-/watch",
        "/api/asr/external-volumes",
        "/api/asr/diarization/status",
        "/api/asr/speaker-profiles",
    ] {
        assert!(
            should_activate_asr_scheduler(path),
            "ASR task workflow should activate its scheduler: {path}"
        );
    }
}

#[tokio::test]
async fn authenticated_asr_task_route_reaches_lazy_scheduler_activation() {
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::net::TcpListener;

    let harness = TestAdminState::builder().build();
    let state = harness.state();
    let previous = crate::handlers::asr_jobs::set_scheduler_started_for_test(true).await;
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind router test listener");
    let addr = listener.local_addr().expect("router test listener addr");

    let server = tokio::spawn(async move {
        let (stream, peer_addr) = listener.accept().await.expect("accept router request");
        let io = TokioIo::new(stream);
        let service = service_fn(move |req: Request<Incoming>| {
            let state = state.clone();
            async move {
                Ok::<_, hyper::Error>(AdminRouter::handle(req, state, None, Some(peer_addr)).await)
            }
        });
        http1::Builder::new()
            .serve_connection(io, service)
            .await
            .expect("serve router request");
    });

    let response = reqwest::get(format!(
        "http://{addr}{ADMIN_PATH_PREFIX}/api/asr/tasks/missing-task"
    ))
    .await
    .expect("request ASR task route");
    assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);

    server.abort();
    crate::handlers::asr_jobs::set_scheduler_started_for_test(previous).await;
}

#[test]
fn test_check_api_auth_requires_token_when_remote_enabled_for_remote_peer() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/api/system/status")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/system/status", remote_peer())
        .expect("should reject remote without token");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn test_check_api_auth_skips_for_loopback_when_remote_enabled() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/api/system/status")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/system/status", loopback_peer());
    assert!(resp.is_none(), "loopback should skip auth");
}

#[test]
fn test_check_api_auth_skips_auth_endpoints() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/api/auth/status")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/auth/status", remote_peer());
    assert!(resp.is_none(), "auth/status should be public");

    let req = Request::builder()
        .uri("/_bifrost/api/auth/login")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/auth/login", remote_peer());
    assert!(resp.is_none(), "auth/login should be public");

    let req = Request::builder()
        .uri("/_bifrost/api/auth/logout")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/auth/logout", remote_peer());
    assert!(resp.is_none(), "auth/logout should be public");
}

#[test]
fn test_check_api_auth_rejects_remote_passwd_without_token() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/api/auth/passwd")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/auth/passwd", remote_peer())
        .expect("should reject remote passwd without token");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn test_check_api_auth_rejects_remote_remote_toggle_without_token() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/api/auth/remote")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/auth/remote", remote_peer())
        .expect("should reject remote toggle without token");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn test_check_api_auth_rejects_remote_share_env_exit_without_token() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/share-env/exit")
        .body(())
        .unwrap();
    let resp =
        AdminRouter::check_api_auth(&req, &state, "/api/rules/share-env/exit", remote_peer())
            .expect("remote share env exit confirmation should require token");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn test_check_api_auth_rejects_remote_revoke_all_without_token() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/api/auth/revoke-all")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/auth/revoke-all", remote_peer())
        .expect("should reject remote revoke-all without token");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn test_check_api_auth_allows_loopback_passwd() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/api/auth/passwd")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/auth/passwd", loopback_peer());
    assert!(resp.is_none(), "loopback should access passwd freely");
}

#[test]
fn test_check_api_auth_allows_loopback_remote_toggle() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/api/auth/remote")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/auth/remote", loopback_peer());
    assert!(
        resp.is_none(),
        "loopback should access remote toggle freely"
    );
}

#[tokio::test]
async fn admin_https_only_requires_the_selected_transport_at_dispatch() {
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Exercise the same router with the two transport entry points. The
    // network E2E separately checks that peer addresses come from TCP.
    let (state, _tmp) = new_state_remote_enabled();
    let db = state.auth_db.as_ref().unwrap();
    db.set_password_hash("test-only-placeholder").unwrap();
    let status = |peer: SocketAddr, https: bool| {
        let state = state.clone();
        async move {
            let (mut client, server) = tokio::io::duplex(8192);
            let service = service_fn(move |req| {
                let state = state.clone();
                async move {
                    let response = if https {
                        AdminRouter::handle_https(req, state, None, peer).await
                    } else {
                        AdminRouter::handle(req, state, None, Some(peer)).await
                    };
                    Ok::<_, hyper::Error>(response)
                }
            });
            let request = async {
                client.write_all(b"GET /_bifrost/api/auth/status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n").await.unwrap();
                let mut reply = String::new();
                client.read_to_string(&mut reply).await.unwrap();
                reply
            };
            let (served, reply) = tokio::join!(
                http1::Builder::new().serve_connection(TokioIo::new(server), service),
                request
            );
            served.unwrap();
            reply
        }
    };
    let remote = remote_peer().unwrap();
    assert!(status(remote, false).await.starts_with("HTTP/1.1 200"));
    assert!(status(remote, true).await.starts_with("HTTP/1.1 403"));
    db.enable_remote_access(true).unwrap();
    assert!(status(remote, false).await.starts_with("HTTP/1.1 403"));
    assert!(status(remote, true)
        .await
        .contains("\"auth_required\":true"));
    let local = loopback_peer().unwrap();
    assert!(status(local, false)
        .await
        .contains("\"auth_required\":false"));
    assert!(status(local, true).await.contains("\"auth_required\":true"));
}

#[test]
fn admin_https_transport_retains_remote_policy_for_every_peer() {
    let local = "127.0.0.1:4111".parse().unwrap();
    let remote = "192.0.2.5:5222".parse().unwrap();
    let mut req = Request::builder()
        .uri("/_bifrost/api/auth/status")
        .body(())
        .unwrap();
    assert!(is_local_admin(&req, Some(local)));
    assert!(!is_local_admin(&req, Some(remote)));
    assert!(!is_local_admin(&req, None));
    req.extensions_mut().insert(AdminHttps);
    assert!(!is_local_admin(&req, Some(local)));
    assert!(!is_local_admin(&req, Some(remote)));
}

#[test]
fn test_check_api_auth_rejects_when_peer_addr_none() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/api/system/status")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/system/status", None)
        .expect("None peer_addr should default to non-local and require token");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn test_check_api_auth_rejects_none_peer_when_remote_disabled() {
    let (state, _tmp) = new_state_remote_disabled();
    let req = Request::builder()
        .uri("/_bifrost/api/system/status")
        .header(hyper::header::HOST, "bifrost.local")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/system/status", None)
        .expect("None peer_addr should not get local bypass when remote is disabled");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn test_check_api_auth_allows_internal_devtools_bridge_with_none_peer() {
    let (state, _tmp) = new_state_remote_disabled();
    let req = Request::builder()
        .uri("/_bifrost/api/devtools/bridge/pg_123/ws")
        .header(hyper::header::HOST, "bifrost.local")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/devtools/bridge/pg_123/ws", None);
    assert!(
        resp.is_none(),
        "internal DevTools bridge uses its own page token"
    );
}

#[test]
fn test_check_api_auth_allows_loopback_when_remote_disabled() {
    let (state, _tmp) = new_state_remote_disabled();
    let req = Request::builder()
        .uri("/_bifrost/api/system/status")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/system/status", loopback_peer());
    assert!(resp.is_none(), "local loopback UI remains available");
}

#[test]
fn test_check_api_auth_accepts_query_token_for_browser_websocket() {
    let (state, _tmp) = new_state_remote_enabled();
    let (token, _) = crate::admin_auth::issue_admin_jwt(&state, "admin").expect("issue jwt");
    let req = Request::builder()
        .uri(format!("/_bifrost/api/asr/transcribe-ws?token={token}"))
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/asr/transcribe-ws", remote_peer());
    assert!(
        resp.is_none(),
        "browser WebSocket should authenticate with query token"
    );
}

#[test]
fn test_check_api_auth_rejects_query_token_for_regular_api() {
    let (state, _tmp) = new_state_remote_enabled();
    let (token, _) = crate::admin_auth::issue_admin_jwt(&state, "admin").expect("issue jwt");
    let req = Request::builder()
        .uri(format!("/_bifrost/api/asr/status?token={token}"))
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/asr/status", remote_peer())
        .expect("regular API should still require Authorization header");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn test_check_api_auth_accepts_session_cookie_for_all_browser_connection_types() {
    let (state, _tmp) = new_state_remote_enabled();
    let (token, _) = crate::admin_auth::issue_admin_jwt(&state, "admin").expect("issue jwt");

    // Keep this list aligned with every native EventSource/WebSocket entry
    // in web/src. Those APIs cannot attach an Authorization header. A
    // regular REST path is included to prove the fallback is router-wide.
    for path in [
        "/api/system/status",
        "/api/push",
        "/api/whitelist/pending/stream",
        "/api/config/ip-tls/pending/stream",
        "/api/traffic/record-id/frames/stream",
        "/api/traffic/record-id/sse/stream",
        "/api/devtools/sessions/session-id/ws",
        "/api/replay/execute/ws",
        "/api/asr/transcribe-ws",
        "/api/voice/listen-ws",
    ] {
        let req = Request::builder()
            .uri(format!("/_bifrost{path}"))
            .header(
                hyper::header::COOKIE,
                format!("theme=dark; bifrost_admin_session={token}"),
            )
            .body(())
            .unwrap();
        let resp = AdminRouter::check_api_auth(&req, &state, path, remote_peer());
        assert!(
            resp.is_none(),
            "session cookie should authorize browser connection path {path}"
        );
    }
}

#[test]
fn test_check_api_auth_rejects_invalid_session_cookie_for_remote_stream() {
    let (state, _tmp) = new_state_remote_enabled();
    let req = Request::builder()
        .uri("/_bifrost/api/push")
        .header(hyper::header::COOKIE, "bifrost_admin_session=invalid-token")
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/push", remote_peer())
        .expect("invalid session cookie should be rejected");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn test_check_api_auth_rejects_revoked_session_cookie() {
    let (state, _tmp) = new_state_remote_enabled();
    let (token, _) = crate::admin_auth::issue_admin_jwt(&state, "admin").expect("issue jwt");
    crate::admin_auth::revoke_all_admin_sessions(&state).expect("revoke sessions");
    let req = Request::builder()
        .uri("/_bifrost/api/push")
        .header(
            hyper::header::COOKIE,
            format!("bifrost_admin_session={token}"),
        )
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/push", remote_peer())
        .expect("revoked session cookie should be rejected");
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[test]
fn test_check_api_auth_accepts_valid_cookie_when_bearer_is_stale() {
    let (state, _tmp) = new_state_remote_enabled();
    let (token, _) = crate::admin_auth::issue_admin_jwt(&state, "admin").expect("issue jwt");
    let req = Request::builder()
        .uri("/_bifrost/api/system/status")
        .header(hyper::header::AUTHORIZATION, "Bearer stale-token")
        .header(
            hyper::header::COOKIE,
            format!("bifrost_admin_session={token}"),
        )
        .body(())
        .unwrap();
    let resp = AdminRouter::check_api_auth(&req, &state, "/api/system/status", remote_peer());
    assert!(
        resp.is_none(),
        "authentication methods are alternatives, so a valid cookie must win"
    );
}

#[test]
fn test_browser_write_guard_rejects_cross_site_fetch() {
    let harness = crate::test_support::TestAdminState::builder()
        .port(9900)
        .build();
    let state = harness.state();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/_bifrost/api/rules")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .header("Origin", "http://evil.example")
        .header("Sec-Fetch-Site", "cross-site")
        .body(())
        .unwrap();

    let resp = AdminRouter::check_browser_write_guard(&req, &state, "/api/rules")
        .expect("cross-site browser write should be rejected");
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[test]
fn test_browser_write_guard_allows_share_env_exit_cross_site_bridge() {
    let harness = crate::test_support::TestAdminState::builder()
        .port(9900)
        .build();
    let state = harness.state();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/_bifrost/api/rules/share-env/exit")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .header("Origin", "https://www.coze.cn")
        .header("Sec-Fetch-Site", "cross-site")
        .body(())
        .unwrap();

    assert!(
        AdminRouter::check_browser_write_guard(&req, &state, "/api/rules/share-env/exit").is_none()
    );
}

#[test]
fn test_browser_write_guard_requires_csrf_for_local_origin() {
    let harness = crate::test_support::TestAdminState::builder()
        .port(9900)
        .build();
    let state = harness.state();
    let req = Request::builder()
        .method(Method::PUT)
        .uri("/_bifrost/api/rules/demo/enable")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .header("Origin", "http://127.0.0.1:9900")
        .header("Sec-Fetch-Site", "same-origin")
        .body(())
        .unwrap();

    let resp = AdminRouter::check_browser_write_guard(&req, &state, "/api/rules/demo/enable")
        .expect("local browser write without CSRF should be rejected");
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[test]
fn test_browser_write_guard_accepts_local_origin_with_csrf() {
    let harness = crate::test_support::TestAdminState::builder()
        .port(9900)
        .build();
    let state = harness.state();
    let req = Request::builder()
        .method(Method::PUT)
        .uri("/_bifrost/api/rules/demo/enable")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .header("Origin", "http://127.0.0.1:9900")
        .header("Sec-Fetch-Site", "same-origin")
        .header("X-Bifrost-CSRF", state.csrf_token())
        .body(())
        .unwrap();

    assert!(
        AdminRouter::check_browser_write_guard(&req, &state, "/api/rules/demo/enable").is_none()
    );
}

#[test]
fn test_browser_write_guard_accepts_trusted_desktop_origin_when_sec_fetch_is_cross_site() {
    let harness = crate::test_support::TestAdminState::builder()
        .port(9900)
        .build();
    let state = harness.state();
    let req = Request::builder()
        .method(Method::PUT)
        .uri("/_bifrost/api/rules/demo")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .header("Origin", "tauri://localhost")
        .header("Sec-Fetch-Site", "cross-site")
        .header("X-Bifrost-CSRF", state.csrf_token())
        .body(())
        .unwrap();

    assert!(AdminRouter::check_browser_write_guard(&req, &state, "/api/rules/demo").is_none());
}

#[test]
fn test_browser_write_guard_still_requires_csrf_for_trusted_cross_site_desktop_origin() {
    let harness = crate::test_support::TestAdminState::builder()
        .port(9900)
        .build();
    let state = harness.state();
    let req = Request::builder()
        .method(Method::PUT)
        .uri("/_bifrost/api/rules/demo")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .header("Origin", "tauri://localhost")
        .header("Sec-Fetch-Site", "cross-site")
        .body(())
        .unwrap();

    let resp = AdminRouter::check_browser_write_guard(&req, &state, "/api/rules/demo")
        .expect("trusted desktop-origin writes still require CSRF");
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[test]
fn test_browser_write_guard_allows_cli_without_browser_context() {
    let harness = crate::test_support::TestAdminState::builder()
        .port(9900)
        .build();
    let state = harness.state();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/_bifrost/api/rules")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .body(())
        .unwrap();

    assert!(AdminRouter::check_browser_write_guard(&req, &state, "/api/rules").is_none());
}

#[test]
fn test_origin_matches_host_for_remote_admin_origin() {
    assert!(crate::cors::origin_matches_host(
        "http://192.168.1.25:9900",
        "192.168.1.25:9900"
    ));
    assert!(!crate::cors::origin_matches_host(
        "http://evil.example",
        "192.168.1.25:9900"
    ));
}

#[test]
fn test_local_devices_cors_allows_desktop_origin_and_blocks_untrusted_origin() {
    let loopback: SocketAddr = "127.0.0.1:50000".parse().unwrap();
    let remote: SocketAddr = "192.168.1.50:50000".parse().unwrap();

    let req_tauri = Request::builder()
        .method(Method::OPTIONS)
        .uri("/_bifrost/api/policy/devices")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .header("Origin", "tauri://localhost")
        .body(())
        .unwrap();
    let mut resp = cors_preflight();
    apply_local_devices_cors(
        &mut resp,
        &req_tauri,
        Some("tauri://localhost"),
        Some(loopback),
    );
    assert_eq!(
        resp.headers()
            .get("Access-Control-Allow-Origin")
            .and_then(|v| v.to_str().ok()),
        Some("tauri://localhost")
    );

    let mut resp_remote = cors_preflight();
    apply_local_devices_cors(
        &mut resp_remote,
        &req_tauri,
        Some("tauri://localhost"),
        Some(remote),
    );
    assert!(resp_remote
        .headers()
        .get("Access-Control-Allow-Origin")
        .is_none());

    let req_evil = Request::builder()
        .method(Method::GET)
        .uri("/_bifrost/api/policy/devices")
        .header(hyper::header::HOST, "127.0.0.1:9900")
        .header("Origin", "https://evil.example")
        .body(())
        .unwrap();
    let mut resp_evil = cors_preflight();
    apply_local_devices_cors(
        &mut resp_evil,
        &req_evil,
        Some("https://evil.example"),
        Some(loopback),
    );
    assert!(resp_evil
        .headers()
        .get("Access-Control-Allow-Origin")
        .is_none());
}

#[tokio::test]
async fn test_policy_devices_http_route_supports_desktop_origin_cors() {
    use crate::test_support::TestAdminState;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::net::TcpListener;

    let harness = TestAdminState::builder().build();
    let state = harness.state();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((stream, peer_addr)) = listener.accept().await else {
                break;
            };
            let io = TokioIo::new(stream);
            let state = state.clone();
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| {
                    let state = state.clone();
                    async move {
                        Ok::<_, hyper::Error>(
                            AdminRouter::handle(req, state, None, Some(peer_addr)).await,
                        )
                    }
                });
                let _ = http1::Builder::new().serve_connection(io, service).await;
            });
        }
    });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://{addr}{ADMIN_PATH_PREFIX}/api/policy/devices");

    let preflight = client
        .request(reqwest::Method::OPTIONS, &url)
        .header("Origin", "tauri://localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(
        preflight
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("tauri://localhost")
    );

    let get_resp = client
        .get(&url)
        .header("Origin", "tauri://localhost")
        .send()
        .await
        .unwrap();
    assert_eq!(get_resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        get_resp
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some("tauri://localhost")
    );
    let payload: serde_json::Value = get_resp.json().await.unwrap();
    assert_eq!(payload["listeners"], serde_json::json!([]));
    assert_eq!(payload["rows"], serde_json::json!([]));

    let evil_resp = client
        .get(&url)
        .header("Origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(evil_resp.status(), reqwest::StatusCode::FORBIDDEN);
    assert!(evil_resp
        .headers()
        .get("access-control-allow-origin")
        .is_none());

    server.abort();
}

#[tokio::test]
async fn test_policy_devices_allows_authenticated_remote_and_https_admin_only() {
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (state, _tmp) = new_state_remote_enabled();
    let db = state.auth_db.clone().unwrap();
    db.set_password_hash("dummy-hash").unwrap();
    let (token, _) = crate::admin_auth::issue_admin_jwt(&state, "admin").expect("issue jwt");
    let csrf = state.csrf_token().to_string();
    let remote = remote_peer().unwrap();

    let send = |raw_request: String, peer: SocketAddr, https: bool| {
        let state = state.clone();
        async move {
            let (mut client, server) = tokio::io::duplex(16384);
            let service = service_fn(move |req: Request<Incoming>| {
                let state = state.clone();
                async move {
                    let response = if https {
                        AdminRouter::handle_https(req, state, None, peer).await
                    } else {
                        AdminRouter::handle(req, state, None, Some(peer)).await
                    };
                    Ok::<_, hyper::Error>(response)
                }
            });
            let request = async {
                client.write_all(raw_request.as_bytes()).await.unwrap();
                let mut reply = String::new();
                client.read_to_string(&mut reply).await.unwrap();
                reply
            };
            let (served, reply) = tokio::join!(
                http1::Builder::new().serve_connection(TokioIo::new(server), service),
                request
            );
            served.unwrap();
            reply
        }
    };

    // Unauthenticated remote request must still be rejected with 401.
    let unauth = send(
        "GET /_bifrost/api/policy/devices HTTP/1.1\r\nHost: 43.160.209.254\r\nConnection: close\r\n\r\n"
            .to_string(),
        remote,
        false,
    )
    .await;
    assert!(unauth.starts_with("HTTP/1.1 401"), "{unauth}");

    // Authenticated remote WebUI GET with matching Origin succeeds with no-store.
    let authed_get = send(
        format!(
            "GET /_bifrost/api/policy/devices HTTP/1.1\r\nHost: 43.160.209.254\r\nOrigin: https://43.160.209.254\r\nSec-Fetch-Site: same-origin\r\nCookie: bifrost_admin_session={token}\r\nConnection: close\r\n\r\n"
        ),
        remote,
        false,
    )
    .await;
    assert!(authed_get.starts_with("HTTP/1.1 200"), "{authed_get}");
    assert!(
        authed_get
            .to_ascii_lowercase()
            .contains("cache-control: no-store"),
        "{authed_get}"
    );
    assert!(
        !authed_get
            .to_ascii_lowercase()
            .contains("access-control-allow-origin"),
        "{authed_get}"
    );

    // Authenticated remote CLI GET without Origin succeeds with Bearer token.
    let authed_cli = send(
        format!(
            "GET /_bifrost/api/policy/devices HTTP/1.1\r\nHost: 43.160.209.254:443\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ),
        remote,
        false,
    )
    .await;
    assert!(authed_cli.starts_with("HTTP/1.1 200"), "{authed_cli}");

    // Authenticated remote GET with cross-origin or cross-site headers is rejected with 403.
    let evil_origin = send(
        format!(
            "GET /_bifrost/api/policy/devices HTTP/1.1\r\nHost: 43.160.209.254\r\nOrigin: https://evil.example\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ),
        remote,
        false,
    )
    .await;
    assert!(evil_origin.starts_with("HTTP/1.1 403"), "{evil_origin}");

    let cross_site = send(
        format!(
            "GET /_bifrost/api/policy/devices HTTP/1.1\r\nHost: 43.160.209.254\r\nSec-Fetch-Site: cross-site\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ),
        remote,
        false,
    )
    .await;
    assert!(cross_site.starts_with("HTTP/1.1 403"), "{cross_site}");

    // Authenticated remote browser POST requires JSON content-type and CSRF.
    let bad_ct = send(
        format!(
            "POST /_bifrost/api/policy/devices HTTP/1.1\r\nHost: 43.160.209.254\r\nOrigin: https://43.160.209.254\r\nSec-Fetch-Site: same-origin\r\nX-Bifrost-CSRF: {csrf}\r\nAuthorization: Bearer {token}\r\nContent-Type: text/plain\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
        ),
        remote,
        false,
    )
    .await;
    assert!(bad_ct.starts_with("HTTP/1.1 403"), "{bad_ct}");

    // The private policy management route uses the same restricted auth/origin
    // boundary; it must never regain generic wildcard CORS.
    for (auth, origin, expected) in [
        ("", "", "HTTP/1.1 401"),
        ("bearer", "https://43.160.209.254", "HTTP/1.1 200"),
        ("bearer", "https://evil.example", "HTTP/1.1 403"),
    ] {
        let auth = if auth.is_empty() {
            String::new()
        } else {
            format!("Authorization: Bearer {token}\r\n")
        };
        let origin = if origin.is_empty() {
            String::new()
        } else {
            format!("Origin: {origin}\r\n")
        };
        let response = send(format!("GET /_bifrost/api/policy/private-network HTTP/1.1\r\nHost: 43.160.209.254\r\n{auth}{origin}Connection: close\r\n\r\n"), remote, false).await;
        assert!(response.starts_with(expected), "{response}");
        assert!(!response
            .to_ascii_lowercase()
            .contains("access-control-allow-origin"));
    }

    // Dedicated AdminHttps transport in HttpsOnly mode also supports /api/policy/devices.
    db.enable_remote_access(true).unwrap();
    let https_get = send(
        format!(
            "GET /_bifrost/api/policy/devices HTTP/1.1\r\nHost: admin.example.net:9443\r\nOrigin: https://admin.example.net:9443\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n"
        ),
        loopback_peer().unwrap(),
        true,
    )
    .await;
    assert!(https_get.starts_with("HTTP/1.1 200"), "{https_get}");

    let post_body = r#"{"action":"delete","revision":0,"id":"missing"}"#;
    let https_post = send(
        format!(
            "POST /_bifrost/api/policy/devices HTTP/1.1\r\nHost: admin.example.net:9443\r\nOrigin: https://admin.example.net:9443\r\nSec-Fetch-Site: same-origin\r\nX-Bifrost-CSRF: {csrf}\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{post_body}",
            post_body.len()
        ),
        remote,
        true,
    )
    .await;
    assert!(https_post.starts_with("HTTP/1.1 400"), "{https_post}");
    assert!(
        https_post.contains("Unknown device"),
        "expected devices handler to execute after auth/origin checks: {https_post}"
    );
}

#[tokio::test]
async fn private_network_policy_route_cas_and_local_cors() {
    use crate::test_support::TestAdminState;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let harness = TestAdminState::builder().build();
    let state = harness.state();
    state
        .policies
        .seed_private_network_policy(
            Some(crate::policy::devices::PrivateNetworkPolicySpec::default()),
            false,
        )
        .unwrap();
    state.policies.devices.set_private_policy_runtime(true);
    state.policies.devices.attach(
        "wireguard",
        51820,
        crate::policy::devices::Endpoint::Wireguard {
            public_key: "fixture".into(),
            reserved: vec![],
            private_network: true,
        },
        vec![],
    );
    let send = |request: String| {
        let state = state.clone();
        async move {
            let (mut client, server) = tokio::io::duplex(16384);
            let service = service_fn(move |req: Request<Incoming>| {
                let state = state.clone();
                async move {
                    Ok::<_, hyper::Error>(
                        AdminRouter::handle(req, state, None, Some(loopback_peer().unwrap())).await,
                    )
                }
            });
            let response = async {
                client.write_all(request.as_bytes()).await.unwrap();
                let mut response = String::new();
                client.read_to_string(&mut response).await.unwrap();
                response
            };
            let (served, response) = tokio::join!(
                http1::Builder::new().serve_connection(TokioIo::new(server), service),
                response
            );
            served.unwrap();
            response
        }
    };
    let get=send("GET /_bifrost/api/policy/private-network HTTP/1.1\r\nHost: 127.0.0.1:9900\r\nOrigin: tauri://localhost\r\nConnection: close\r\n\r\n".into()).await;
    assert!(get.starts_with("HTTP/1.1 200"), "{get}");
    assert!(get.to_ascii_lowercase().contains("cache-control: no-store"));
    assert!(get
        .to_ascii_lowercase()
        .contains("access-control-allow-origin: tauri://localhost"));
    assert!(get.contains("\"enabled\":false"));
    let body = r#"{"revision":1,"enabled":true,"rules":[],"groups":[]}"#;
    let csrf = format!("X-Bifrost-CSRF: {}\r\n", state.csrf_token());
    let post = |origin: &str, csrf_header: &str| {
        format!("POST /_bifrost/api/policy/private-network HTTP/1.1\r\nHost: 127.0.0.1:9900\r\nOrigin: {origin}\r\n{csrf_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len())
    };
    let forbidden = send(post("https://evil.example", &csrf)).await;
    assert!(forbidden.starts_with("HTTP/1.1 403"), "{forbidden}");
    let missing_csrf = send(post("tauri://localhost", "")).await;
    assert!(missing_csrf.starts_with("HTTP/1.1 403"), "{missing_csrf}");
    assert!(missing_csrf.contains("Missing or invalid admin CSRF token"));
    let enabled = send(post("tauri://localhost", &csrf)).await;
    assert!(enabled.starts_with("HTTP/1.1 200"), "{enabled}");
    assert!(enabled.contains("\"revision\":2"));
    assert!(enabled.contains("\"effective\":true"));
    let service_get=send("GET /_bifrost/api/policy/private-services HTTP/1.1\r\nHost: 127.0.0.1:9900\r\nOrigin: tauri://localhost\r\nConnection: close\r\n\r\n".into()).await;
    assert!(service_get.starts_with("HTTP/1.1 200"));
    assert!(service_get.contains("\"available\":true"));
    assert!(service_get.contains("\"records\":[]"));
    assert!(service_get
        .to_ascii_lowercase()
        .contains("cache-control: no-store"));
    let service_body = r#"{"action":"publish","device_id":"00000000-0000-0000-0000-000000000001","service":"sill","transport":"tcp","port":7455,"ttl_seconds":60}"#;
    let service_post = |origin: &str, csrf_header: &str| {
        format!("POST /_bifrost/api/policy/private-services HTTP/1.1\r\nHost: 127.0.0.1:9900\r\nOrigin: {origin}\r\n{csrf_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{service_body}",service_body.len())
    };
    assert!(send(service_post("https://evil.example", &csrf))
        .await
        .starts_with("HTTP/1.1 403"));
    assert!(send(service_post("tauri://localhost", ""))
        .await
        .starts_with("HTTP/1.1 403"));
    assert!(send(service_post("tauri://localhost", &csrf))
        .await
        .starts_with("HTTP/1.1 400"));
    let create_body = r#"{"revision":2,"action":"create","name":"Synthetic service owner","protocol":"wireguard","target":"auto"}"#;
    let creation=send(format!("POST /_bifrost/api/policy/devices HTTP/1.1\r\nHost: 127.0.0.1:9900\r\nOrigin: tauri://localhost\r\n{csrf}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{create_body}",create_body.len())).await;
    assert!(
        creation.starts_with("HTTP/1.1 200"),
        "managed fixture create failed"
    );
    let owner = state
        .policies
        .devices
        .accounts("wireguard")
        .into_iter()
        .next()
        .unwrap()
        .id;
    let send_service = |body: String| {
        format!("POST /_bifrost/api/policy/private-services HTTP/1.1\r\nHost: 127.0.0.1:9900\r\nOrigin: tauri://localhost\r\n{csrf}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len())
    };
    let approved=send(send_service(serde_json::json!({"action":"publish","device_id":owner,"service":"sill","transport":"tcp","port":7455,"ttl_seconds":60}).to_string())).await;
    assert!(approved.starts_with("HTTP/1.1 200"));
    assert!(approved.contains("\"service\":\"sill\""));
    assert!(approved.contains("\"port\":7455"));
    let removed=send(send_service(serde_json::json!({"action":"withdraw","device_id":owner,"service":"sill","transport":"tcp","port":7455}).to_string())).await;
    assert!(removed.starts_with("HTTP/1.1 200"));
    assert!(removed.contains("\"records\":[]"));
    let conflict = send(post("tauri://localhost", &csrf)).await;
    assert!(conflict.starts_with("HTTP/1.1 409"), "{conflict}");
    state.policies.devices.detach("wireguard");
    let unavailable=send("GET /_bifrost/api/policy/private-network HTTP/1.1\r\nHost: 127.0.0.1:9900\r\nConnection: close\r\n\r\n".into()).await;
    assert!(unavailable.starts_with("HTTP/1.1 200"), "{unavailable}");
    assert!(unavailable.contains("\"effective\":false"));
    assert!(unavailable.contains("\"reserved\":true"));
}
