#![cfg(target_os = "macos")]

use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

/// Exercise the actual app-upgrade entry point with an independent, live MCP
/// session running from a disposable bundle. A refusal must not mutate the
/// bundle or terminate the MCP session.
#[tokio::test]
async fn invalid_package_preserves_external_bundle_mcp_then_valid_upgrade_releases_it() {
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
            assert!(stderr.contains("failed to attach dmg"), "{stderr}");
            assert_eq!(
                std::fs::read_to_string(&old_bundle_memento).unwrap(),
                "old bundle"
            );
            assert!(mcp.try_wait().unwrap().is_none());
        }
    }
    let package = package(temp.path(), &bundled_cli);
    let mut second = server(&bundled_cli, &data_dir).await;
    // Even another real MCP is not eligible at an unexpected bundle path.
    let unrelated = bundled_cli.with_file_name("custom");
    std::fs::copy(&bundled_cli, &unrelated).unwrap();
    let mut custom = server(&unrelated, &data_dir).await;
    let output = upgrade(&app_dir, &data_dir, &package, false).await;
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(&format!("PID(s) [{}]", custom.id().unwrap())),
        "{stderr}"
    );
    assert!(custom.try_wait().unwrap().is_none());
    assert!(mcp.try_wait().unwrap().is_none());
    assert!(second.try_wait().unwrap().is_none());
    custom.kill().await.unwrap();
    let mut standalone = server(
        std::path::Path::new(env!("CARGO_BIN_EXE_bifrost")),
        &data_dir,
    )
    .await;
    let output = upgrade(&app_dir, &data_dir, &package, false).await;
    assert!(output.status.success(), "{output:?}");
    for child in [&mut mcp, &mut second] {
        use std::os::unix::process::ExitStatusExt;
        let status = timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }
    assert!(!old_bundle_memento.exists());
    assert!(standalone.try_wait().unwrap().is_none());
    let mut reconnected = server(&bundled_cli, &data_dir).await;
    reconnected.kill().await.unwrap();
    standalone.kill().await.unwrap();
}

/// An agent host may itself descend from Desktop. Verify the real process
/// collector sees its MCP command line. Failed package validation must
/// preserve the live session. A desktop handoff then releases only the MCP.
#[tokio::test]
async fn app_upgrade_releases_live_nested_mcp_only_after_validation() {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    let temp = tempfile::tempdir().unwrap();
    let app_dir = temp.path().join("Applications");
    let bundle = app_dir.join("Bifrost.app");
    let shell_bin = bundle.join("Contents/MacOS/bifrost-desktop");
    let bundled_cli = bundle.join("Contents/Resources/resources/bin/bifrost");
    let ordinary_child = bundle.join("Contents/Resources/resources/bin/owned-fixture");
    std::fs::create_dir_all(shell_bin.parent().unwrap()).unwrap();
    std::fs::create_dir_all(bundled_cli.parent().unwrap()).unwrap();
    // Build our own native fixture at both executable paths. Copying Apple's
    // signed /bin/sh or /bin/sleep into a renamed bundle is not portable under
    // macOS executable trust policy.
    let fixture_source = temp.path().join("fixture.rs");
    std::fs::write(
        &fixture_source,
        include_str!("fixtures/macos_upgrade_bundle_fixture.rs"),
    )
    .unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    for executable in [&shell_bin, &ordinary_child] {
        let output = std::process::Command::new(&rustc)
            .args(["--edition=2021", "-C", "debuginfo=0"])
            .arg(&fixture_source)
            .arg("-o")
            .arg(executable)
            .output()
            .expect("compile isolated native fixture");
        assert!(
            output.status.success(),
            "native fixture build failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    std::fs::copy(env!("CARGO_BIN_EXE_bifrost"), &bundled_cli).unwrap();
    let data_dir = temp.path().join("data");
    let pid_file = temp.path().join("nested-mcp.pid");
    let old_memento = bundle.join("Contents/test-marker");
    std::fs::write(&old_memento, "old bundle").unwrap();
    let mut shell = Command::new(&shell_bin)
        .arg("parent")
        .arg(&bundled_cli)
        .arg(&pid_file)
        .arg(&ordinary_child)
        .env("BIFROST_DATA_DIR", &data_dir)
        .env("BIFROST_DISABLE_TRAY", "1")
        .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let shell_pid = shell.id().unwrap();
    let mut writer = shell.stdin.take().unwrap();
    let mut reader = BufReader::new(shell.stdout.take().unwrap());
    let mut stderr = shell.stderr.take().unwrap();
    let mut diagnostics = tokio::spawn(async move {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes).await;
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let pids = timeout(Duration::from_secs(20), async {
        loop {
            if let Some(status) = shell.try_wait().unwrap() {
                let detail = timeout(Duration::from_secs(2), &mut diagnostics)
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
                panic!("nested fixture exited before PID publication: {status}; {detail}");
            }
            if let Ok(pids) = std::fs::read_to_string(&pid_file) {
                let pids: Vec<_> = pids
                    .split_whitespace()
                    .filter_map(|pid| pid.parse::<u32>().ok())
                    .collect();
                if let [mcp_pid, ordinary_pid] = pids.as_slice() {
                    break (*mcp_pid, *ordinary_pid);
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
    let (mcp_pid, ordinary_pid) = match pids {
        Ok(pids) => pids,
        Err(_) => {
            let _ = shell.kill().await;
            let detail = timeout(Duration::from_secs(2), &mut diagnostics)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            panic!("nested fixture did not publish PIDs: {detail}");
        }
    };

    writer
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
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
    assert_eq!(reply["id"], 1);

    let mut system = System::new().unwrap();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[
            Pid::from_u32(shell_pid),
            Pid::from_u32(mcp_pid),
            Pid::from_u32(ordinary_pid),
        ]),
        true,
        ProcessRefreshKind::nothing()
            .with_exe(UpdateKind::Always)
            .with_cmd(UpdateKind::Always),
    );
    let observed_shell = system.process(Pid::from_u32(shell_pid)).unwrap();
    let observed_mcp = system.process(Pid::from_u32(mcp_pid)).unwrap();
    let observed_ordinary = system.process(Pid::from_u32(ordinary_pid)).unwrap();
    assert_eq!(
        observed_shell.exe().unwrap().canonicalize().unwrap(),
        shell_bin.canonicalize().unwrap()
    );
    assert_eq!(observed_mcp.parent().unwrap().as_u32(), shell_pid);
    assert_eq!(
        observed_mcp.exe().unwrap().canonicalize().unwrap(),
        bundled_cli.canonicalize().unwrap()
    );
    assert!(observed_mcp.cmd().iter().skip(1).any(|arg| arg == "mcp"));
    assert_eq!(observed_ordinary.parent().unwrap().as_u32(), shell_pid);
    assert_eq!(
        observed_ordinary.exe().unwrap().canonicalize().unwrap(),
        ordinary_child.canonicalize().unwrap()
    );
    assert!(observed_ordinary
        .cmd()
        .iter()
        .skip(1)
        .any(|arg| arg == "ordinary"));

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
    assert!(stderr.contains("failed to attach dmg"), "{stderr}");
    assert!(
        !String::from_utf8_lossy(&output.stdout).contains("Requesting the running desktop shell")
    );
    assert!(shell.try_wait().unwrap().is_none());
    assert_eq!(std::fs::read_to_string(&old_memento).unwrap(), "old bundle");

    writer
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}\n")
        .await
        .unwrap();
    line.clear();
    assert!(
        timeout(Duration::from_secs(20), reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap()
            > 0
    );
    let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], 2);
    let package = package(temp.path(), &bundled_cli);
    let new_shell = package.join("Contents/MacOS/bifrost-desktop");
    std::fs::create_dir_all(new_shell.parent().unwrap()).unwrap();
    std::fs::copy(&shell_bin, new_shell).unwrap();
    let output = upgrade(&app_dir, &data_dir, &package, true).await;
    assert!(output.status.success(), "{output:?}");
    assert!(!old_memento.exists());
    assert_eq!(
        bifrost_core::upgrade_progress::read_progress(&data_dir).phase,
        bifrost_core::upgrade_progress::UpgradePhase::Restarting
    );
    assert!(shell.try_wait().unwrap().is_none(), "agent host was killed");
    line.clear();
    timeout(Duration::from_secs(5), reader.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(line.trim(), "released");
    drop(writer);
    let status = timeout(Duration::from_secs(20), shell.wait())
        .await
        .unwrap()
        .unwrap();
    let detail = timeout(Duration::from_secs(2), diagnostics)
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default();
    assert!(status.success(), "nested fixture exit: {status}; {detail}");
}

use std::path::{Path, PathBuf};

fn package(root: &Path, cli: &Path) -> PathBuf {
    let package = root.join("package/Bifrost.app");
    let new = package.join("Contents/Resources/resources/bin/bifrost");
    std::fs::create_dir_all(new.parent().unwrap()).unwrap();
    std::fs::copy(cli, new).unwrap();
    std::fs::write(package.join("Contents/Info.plist"),
        r#"<plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>0.0.999</string></dict></plist>"#).unwrap();
    package
}

async fn server(bin: &Path, data: &Path) -> tokio::process::Child {
    let mut child = Command::new(bin)
        .args(["mcp", "--mode", "repl"])
        .env("BIFROST_DATA_DIR", data)
        .env("BIFROST_DISABLE_TRAY", "1")
        .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n")
        .await
        .unwrap();
    let mut line = String::new();
    timeout(
        Duration::from_secs(20),
        BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line),
    )
    .await
    .unwrap()
    .unwrap();
    let response: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["id"], 1);
    child
}

async fn upgrade(
    app_dir: &Path,
    data: &Path,
    package: &Path,
    handoff: bool,
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_bifrost"));
    cmd.args([
        "app",
        "upgrade",
        "--no-cli",
        "--yes",
        "--version",
        "0.0.999",
        "--app-dir",
    ])
    .arg(app_dir)
    .arg("--package")
    .arg(package)
    .env("BIFROST_DATA_DIR", data)
    .env("BIFROST_DISABLE_TRAY", "1")
    .env("BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT", "1")
    .env("BIFROST_APP_SKIP_RESTART", "1")
    .kill_on_drop(true);
    if handoff {
        cmd.args(["--source", "desktop"])
            .env("BIFROST_DESKTOP_UPGRADE_HANDOFF", "1");
    }
    timeout(Duration::from_secs(40), cmd.output())
        .await
        .unwrap()
        .unwrap()
}
