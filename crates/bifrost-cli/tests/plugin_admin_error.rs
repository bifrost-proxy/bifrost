use std::process::Command;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plugin_list_preserves_admin_error_status_and_body() {
    let server = MockServer::start().await;
    let token = "a".repeat(64);
    Mock::given(method("POST"))
        .and(path("/_bifrost/api/plugins"))
        .and(header("X-Bifrost-Plugin", token.as_str()))
        .respond_with(ResponseTemplate::new(403).set_body_string("fixture access denied"))
        .expect(1)
        .mount(&server)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let port = server.address().port().to_string();
    let cli = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_bifrost"));
        command
            .env_clear()
            .env("HOME", dir.path())
            .env("BIFROST_DATA_DIR", dir.path())
            .env("BIFROST_DISABLE_TRAY", "1")
            .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1");
        if let Some(file) = std::env::var_os("LLVM_PROFILE_FILE") {
            command.env("LLVM_PROFILE_FILE", file);
        }
        command
    };
    let output = cli()
        .env("BIFROST_PLUGIN_TOKEN", &token)
        .args(["-p", &port, "plugin", "list"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        stderr.contains("plugin request failed (403): fixture access denied"),
        "{stderr}"
    );

    let agent = "b".repeat(64);
    Mock::given(method("POST"))
        .and(path("/_bifrost/api/plugins"))
        .and(header("X-Bifrost-Plugin", agent.as_str()))
        .and(header("X-Bifrost-Delegated", "agent"))
        .respond_with(ResponseTemplate::new(403).set_body_string("fixture access denied"))
        .expect(1)
        .mount(&server)
        .await;
    let output = cli()
        .env("BIFROST_PLUGIN_AGENT_TOKEN", agent)
        .env("BIFROST_PLUGIN_PORT", port)
        .args(["plugin", "list"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("plugin request failed (403)"), "{stderr}");
    assert!(!stderr.contains("fixture access denied"));
    assert!(!String::from_utf8_lossy(&output.stdout).contains("fixture access denied"));
}
