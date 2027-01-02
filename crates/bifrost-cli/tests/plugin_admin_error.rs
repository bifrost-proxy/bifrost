use std::process::Command;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_list_preserves_admin_error_status_and_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/_bifrost/api/plugins"))
        .and(header("X-Bifrost-Plugin", "test-token"))
        .respond_with(ResponseTemplate::new(403).set_body_string("fixture access denied"))
        .expect(1)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_bifrost"))
        .env("BIFROST_DATA_DIR", dir.path())
        .env("BIFROST_PLUGIN_AGENT_TOKEN", "test-token")
        .env_remove("BIFROST_CLIENT_TARGET")
        .args(["-p", &server.address().port().to_string(), "plugin", "list"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("plugin request failed (403): fixture access denied"),
        "{stderr}"
    );
}
