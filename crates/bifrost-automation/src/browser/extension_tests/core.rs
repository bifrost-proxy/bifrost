use tokio::net::TcpListener;

use super::*;
use std::io::Cursor;
use tempfile::tempdir;

#[test]
fn native_messaging_framing_roundtrip_and_bounds() {
    let mut buf = Vec::new();
    let msg = json!({"jsonrpc": "2.0", "id": "bifrost:1", "method": "ping"});
    write_native_message(&mut buf, &msg).expect("write");

    let mut cursor = Cursor::new(buf);
    let decoded = read_native_message(&mut cursor)
        .expect("read")
        .expect("some");
    assert_eq!(decoded, msg);
    assert!(read_native_message(&mut cursor).expect("eof").is_none());

    let mut zero_len = Cursor::new(vec![0u8, 0, 0, 0]);
    assert!(read_native_message(&mut zero_len).is_err());
}

#[test]
fn extract_install_codex_compat_and_restore_lifecycle() {
    let dir = tempdir().unwrap();
    let browser_root = dir.path().join("fake-chrome");
    let host_dir = browser_root.join("NativeMessagingHosts");
    std::fs::create_dir_all(&host_dir).unwrap();

    // Seed an existing Codex native host manifest to verify backup + restore.
    let codex_manifest = host_dir.join(format!("{CODEX_NATIVE_HOST_NAME}.json"));
    let original_codex = json!({
        "name": CODEX_NATIVE_HOST_NAME,
        "path": "/Applications/ChatGPT.app/Contents/MacOS/ChatGPT for Chrome",
        "type": "stdio",
        "allowed_origins": ["chrome-extension://hehggadaopoacecdllhhajmbjkdcmajg/"]
    })
    .to_string();
    std::fs::write(&codex_manifest, &original_codex).unwrap();

    let ext_dir = extract_bifrost_extension(dir.path()).expect("extract");
    assert!(ext_dir.join("manifest.json").exists());
    assert!(ext_dir.join("background.js").exists());
    assert!(ext_dir.join("README.txt").exists());

    let fake_exe = Path::new("/usr/local/bin/bifrost");
    let host_dirs = vec![("chrome".to_string(), host_dir.clone())];
    let written =
        install_bifrost_native_host_in_with_registry(dir.path(), fake_exe, &host_dirs, None)
            .expect("install");
    assert_eq!(written.len(), 1);
    let raw_bifrost = std::fs::read_to_string(&written[0]).unwrap();
    assert!(raw_bifrost.contains(BIFROST_EXTENSION_ID));

    let compat_written =
        enable_codex_compat_bridge_in_with_registry(dir.path(), fake_exe, &host_dirs, None)
            .expect("compat");
    assert_eq!(compat_written.len(), 1);
    assert!(std::fs::read_to_string(&codex_manifest)
        .unwrap()
        .contains("bifrost-codex-browser-host"));
    assert!(codex_backup_file_path(dir.path()).exists());

    let restored =
        restore_codex_native_host_in_with_registry(dir.path(), &host_dirs, None).expect("restore");
    assert!(restored >= 1);
    assert_eq!(
        std::fs::read_to_string(&codex_manifest).unwrap(),
        original_codex
    );

    let removed_bifrost =
        uninstall_bifrost_native_host_in_with_registry(&host_dirs, None).expect("uninstall");
    assert_eq!(removed_bifrost, 1);
    assert!(!written[0].exists());

    // Verify Codex extension profile scanner.
    let ext_profile = browser_root
        .join("Default")
        .join("Extensions")
        .join(CODEX_EXTENSION_IDS[0]);
    std::fs::create_dir_all(&ext_profile).unwrap();
    assert!(detect_codex_extension_installed_in(&[browser_root]));
}

#[test]
fn wire_request_translation_and_tab_normalization() {
    let req_b = build_extension_wire_request(
        BridgeProtocolMode::Bifrost,
        "bifrost:1",
        "executeCdp",
        &json!({"tabId": 7, "method": "Page.navigate", "params": {"url": "https://a.com"}}),
        "s1",
        "t1",
    );
    assert_eq!(req_b["method"], "executeCdp");
    assert_eq!(req_b["params"]["tabId"], 7);

    let req_c = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "bifrost:2",
        "executeCdp",
        &json!({"tabId": 7, "method": "Page.navigate", "params": {"url": "https://a.com"}}),
        "s1",
        "t1",
    );
    assert_eq!(req_c["method"], "executeCdp");
    assert_eq!(req_c["params"]["target"]["tabId"], 7);
    assert_eq!(req_c["params"]["session_id"], "s1");
    assert_eq!(req_c["params"]["commandParams"]["url"], "https://a.com");
    assert!(req_c["params"].get("params").is_none());

    let list_c = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "bifrost:3",
        "listTabs",
        &json!({}),
        "s1",
        "t1",
    );
    assert_eq!(list_c["method"], "getUserTabs");

    let tabs = normalize_extension_tabs(&json!({
        "tabs": [{"id": 12, "title": "Home", "url": "https://example.com"}]
    }));
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].id, "12");
    assert_eq!(tabs[0].title, "Home");

    std::env::set_var("BIFROST_AUTOMATION_DRY_RUN_OPEN", "1");
    assert!(open_local_path(&std::env::temp_dir()).is_ok());
    std::env::remove_var("BIFROST_AUTOMATION_DRY_RUN_OPEN");
}

#[tokio::test]
async fn extension_bridge_client_talks_to_mock_tcp_bridge() {
    let dir = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let token = "tok-123".to_string();

    let ep_path = bridge_endpoint_file_path(dir.path());
    std::fs::create_dir_all(ep_path.parent().unwrap()).unwrap();
    std::fs::write(
        &ep_path,
        serde_json::to_string(&BridgeEndpointFile {
            port,
            token: token.clone(),
            mode: BridgeProtocolMode::Bifrost,
            pid: std::process::id(),
            host_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        })
        .unwrap(),
    )
    .unwrap();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                let _ = reader.read_line(&mut line).await;
                let req: Value = serde_json::from_str(line.trim()).unwrap();
                let resp = if req["op"] == "ping" {
                    json!({"jsonrpc": "2.0", "id": "1", "result": {"ok": true}})
                } else if req["op"] == "fail" {
                    json!({"jsonrpc": "2.0", "id": "2", "error": {"code": -1, "message": "boom"}})
                } else {
                    json!({"jsonrpc": "2.0", "id": "3", "result": {"tabs": [{"id": "5", "title": "T", "url": "https://x.com"}]}})
                };
                let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
            });
        }
    });

    let client = ExtensionBridgeClient::load_from(dir.path()).expect("load");
    assert!(client.ping().await);
    let tabs_val = client.call("listTabs", json!({})).await.expect("listTabs");
    assert_eq!(normalize_extension_tabs(&tabs_val).len(), 1);
    assert!(client.call("fail", json!({})).await.is_err());

    let status = probe_extension_bridge_status(dir.path()).await;
    assert!(status.bridge_connected);
    assert_eq!(status.bridge_mode, Some(BridgeProtocolMode::Bifrost));
}

#[test]
fn bridge_endpoint_file_backward_compat_and_host_version_drift_classifier() {
    // Legacy browser-host.json without `host_version` must deserialize cleanly.
    let legacy_json = r#"{"port":12345,"token":"tok","mode":"codex_compat","pid":42}"#;
    let parsed: BridgeEndpointFile = serde_json::from_str(legacy_json).expect("legacy parse");
    assert_eq!(parsed.host_version, None);

    // Matching version -> no drift.
    assert_eq!(
        evaluate_host_version_drift(Some("0.0.225"), "0.0.225"),
        (false, None)
    );

    // Mismatched version -> drift + actionable warning.
    let (mismatch, warning) = evaluate_host_version_drift(Some("0.0.215"), "0.0.225");
    assert!(mismatch);
    let warn_str = warning.expect("warning for mismatch");
    assert!(warn_str.contains("0.0.215") && warn_str.contains("0.0.225"));
    assert!(warn_str.contains("bifrost remote setup"));

    // Missing / blank host_version -> drift + legacy host warning.
    let (legacy_mismatch, legacy_warning) = evaluate_host_version_drift(None, "0.0.225");
    assert!(legacy_mismatch);
    assert!(legacy_warning.unwrap().contains("legacy host"));
    let (blank_mismatch, _) = evaluate_host_version_drift(Some("   "), "0.0.225");
    assert!(blank_mismatch);
}

#[test]
fn refresh_existing_host_launcher_scripts_updates_only_existing_managed_launchers() {
    let dir = tempfile::tempdir().unwrap();
    let old_exe = dir.path().join("old-0.0.215").join("bifrost");
    let new_exe = dir.path().join("new-0.0.225").join("bifrost");

    // 1. No existing launchers -> nothing created, empty result.
    let none_refreshed = refresh_existing_host_launcher_scripts(dir.path(), &new_exe).unwrap();
    assert!(none_refreshed.is_empty());
    assert!(!host_launcher_script_path(dir.path(), false).exists());
    assert!(!host_launcher_script_path(dir.path(), true).exists());

    // 2. Only codex launcher exists pointing to old binary -> only codex launcher is refreshed.
    let codex_path = write_host_launcher_script(dir.path(), &old_exe, true).unwrap();
    let refreshed = refresh_existing_host_launcher_scripts(dir.path(), &new_exe).unwrap();
    assert_eq!(refreshed, vec![codex_path.clone()]);
    let updated_content = std::fs::read_to_string(&codex_path).unwrap();
    assert!(updated_content.contains(&new_exe.display().to_string()));
    assert!(updated_content.contains("--codex-compat"));
    assert!(!host_launcher_script_path(dir.path(), false).exists());

    // 3. Re-running with the same binary is a no-op.
    let second = refresh_existing_host_launcher_scripts(dir.path(), &new_exe).unwrap();
    assert!(second.is_empty());

    // 4. Unrelated file without `browser-host` marker is left untouched.
    let native_path = host_launcher_script_path(dir.path(), false);
    std::fs::write(
        &native_path,
        "#!/bin/sh
echo custom
",
    )
    .unwrap();
    let untouched = refresh_existing_host_launcher_scripts(dir.path(), &new_exe).unwrap();
    assert!(untouched.is_empty());
    assert_eq!(
        std::fs::read_to_string(&native_path).unwrap(),
        "#!/bin/sh
echo custom
"
    );

    // 5. Both managed launchers present -> both refreshed.
    write_host_launcher_script(dir.path(), &old_exe, false).unwrap();
    write_host_launcher_script(dir.path(), &old_exe, true).unwrap();
    let both = refresh_existing_host_launcher_scripts(dir.path(), &new_exe).unwrap();
    assert_eq!(both.len(), 2);
}

#[tokio::test]
async fn probe_extension_bridge_status_detects_stale_and_legacy_host_version_and_writes_current() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let token = "tok-ver".to_string();
    let ep_path = bridge_endpoint_file_path(dir.path());
    std::fs::create_dir_all(ep_path.parent().unwrap()).unwrap();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                let _ = reader.read_line(&mut line).await;
                let resp = json!({"jsonrpc": "2.0", "id": "1", "result": {"ok": true, "tabs": []}});
                let _ = w
                    .write_all(
                        format!(
                            "{resp}
"
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });

    // Case 1: stale host_version = "0.0.1"
    std::fs::write(
        &ep_path,
        serde_json::to_string(&BridgeEndpointFile {
            port,
            token: token.clone(),
            mode: BridgeProtocolMode::CodexCompat,
            pid: std::process::id(),
            host_version: Some("0.0.1".to_string()),
        })
        .unwrap(),
    )
    .unwrap();
    let stale_status = probe_extension_bridge_status_with_dirs(dir.path(), &[]).await;
    assert!(stale_status.bridge_connected);
    assert_eq!(stale_status.host_version.as_deref(), Some("0.0.1"));
    assert_eq!(
        stale_status.expected_host_version.as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert!(stale_status.host_version_mismatch);
    assert!(stale_status
        .host_version_warning
        .as_deref()
        .unwrap()
        .contains("0.0.1"));
    assert!(stale_status.recommended_action.contains("0.0.1"));

    // Verify BrowserService::status surfaces the warning in setup_guidance.
    let svc = crate::browser::BrowserService::new(crate::policy::AbortSwitch::new());
    let cfg = crate::config::AutomationConfig::default();
    let report = svc
        .status_with_active_ports(&cfg, dir.path(), None, vec![])
        .await;
    assert!(report.connected);
    assert!(report.setup_guidance.contains("Warning:"));
    assert!(report.setup_guidance.contains("0.0.1"));

    // Case 2: legacy missing host_version
    std::fs::write(
        &ep_path,
        format!(r#"{{"port":{port},"token":"{token}","mode":"codex_compat","pid":1}}"#),
    )
    .unwrap();
    let legacy_status = probe_extension_bridge_status_with_dirs(dir.path(), &[]).await;
    assert!(legacy_status.bridge_connected);
    assert_eq!(legacy_status.host_version, None);
    assert!(legacy_status.host_version_mismatch);
    assert!(legacy_status
        .host_version_warning
        .as_deref()
        .unwrap()
        .contains("legacy host"));

    // Case 3: matching current version
    std::fs::write(
        &ep_path,
        serde_json::to_string(&BridgeEndpointFile {
            port,
            token,
            mode: BridgeProtocolMode::CodexCompat,
            pid: std::process::id(),
            host_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        })
        .unwrap(),
    )
    .unwrap();
    let ok_status = probe_extension_bridge_status_with_dirs(dir.path(), &[]).await;
    assert!(ok_status.bridge_connected);
    assert!(!ok_status.host_version_mismatch);
    assert_eq!(ok_status.host_version_warning, None);
    assert_eq!(
        ok_status.recommended_action,
        "Extension bridge is connected and ready."
    );
}
