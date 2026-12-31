#![cfg(target_os = "macos")]

use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

/// Exercise the actual app-upgrade entry point with an independent, live MCP
/// session running from a disposable bundle. A refusal must not mutate the
/// bundle or terminate the MCP session.
#[tokio::test]
async fn app_upgrade_refuses_external_bundle_mcp_without_terminating_it() {
    let temp = tempfile::tempdir().unwrap();
    let app_dir = temp.path().join("Applications");
    let bundle = app_dir.join("Bifrost.app");
    let bundled_cli = bundle.join("Contents/Resources/resources/bin/bifrost");
    std::fs::create_dir_all(bundled_cli.parent().unwrap()).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_bifrost"), &bundled_cli).unwrap();
    let data_dir = temp.path().join("data");
    let old_bundle_memento = bundle.join("Contents/test-marker");
    std::fs::write(&old_bundle_memento, "old bundle").unwrap();

    let mut mcp = Command::new(&bundled_cli)
        .args(["mcp", "--mode", "repl"])
        .env("BIFROST_DATA_DIR", &data_dir)
        .env("BIFROST_DISABLE_TRAY", "1")
        .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = mcp.id().unwrap();
    let mut writer = mcp.stdin.take().unwrap();
    let mut reader = BufReader::new(mcp.stdout.take().unwrap());
    for id in [1, 2] {
        writer
            .write_all(
                format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"ping\"}}\n").as_bytes(),
            )
            .await
            .unwrap();
        let mut line = String::new();
        assert!(
            timeout(Duration::from_secs(20), reader.read_line(&mut line))
                .await
                .unwrap()
                .unwrap()
                > 0
        );
        let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id);

        if id == 1 {
            let output = timeout(
                Duration::from_secs(30),
                Command::new(env!("CARGO_BIN_EXE_bifrost"))
                    .args([
                        "app",
                        "upgrade",
                        "--no-cli",
                        "--yes",
                        "--version",
                        "0.0.999",
                        "--app-dir",
                    ])
                    .arg(&app_dir)
                    .arg("--package")
                    .arg(temp.path().join("never-opened.dmg"))
                    .env("BIFROST_DATA_DIR", &data_dir)
                    .env("BIFROST_DISABLE_TRAY", "1")
                    .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1")
                    .kill_on_drop(true)
                    .output(),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(!output.status.success());
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("bundle is still in use"), "{stderr}");
            assert!(stderr.contains(&pid.to_string()), "{stderr}");
            assert_eq!(
                std::fs::read_to_string(&old_bundle_memento).unwrap(),
                "old bundle"
            );
            assert!(mcp.try_wait().unwrap().is_none());
        }
    }
    mcp.kill().await.unwrap();
}
