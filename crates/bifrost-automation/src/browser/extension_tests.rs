use std::collections::HashMap;
use std::io::{self, Cursor, Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Value};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::browser::cdp::CdpSession;
use crate::browser::discovery::detect_codex_extension_host_in_with_registry;
use crate::browser::extension::{
    bifrost_extension_dir, bridge_endpoint_file_path, build_extension_wire_request,
    codex_backup_file_path, detect_codex_extension_installed_in, enable_codex_compat_bridge_in,
    enable_codex_compat_bridge_in_with_registry, extract_bifrost_extension, extract_cdp_push_event,
    install_bifrost_native_host_in, install_bifrost_native_host_in_with_registry,
    native_messaging_host_dirs, normalize_extension_tabs, paths_equivalent_for_registry,
    probe_extension_bridge_status_with_dirs, probe_extension_bridge_status_with_dirs_and_registry,
    read_native_message, restore_codex_native_host_in, restore_codex_native_host_in_with_registry,
    run_browser_host_with_io, uninstall_bifrost_native_host_in,
    uninstall_bifrost_native_host_in_with_registry, windows_native_host_registry_subkey,
    write_native_message, BridgeEndpointFile, BridgeProtocolMode, CodexBackupRecord,
    ExtensionBridgeClient, NativeHostRegistry, BIFROST_NATIVE_HOST_NAME, CODEX_EXTENSION_IDS,
    CODEX_NATIVE_HOST_NAME, MAX_HOST_TAB_EVENTS,
};
use crate::browser::BrowserService;
use crate::config::AutomationConfig;
use crate::policy::{AbortSwitch, AutomationScope};

struct ChannelReader {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
}

impl ChannelReader {
    fn new(rx: mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            rx,
            buf: Vec::new(),
            pos: 0,
        }
    }
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.buf.len() {
            match self.rx.recv() {
                Ok(chunk) => {
                    self.buf = chunk;
                    self.pos = 0;
                }
                Err(_) => return Ok(0),
            }
        }
        let avail = self.buf.len() - self.pos;
        let n = avail.min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

struct ChannelWriter {
    tx: mpsc::Sender<Vec<u8>>,
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "channel closed"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct FailingReader;

impl Read for FailingReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "simulated read error",
        ))
    }
}

struct FailingWriter;

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "simulated write error",
        ))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_native_frame(val: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_native_message(&mut out, val).unwrap();
    out
}

async fn write_endpoint_file(data_dir: &Path, port: u16, token: &str, mode: BridgeProtocolMode) {
    let ep_path = bridge_endpoint_file_path(data_dir);
    std::fs::create_dir_all(ep_path.parent().unwrap()).unwrap();
    std::fs::write(
        &ep_path,
        serde_json::to_string(&BridgeEndpointFile {
            port,
            token: token.to_string(),
            mode,
            pid: std::process::id(),
        })
        .unwrap(),
    )
    .unwrap();
}

async fn spawn_mock_extension_bridge(
    data_dir: &Path,
    mode: BridgeProtocolMode,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let token = "ext-tok-1";
    write_endpoint_file(data_dir, port, token, mode).await;

    let ready_polls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handle = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let polls = ready_polls.clone();
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let req: Value = serde_json::from_str(line.trim()).unwrap();
                let op = req["op"].as_str().unwrap_or("");
                let params = &req["params"];
                let resp = match op {
                    "ping" => json!({"result": {"ok": true}}),
                    "listTabs" => json!({"result": {"tabs": [
                        {"id": 101, "title": "Ext Tab", "url": "https://example.com/ext"}
                    ]}}),
                    "createTab" => json!({"result": {
                        "tabId": 102,
                        "title": "Created Ext Tab",
                        "url": params.get("url").and_then(Value::as_str).unwrap_or("about:blank")
                    }}),
                    "closeTab" => json!({"result": {"closed": true}}),
                    "attach" => json!({"result": {"attached": true}}),
                    "executeCdp" => {
                        let method = params.get("method").and_then(Value::as_str).unwrap_or("");
                        let cdp_params = params.get("params");
                        match method {
                            "Page.navigate" => json!({"result": {"frameId": "ext-f1"}}),
                            "Runtime.evaluate" => {
                                let expr = cdp_params
                                    .and_then(|p| p.get("expression"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                if expr == "document.readyState" {
                                    let n = polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                    let state = if n == 0 {
                                        "loading"
                                    } else if n == 1 {
                                        "interactive"
                                    } else {
                                        "complete"
                                    };
                                    json!({"result": {"result": {"value": state}}})
                                } else {
                                    json!({"result": {"result": {"value": "ext-ok"}}})
                                }
                            }
                            "Accessibility.getFullAXTree" => json!({"result": {"nodes": [
                                {"nodeId": "1", "role": {"value": "RootWebArea"}, "name": {"value": "Ext"}}
                            ]}}),
                            _ => json!({"result": {}}),
                        }
                    }
                    _ => json!({"error": "unknown op"}),
                };
                let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
            });
        }
    });
    (port, handle)
}

#[test]
fn native_messaging_frame_error_paths() {
    let _ = native_messaging_host_dirs();

    // Non-EOF IO error in read_native_message
    let mut failing = FailingReader;
    assert!(read_native_message(&mut failing).is_err());

    // Oversized length in read_native_message (> 16 MiB)
    let huge_len = (16u32 * 1024 * 1024 + 1).to_le_bytes();
    let mut huge_cursor = Cursor::new(huge_len.to_vec());
    assert!(read_native_message(&mut huge_cursor).is_err());

    // Oversized payload in write_native_message (> 16 MiB)
    let huge_str = "a".repeat(16 * 1024 * 1024 + 8);
    let mut sink = Vec::new();
    assert!(write_native_message(&mut sink, &json!(huge_str)).is_err());
}

#[test]
fn codex_compat_wire_requests_tabs_and_manifest_edge_cases() {
    // Cover all CodexCompat branches: ping, createTab, attach, closeTab, fallback
    let ping = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w1",
        "ping",
        &json!({}),
        "s",
        "t",
    );
    assert_eq!(ping["method"], "ping");

    let create = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w2",
        "createTab",
        &json!({"url": "https://example.com"}),
        "s",
        "t",
    );
    assert_eq!(create["method"], "createTab");
    assert_eq!(create["params"]["url"], "https://example.com");

    let attach = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w3",
        "attach",
        &json!({"tabId": 42}),
        "s",
        "t",
    );
    assert_eq!(attach["method"], "attach");
    assert_eq!(attach["params"]["tabId"], 42);
    assert_eq!(attach["params"]["networkPolicy"]["constraints"], json!([]));
    assert!(attach["params"]["networkPolicy"].get("rules").is_none());

    let claim = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w3b",
        "claimUserTab",
        &json!({"tabId": 42}),
        "s",
        "t",
    );
    assert_eq!(claim["method"], "claimUserTab");
    assert_eq!(claim["params"]["tabId"], 42);
    assert_eq!(claim["params"]["session_id"], "s");
    assert_eq!(claim["params"]["turn_id"], "t");

    let detach = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w3c",
        "detach",
        &json!({"tabId": 42}),
        "s",
        "t",
    );
    assert_eq!(detach["method"], "detach");
    assert_eq!(detach["params"]["tabId"], 42);

    let session_tabs = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w3d",
        "listSessionTabs",
        &json!({}),
        "s",
        "t",
    );
    assert_eq!(session_tabs["method"], "getTabs");
    assert_eq!(session_tabs["params"]["session_id"], "s");

    let close = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w4",
        "closeTab",
        &json!({"tabId": 42}),
        "s",
        "t",
    );
    assert_eq!(close["method"], "executeCdp");
    assert_eq!(close["params"]["target"]["tabId"], 42);
    assert_eq!(close["params"]["method"], "Page.close");
    assert_eq!(close["params"]["commandParams"], json!({}));
    assert!(close["params"].get("params").is_none());

    let finalize = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w4b",
        "finalizeTabs",
        &json!({"keep": [{"tabId": 99, "status": "handoff"}]}),
        "s",
        "t",
    );
    assert_eq!(finalize["method"], "finalizeTabs");
    assert_eq!(finalize["params"]["keep"][0]["tabId"], 99);
    assert_eq!(finalize["params"]["keep"][0]["status"], "handoff");
    assert!(finalize["params"].get("tabIds").is_none());

    let focus = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w4c",
        "focusTab",
        &json!({"tabId": 42}),
        "s",
        "t",
    );
    assert_eq!(focus["method"], "focusTab");
    assert_eq!(focus["params"]["tabId"], 42);

    let exec_timeout = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w4d",
        "executeCdp",
        &json!({"tabId": 42, "method": "Runtime.evaluate", "commandParams": {"expression": "1"}, "timeoutMs": 5000}),
        "s",
        "t",
    );
    assert_eq!(exec_timeout["params"]["commandParams"]["expression"], "1");
    assert_eq!(exec_timeout["params"]["timeoutMs"], 5000);
    assert!(exec_timeout["params"].get("params").is_none());

    let custom = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w5",
        "customOp",
        &json!({"k": 1}),
        "s",
        "t",
    );
    assert_eq!(custom["method"], "customOp");
    assert_eq!(custom["params"]["k"], 1);

    // normalize_extension_tabs with direct array + tabId + skipping invalid entry
    let tabs = normalize_extension_tabs(&json!([
        {"tabId": 77, "title": "Direct", "url": "https://direct.test"},
        {"title": "MissingId"}
    ]));
    assert_eq!(tabs.len(), 1);
    assert_eq!(tabs[0].id, "77");

    // detect_codex_extension_installed_in edge cases: missing root, file root, empty dir
    let dir = tempdir().unwrap();
    let missing_root = dir.path().join("does-not-exist");
    let file_root = dir.path().join("not-a-dir");
    std::fs::write(&file_root, "x").unwrap();
    let empty_root = dir.path().join("empty-browser");
    std::fs::create_dir_all(empty_root.join("Default")).unwrap();
    assert!(!detect_codex_extension_installed_in(&[
        missing_root,
        file_root,
        empty_root,
    ]));

    // install_bifrost_native_host_in & enable_codex_compat_bridge_in skip missing parent dirs
    let nonexistent_parent_host = dir.path().join("missing-browser/NativeMessagingHosts");
    let real_browser = dir.path().join("real-browser");
    let real_host = real_browser.join("NativeMessagingHosts");
    std::fs::create_dir_all(&real_browser).unwrap();
    let host_dirs = vec![
        ("missing".to_string(), nonexistent_parent_host),
        ("real".to_string(), real_host.clone()),
    ];
    let fake_exe = Path::new("/usr/local/bin/bifrost");
    let installed = install_bifrost_native_host_in(dir.path(), fake_exe, &host_dirs).unwrap();
    assert_eq!(installed.len(), 1);

    // Enable codex compat twice: second run reads existing backup and skips overwriting backup entry
    let compat1 = enable_codex_compat_bridge_in(dir.path(), fake_exe, &host_dirs).unwrap();
    assert_eq!(compat1.len(), 1);
    let compat2 = enable_codex_compat_bridge_in(dir.path(), fake_exe, &host_dirs).unwrap();
    assert_eq!(compat2.len(), 1);

    // Restore when backup has empty original_manifests -> removes Bifrost compat manifest directly
    let removed = restore_codex_native_host_in(dir.path(), &host_dirs).unwrap();
    assert_eq!(removed, 1);
    assert!(!real_host
        .join(format!("{CODEX_NATIVE_HOST_NAME}.json"))
        .exists());

    // Restore when backup points to a file whose parent does not yet exist
    let nested_manifest = dir.path().join("recreated/sub/codex.json");
    let backup_path = codex_backup_file_path(dir.path());
    std::fs::create_dir_all(backup_path.parent().unwrap()).unwrap();
    let mut originals = HashMap::new();
    originals.insert(nested_manifest.display().to_string(), "{}".to_string());
    std::fs::write(
        &backup_path,
        serde_json::to_string(&CodexBackupRecord {
            original_manifests: originals,
            upstream_host_path: None,
            original_registry_values: HashMap::new(),
        })
        .unwrap(),
    )
    .unwrap();
    let restored = restore_codex_native_host_in(dir.path(), &host_dirs).unwrap();
    assert_eq!(restored, 1);
    assert!(nested_manifest.exists());
    let _ = uninstall_bifrost_native_host_in(&host_dirs).unwrap();
}

#[tokio::test]
async fn extension_bridge_client_errors_and_status_branches() {
    let dir = tempdir().unwrap();

    // 1. Unreachable TCP port -> error & ping false
    let unused_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = unused_listener.local_addr().unwrap().port();
    drop(unused_listener);
    write_endpoint_file(dir.path(), dead_port, "tok", BridgeProtocolMode::Bifrost).await;
    let dead_client = ExtensionBridgeClient::load_from(dir.path()).unwrap();
    assert!(!dead_client.ping().await);
    assert!(dead_client.call("listTabs", json!({})).await.is_err());

    // 2. Bridge closes connection without response -> empty response error
    let close_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let close_port = close_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((stream, _)) = close_listener.accept().await {
            drop(stream);
        }
    });
    write_endpoint_file(dir.path(), close_port, "tok", BridgeProtocolMode::Bifrost).await;
    let close_client = ExtensionBridgeClient::load_from(dir.path()).unwrap();
    assert!(close_client.call("ping", json!({})).await.is_err());

    // 3. Probe all non-connected recommended_action branches deterministically
    let status_dir = tempdir().unwrap();
    let browser_root = status_dir.path().join("chrome-root");
    let host_dir = browser_root.join("NativeMessagingHosts");
    std::fs::create_dir_all(&host_dir).unwrap();
    let host_dirs = vec![("test".to_string(), host_dir.clone())];

    // Branch A: not extracted and not registered
    let st_empty = probe_extension_bridge_status_with_dirs(status_dir.path(), &host_dirs).await;
    assert!(!st_empty.bridge_connected);
    assert!(st_empty
        .recommended_action
        .contains("Install Local Extension"));

    // Branch B: extracted + registered, not connected
    extract_bifrost_extension(status_dir.path()).unwrap();
    install_bifrost_native_host_in(status_dir.path(), Path::new("/bin/echo"), &host_dirs).unwrap();
    let st_ready_to_load =
        probe_extension_bridge_status_with_dirs(status_dir.path(), &host_dirs).await;
    assert!(st_ready_to_load.bifrost_extension_extracted);
    assert!(st_ready_to_load.bifrost_native_host_registered);
    assert!(st_ready_to_load
        .recommended_action
        .contains("Load unpacked"));

    // Branch C: Codex extension installed & compat not enabled
    let codex_ext_dir = browser_root
        .join("Default/Extensions")
        .join(CODEX_EXTENSION_IDS[0]);
    std::fs::create_dir_all(&codex_ext_dir).unwrap();
    let st_codex = probe_extension_bridge_status_with_dirs(status_dir.path(), &host_dirs).await;
    assert!(st_codex.codex_extension_installed);
    assert!(st_codex
        .recommended_action
        .contains("Enable Codex Extension Bridge"));
    assert_eq!(
        st_codex.bifrost_extension_dir,
        bifrost_extension_dir(status_dir.path())
            .display()
            .to_string()
    );
}

#[tokio::test]
async fn run_browser_host_with_io_bifrost_mode_full_lifecycle() {
    let dir = tempdir().unwrap();
    let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();

    let data_dir = dir.path().to_path_buf();
    let host_task = tokio::spawn(async move {
        run_browser_host_with_io(
            &data_dir,
            BridgeProtocolMode::Bifrost,
            ChannelReader::new(in_rx),
            ChannelWriter { tx: out_tx },
            Duration::from_millis(80),
        )
        .await
    });

    // Wait for bridge endpoint file to appear
    let ep_path = bridge_endpoint_file_path(dir.path());
    let mut ep: Option<BridgeEndpointFile> = None;
    for _ in 0..50 {
        if let Ok(raw) = std::fs::read_to_string(&ep_path) {
            if let Ok(parsed) = serde_json::from_str::<BridgeEndpointFile>(&raw) {
                ep = Some(parsed);
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let ep = ep.expect("endpoint file written");

    // 1. Empty TCP connection (EOF immediately)
    {
        let stream = TcpStream::connect(format!("127.0.0.1:{}", ep.port))
            .await
            .unwrap();
        drop(stream);
    }

    // 2. Invalid JSON over TCP
    {
        let mut stream = TcpStream::connect(format!("127.0.0.1:{}", ep.port))
            .await
            .unwrap();
        stream.write_all(b"not-json\n").await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut resp = String::new();
        reader.read_line(&mut resp).await.unwrap();
        let parsed: Value = serde_json::from_str(resp.trim()).unwrap();
        assert!(parsed.get("error").is_some());
    }

    // 3. Unauthorized token over TCP
    {
        let mut stream = TcpStream::connect(format!("127.0.0.1:{}", ep.port))
            .await
            .unwrap();
        stream
            .write_all(b"{\"token\":\"wrong\",\"op\":\"ping\",\"params\":{}}\n")
            .await
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut resp = String::new();
        reader.read_line(&mut resp).await.unwrap();
        let parsed: Value = serde_json::from_str(resp.trim()).unwrap();
        assert_eq!(parsed["error"], "unauthorized");
    }

    // 4. Valid request via ExtensionBridgeClient -> read native frame on stdout, send matching reply on stdin
    let client = ExtensionBridgeClient::load_from(dir.path()).unwrap();
    let in_tx_responder = in_tx.clone();
    let responder = std::thread::spawn(move || {
        let mut out_reader = ChannelReader::new(out_rx);
        let req1 = read_native_message(&mut out_reader).unwrap().expect("req1");
        let id1 = req1["id"].as_str().unwrap().to_string();
        assert_eq!(req1["method"], "ping");
        in_tx_responder
            .send(encode_native_frame(&json!({
                "jsonrpc": "2.0",
                "id": id1,
                "result": {"pong": true}
            })))
            .unwrap();
        // Second request will be intentionally ignored to exercise timeout branch
        let _req2 = read_native_message(&mut out_reader).unwrap();
    });

    let pong = client.call("ping", json!({})).await.unwrap();
    assert_eq!(pong["pong"], true);

    // 5. Request that times out (80ms request_timeout)
    let timeout_err = client.call("slowOp", json!({})).await;
    assert!(timeout_err.is_err());

    responder.join().unwrap();

    // Close stdin -> host shuts down cleanly and removes endpoint file
    drop(in_tx);
    host_task.await.unwrap().unwrap();
    assert!(!ep_path.exists());
}

#[tokio::test]
async fn run_browser_host_with_io_stdout_error_and_codex_multiplexing() {
    // Part A: Failing stdout write returns error to TCP client
    {
        let dir = tempdir().unwrap();
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let data_dir = dir.path().to_path_buf();
        let host_task = tokio::spawn(async move {
            run_browser_host_with_io(
                &data_dir,
                BridgeProtocolMode::Bifrost,
                ChannelReader::new(in_rx),
                FailingWriter,
                Duration::from_millis(80),
            )
            .await
        });
        let ep_path = bridge_endpoint_file_path(dir.path());
        for _ in 0..50 {
            if ep_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let client = ExtensionBridgeClient::load_from(dir.path()).unwrap();
        assert!(client.call("ping", json!({})).await.is_err());
        drop(in_tx);
        host_task.await.unwrap().unwrap();
    }

    // Part B: CodexCompat mode with a live upstream echo script (unix) + non-executable fallback
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        // B1: live upstream script that echoes native messaging frames (`cat`)
        let dir = tempdir().unwrap();
        let upstream_script = dir.path().join("fake-codex-upstream.sh");
        std::fs::write(&upstream_script, "#!/bin/sh\nexec cat\n").unwrap();
        std::fs::set_permissions(&upstream_script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let backup_path = codex_backup_file_path(dir.path());
        std::fs::create_dir_all(backup_path.parent().unwrap()).unwrap();
        std::fs::write(
            &backup_path,
            serde_json::to_string(&CodexBackupRecord {
                original_manifests: HashMap::new(),
                upstream_host_path: Some(upstream_script.display().to_string()),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();

        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
        let data_dir = dir.path().to_path_buf();
        let host_task = tokio::spawn(async move {
            run_browser_host_with_io(
                &data_dir,
                BridgeProtocolMode::CodexCompat,
                ChannelReader::new(in_rx),
                ChannelWriter { tx: out_tx },
                Duration::from_millis(200),
            )
            .await
        });

        let ep_path = bridge_endpoint_file_path(dir.path());
        for _ in 0..50 {
            if ep_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Send a non-Bifrost frame with numeric id on stdin -> forwarded to upstream `cat` -> echoed to stdout!
        in_tx
            .send(encode_native_frame(&json!({"id": 999, "codex": "hello"})))
            .unwrap();
        let echoed = tokio::task::spawn_blocking(move || {
            let mut out_reader = ChannelReader::new(out_rx);
            read_native_message(&mut out_reader).unwrap()
        })
        .await
        .unwrap()
        .expect("echoed upstream frame");
        assert_eq!(echoed["id"], 999);
        assert_eq!(echoed["codex"], "hello");

        drop(in_tx);
        host_task.await.unwrap().unwrap();

        // B2: non-executable upstream path triggers spawn error warning and continues standalone
        let dir2 = tempdir().unwrap();
        let non_exec = dir2.path().join("not-executable");
        std::fs::write(&non_exec, "not a binary").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        let bp2 = codex_backup_file_path(dir2.path());
        std::fs::create_dir_all(bp2.parent().unwrap()).unwrap();
        std::fs::write(
            &bp2,
            serde_json::to_string(&CodexBackupRecord {
                original_manifests: HashMap::new(),
                upstream_host_path: Some(non_exec.display().to_string()),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
        let (in_tx2, in_rx2) = mpsc::channel::<Vec<u8>>();
        let (out_tx2, _out_rx2) = mpsc::channel::<Vec<u8>>();
        drop(in_tx2);
        run_browser_host_with_io(
            dir2.path(),
            BridgeProtocolMode::CodexCompat,
            ChannelReader::new(in_rx2),
            ChannelWriter { tx: out_tx2 },
            Duration::from_millis(50),
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn cdp_session_and_browser_service_over_extension_transport() {
    for mode in [BridgeProtocolMode::Bifrost, BridgeProtocolMode::CodexCompat] {
        let dir = tempdir().unwrap();
        let (_port, _handle) = spawn_mock_extension_bridge(dir.path(), mode).await;

        // Direct CdpSession::from_extension_bridge tests
        let client = ExtensionBridgeClient::load_from(dir.path()).unwrap();
        let mut ext_session = CdpSession::from_extension_bridge(client, 101);
        assert!(ext_session.is_extension_transport());
        assert_eq!(
            ext_session
                .drain_events(Duration::from_millis(10))
                .await
                .unwrap(),
            0
        );
        // Navigate on extension transport exercises readyState polling loop + sleep
        let nav_load = ext_session
            .navigate("https://example.com/ext", "load", 2000)
            .await
            .unwrap();
        assert_eq!(nav_load["loaded"], true);
        assert_eq!(nav_load["ready_state"], "complete");

        let nav_none = ext_session
            .navigate("https://example.com/ext2", "none", 500)
            .await
            .unwrap();
        assert_eq!(nav_none["loaded"], false);

        // BrowserService end-to-end with extension bridge auto-discovery
        let service = BrowserService::new(AbortSwitch::new());
        let cfg = AutomationConfig::default();

        let status = service
            .execute_command(
                "status",
                &json!({}),
                AutomationScope::Observe,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(status["connected"], true);
        let expected_mode = match mode {
            BridgeProtocolMode::Bifrost => "bifrost_extension",
            BridgeProtocolMode::CodexCompat => "codex_extension",
        };
        assert_eq!(status["connection_mode"], expected_mode);
        assert_eq!(status["open_tabs"], 1);

        let tabs = service
            .execute_command(
                "tabs",
                &json!({}),
                AutomationScope::Observe,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(tabs["tabs"][0]["id"], "101");

        let opened = service
            .execute_command(
                "open_tab",
                &json!({"url": "https://example.com/created"}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(opened["id"], "102");

        let eval = service
            .execute_command(
                "eval",
                &json!({"expression": "1+1"}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(eval["result"], "ext-ok");

        // close_tab with invalid non-numeric tab_id errors, valid numeric succeeds
        assert!(service
            .execute_command(
                "close_tab",
                &json!({"tab_id": "not-a-number"}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .is_err());
        service
            .execute_command(
                "close_tab",
                &json!({"tab_id": "101"}),
                AutomationScope::Control,
                &cfg,
                dir.path(),
                None,
            )
            .await
            .unwrap();
    }

    // Explicit extension:// endpoint when no bridge file exists returns error on tabs/open_tab/close_tab
    let empty_dir = tempdir().unwrap();
    let service = BrowserService::new(AbortSwitch::new());
    let cfg = AutomationConfig::default();
    for (op, args) in [
        ("tabs", json!({"endpoint": "extension://bifrost_extension"})),
        (
            "open_tab",
            json!({"endpoint": "extension://bifrost_extension", "url": "https://example.com"}),
        ),
        (
            "close_tab",
            json!({"endpoint": "extension://bifrost_extension", "tab_id": "1"}),
        ),
    ] {
        assert!(service
            .execute_command(
                op,
                &args,
                AutomationScope::Control,
                &cfg,
                empty_dir.path(),
                None
            )
            .await
            .is_err());
    }
}

#[test]
fn cdp_push_event_extraction_and_activate_tab_wire_translation() {
    // RPC reply with id must not be treated as a push event
    assert!(extract_cdp_push_event(
        &json!({"id": "1", "method": "Page.loadEventFired", "tabId": 5})
    )
    .is_none());
    // Missing method or tabId returns None
    assert!(extract_cdp_push_event(&json!({"event": "cdpEvent", "tabId": 5})).is_none());
    assert!(
        extract_cdp_push_event(&json!({"event": "cdpEvent", "method": "Page.loadEventFired"}))
            .is_none()
    );

    // Bifrost cdpEvent with numeric and string tabId
    let (tid1, ev1) = extract_cdp_push_event(&json!({
        "event": "cdpEvent",
        "tabId": 42,
        "method": "Runtime.consoleAPICalled",
        "params": { "type": "error", "args": [{ "value": "boom" }] }
    }))
    .unwrap();
    assert_eq!(tid1, 42);
    assert_eq!(ev1["method"], "Runtime.consoleAPICalled");
    assert_eq!(ev1["params"]["type"], "error");

    let (tid2, ev2) = extract_cdp_push_event(&json!({
        "method": "Page.loadEventFired",
        "params": { "tabId": "77" }
    }))
    .unwrap();
    assert_eq!(tid2, 77);
    assert_eq!(ev2["method"], "Page.loadEventFired");

    // Codex extension onCDPEvent notification shape
    let (tid3, ev3) = extract_cdp_push_event(&json!({
        "jsonrpc": "2.0",
        "method": "onCDPEvent",
        "params": {
            "source": { "tabId": 88 },
            "method": "Network.responseReceived",
            "params": { "requestId": "r1", "response": { "url": "https://example.com", "status": 200 } }
        }
    }))
    .unwrap();
    assert_eq!(tid3, 88);
    assert_eq!(ev3["method"], "Network.responseReceived");
    assert_eq!(ev3["params"]["requestId"], "r1");
    assert!(extract_cdp_push_event(&json!({
        "jsonrpc": "2.0",
        "method": "onCDPEvent",
        "params": { "source": {}, "method": "Page.loadEventFired" }
    }))
    .is_none());

    // activateTab wire translation in both Bifrost and CodexCompat modes
    let act_b = build_extension_wire_request(
        BridgeProtocolMode::Bifrost,
        "w10",
        "activateTab",
        &json!({ "tabId": 12 }),
        "s",
        "t",
    );
    assert_eq!(act_b["method"], "activateTab");
    assert_eq!(act_b["params"]["tabId"], 12);

    let act_c = build_extension_wire_request(
        BridgeProtocolMode::CodexCompat,
        "w11",
        "activateTab",
        &json!({ "tabId": 12 }),
        "s",
        "t",
    );
    assert_eq!(act_c["method"], "executeCdp");
    assert_eq!(act_c["params"]["target"]["tabId"], 12);
    assert_eq!(act_c["params"]["method"], "Page.bringToFront");
    assert_eq!(act_c["params"]["commandParams"], json!({}));
    assert!(act_c["params"].get("params").is_none());
}

#[tokio::test]
async fn browser_host_streams_cdp_events_caps_buffer_and_drains_in_both_modes() {
    // Part 1: Bifrost mode — host buffers pushed cdpEvents (capped at MAX_HOST_TAB_EVENTS)
    // and forwards drainEvents to extension when host buffer is empty.
    {
        let dir = tempdir().unwrap();
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();
        let data_dir = dir.path().to_path_buf();
        let host_task = tokio::spawn(async move {
            run_browser_host_with_io(
                &data_dir,
                BridgeProtocolMode::Bifrost,
                ChannelReader::new(in_rx),
                ChannelWriter { tx: out_tx },
                Duration::from_millis(300),
            )
            .await
        });

        let ep_path = bridge_endpoint_file_path(dir.path());
        for _ in 0..50 {
            if ep_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Push MAX_HOST_TAB_EVENTS + 5 cdpEvent frames for tab 7
        for i in 0..(MAX_HOST_TAB_EVENTS + 5) {
            in_tx
                .send(encode_native_frame(&json!({
                    "event": "cdpEvent",
                    "tabId": 7,
                    "method": "Runtime.consoleAPICalled",
                    "params": { "type": "log", "args": [{ "value": format!("ev-{i}") }] }
                })))
                .unwrap();
        }
        // Give reader thread a moment to ingest all frames
        tokio::time::sleep(Duration::from_millis(60)).await;

        let client = ExtensionBridgeClient::load_from(dir.path()).unwrap();
        let drained = client
            .call("drainEvents", json!({ "tabId": 7 }))
            .await
            .unwrap();
        let evs = drained["events"].as_array().unwrap();
        assert_eq!(evs.len(), MAX_HOST_TAB_EVENTS);
        assert_eq!(evs.first().unwrap()["params"]["args"][0]["value"], "ev-5");
        assert_eq!(
            evs.last().unwrap()["params"]["args"][0]["value"],
            format!("ev-{}", MAX_HOST_TAB_EVENTS + 4)
        );

        // Second drainEvents (host buffer now empty) forwards to extension in Bifrost mode
        let in_tx_resp = in_tx.clone();
        let responder = std::thread::spawn(move || {
            let mut out_reader = ChannelReader::new(out_rx);
            let req = read_native_message(&mut out_reader)
                .unwrap()
                .expect("drain req");
            assert_eq!(req["method"], "drainEvents");
            let id = req["id"].as_str().unwrap().to_string();
            in_tx_resp
                .send(encode_native_frame(&json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "events": [{ "method": "Page.loadEventFired", "params": {} }] }
                })))
                .unwrap();
        });
        let ext_drained = client
            .call("drainEvents", json!({ "tabId": 7 }))
            .await
            .unwrap();
        assert_eq!(ext_drained["events"][0]["method"], "Page.loadEventFired");
        responder.join().unwrap();

        drop(in_tx);
        host_task.await.unwrap().unwrap();
    }

    // Part 2: CodexCompat mode — empty drainEvents returns [] gracefully without forwarding
    {
        let dir = tempdir().unwrap();
        let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
        let (out_tx, _out_rx) = mpsc::channel::<Vec<u8>>();
        let data_dir = dir.path().to_path_buf();
        let host_task = tokio::spawn(async move {
            run_browser_host_with_io(
                &data_dir,
                BridgeProtocolMode::CodexCompat,
                ChannelReader::new(in_rx),
                ChannelWriter { tx: out_tx },
                Duration::from_millis(200),
            )
            .await
        });

        let ep_path = bridge_endpoint_file_path(dir.path());
        for _ in 0..50 {
            if ep_path.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let client = ExtensionBridgeClient::load_from(dir.path()).unwrap();
        let empty = client
            .call("drainEvents", json!({ "tabId": 99 }))
            .await
            .unwrap();
        assert_eq!(empty["events"].as_array().unwrap().len(), 0);

        drop(in_tx);
        host_task.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn extension_cdp_session_drains_real_events_for_navigate_console_state_downloads_and_activate(
) {
    let dir = tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    write_endpoint_file(dir.path(), port, "tok-stream", BridgeProtocolMode::Bifrost).await;

    let queue = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<Value>::new()));
    let activated_tabs = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<i64>::new()));
    let finalized_tabs = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<i64>::new()));
    let q_srv = queue.clone();
    let act_srv = activated_tabs.clone();
    let fin_srv = finalized_tabs.clone();

    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let q = q_srv.clone();
            let act = act_srv.clone();
            let fin = fin_srv.clone();
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                let req: Value = serde_json::from_str(line.trim()).unwrap();
                let op = req["op"].as_str().unwrap_or("");
                let params = &req["params"];
                let resp = match op {
                    "ping" => json!({"result": {"ok": true}}),
                    "listTabs" => json!({"result": {"tabs": [
                        {"id": 201, "title": "Stream Tab", "url": "https://example.com/stream"}
                    ]}}),
                    "activateTab" => {
                        act.lock().push(params["tabId"].as_i64().unwrap_or(0));
                        json!({"result": {"activated": "201", "windowId": 1}})
                    }
                    "finalizeTabs" => {
                        let ids: Vec<i64> = params["tabIds"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_i64)
                            .collect();
                        fin.lock().extend(ids.iter().copied());
                        let closed: Vec<String> = ids.iter().map(|n| n.to_string()).collect();
                        json!({"result": {"closed": closed, "count": ids.len()}})
                    }
                    "drainEvents" => {
                        let evs: Vec<Value> = q.lock().drain(..).collect();
                        json!({"result": {"events": evs}})
                    }
                    "executeCdp" => {
                        let method = params["method"].as_str().unwrap_or("");
                        if method == "Page.navigate" {
                            let mut guard = q.lock();
                            guard.push(json!({
                                "method": "Runtime.consoleAPICalled",
                                "params": { "type": "error", "args": [{ "value": "ext console err" }] }
                            }));
                            guard.push(json!({
                                "method": "Browser.downloadWillBegin",
                                "params": { "guid": "ext-dl-1", "url": "https://example.com/a.csv", "suggestedFilename": "a.csv" }
                            }));
                            guard.push(json!({
                                "method": "Browser.downloadProgress",
                                "params": { "guid": "ext-dl-1", "state": "completed" }
                            }));
                            guard.push(json!({ "method": "Page.loadEventFired", "params": {} }));
                            json!({"result": {"frameId": "ext-f", "loaderId": "ext-l"}})
                        } else if method == "Accessibility.getFullAXTree" {
                            json!({"result": {"nodes": [
                                {"nodeId": "1", "role": {"value": "RootWebArea"}, "name": {"value": "Stream"}}
                            ]}})
                        } else {
                            json!({"result": {}})
                        }
                    }
                    _ => json!({"error": "unknown"}),
                };
                let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
            });
        }
    });

    let service = BrowserService::new(AbortSwitch::new());
    let cfg = AutomationConfig::default();

    // navigate receives Page.loadEventFired + console error + download events via drainEvents!
    let nav = service
        .execute_command(
            "navigate",
            &json!({"url": "https://example.com/stream", "wait_until": "load"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(nav["result"]["loaded"], true);
    assert_eq!(nav["result"]["console_error_count"], 1);

    // Queue a pending dialog before calling `state` -> state sees pending_dialog via drainEvents!
    queue.lock().push(json!({
        "method": "Page.javascriptDialogOpening",
        "params": { "type": "alert", "message": "Hello from ext" }
    }));
    let st = service
        .execute_command(
            "state",
            &json!({"include_bounds": false}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(st["pending_dialog"]["message"], "Hello from ext");
    assert_eq!(st["console_error_count"], 1);

    // console returns streamed messages & downloads
    let con = service
        .execute_command(
            "console",
            &json!({"level": "error"}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(con["messages"][0]["text"], "ext console err");
    assert_eq!(con["downloads"][0]["guid"], "ext-dl-1");

    // downloads returns completed download over extension transport (including wait_ms branch)
    queue.lock().push(json!({
        "method": "Browser.downloadWillBegin",
        "params": { "guid": "ext-dl-2", "url": "https://example.com/b.csv", "suggestedFilename": "b.csv" }
    }));
    let q_later = queue.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        q_later.lock().push(json!({
            "method": "Browser.downloadProgress",
            "params": { "guid": "ext-dl-2", "state": "completed" }
        }));
    });
    let dl = service
        .execute_command(
            "downloads",
            &json!({"wait_ms": 500}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(dl["downloads"].as_array().unwrap().len(), 2);
    assert_eq!(dl["downloads"][1]["state"], "completed");

    // activate_tab invokes activateTab on extension bridge!
    let act = service
        .execute_command(
            "activate_tab",
            &json!({"tab_id": "201"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(act["activated"], true);
    assert_eq!(*activated_tabs.lock(), vec![201]);

    // wait_for_response drains Network.responseReceived over extension transport!
    let q_net = queue.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        q_net.lock().push(json!({
            "method": "Network.responseReceived",
            "params": {
                "requestId": "ext-req-1",
                "response": { "url": "https://example.com/api/ext", "status": 200, "mimeType": "application/json" }
            }
        }));
    });
    let wr = service
        .execute_command(
            "wait_for_response",
            &json!({"url_pattern": "/api/ext", "status": 200, "timeout_ms": 500}),
            AutomationScope::Observe,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(wr["matched"], true);
    assert_eq!(wr["response"]["request_id"], "ext-req-1");

    // claim_tab + finalize_tabs invokes finalizeTabs over extension bridge!
    service
        .execute_command(
            "claim_tab",
            &json!({"tab_id": "201"}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    let fin = service
        .execute_command(
            "finalize_tabs",
            &json!({}),
            AutomationScope::Control,
            &cfg,
            dir.path(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(fin["count"], 1);
    assert_eq!(*finalized_tabs.lock(), vec![201]);
}

#[derive(Default)]
struct MockNativeHostRegistry {
    entries: parking_lot::Mutex<HashMap<String, String>>,
    fail_write_subkey: parking_lot::Mutex<Option<String>>,
    fail_read_subkey: parking_lot::Mutex<Option<String>>,
    corrupt_read_value: parking_lot::Mutex<Option<(String, String)>>,
}

impl MockNativeHostRegistry {
    fn get(&self, subkey: &str) -> Option<String> {
        self.entries.lock().get(subkey).cloned()
    }

    fn set(&self, subkey: &str, value: &str) {
        self.entries
            .lock()
            .insert(subkey.to_string(), value.to_string());
    }

    fn remove(&self, subkey: &str) {
        self.entries.lock().remove(subkey);
    }
}

impl NativeHostRegistry for MockNativeHostRegistry {
    fn read_default_value(&self, subkey: &str) -> crate::config::Result<Option<String>> {
        if self.fail_read_subkey.lock().as_deref() == Some(subkey) {
            return Err(crate::config::AutomationError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "mock registry read error",
            )));
        }
        if let Some((target_key, fake_val)) = self.corrupt_read_value.lock().as_ref() {
            if target_key == subkey {
                return Ok(Some(fake_val.clone()));
            }
        }
        Ok(self.entries.lock().get(subkey).cloned())
    }

    fn write_default_value(&self, subkey: &str, value: &str) -> crate::config::Result<()> {
        if self.fail_write_subkey.lock().as_deref() == Some(subkey) {
            return Err(crate::config::AutomationError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "mock registry write error",
            )));
        }
        self.entries
            .lock()
            .insert(subkey.to_string(), value.to_string());
        Ok(())
    }

    fn delete_key(&self, subkey: &str) -> crate::config::Result<bool> {
        Ok(self.entries.lock().remove(subkey).is_some())
    }
}

#[tokio::test]
async fn windows_native_host_registry_install_verify_uninstall_and_errors() {
    assert_eq!(
        windows_native_host_registry_subkey("edge", BIFROST_NATIVE_HOST_NAME).as_deref(),
        Some(r"Software\Microsoft\Edge\NativeMessagingHosts\com.bifrost.browserhost")
    );
    assert_eq!(
        windows_native_host_registry_subkey("CHROME", BIFROST_NATIVE_HOST_NAME).as_deref(),
        Some(r"Software\Google\Chrome\NativeMessagingHosts\com.bifrost.browserhost")
    );
    assert_eq!(
        windows_native_host_registry_subkey("test", BIFROST_NATIVE_HOST_NAME),
        None
    );

    let dir = tempdir().unwrap();
    let chrome_root = dir.path().join("Chrome").join("User Data");
    let edge_root = dir.path().join("Edge").join("User Data");
    std::fs::create_dir_all(&chrome_root).unwrap();
    std::fs::create_dir_all(&edge_root).unwrap();
    let chrome_hosts = chrome_root.join("NativeMessagingHosts");
    let edge_hosts = edge_root.join("NativeMessagingHosts");
    let host_dirs = vec![
        ("chrome".to_string(), chrome_hosts.clone()),
        ("edge".to_string(), edge_hosts.clone()),
    ];

    let chrome_manifest = chrome_hosts.join(format!("{BIFROST_NATIVE_HOST_NAME}.json"));
    let edge_manifest = edge_hosts.join(format!("{BIFROST_NATIVE_HOST_NAME}.json"));
    let chrome_key = r"Software\Google\Chrome\NativeMessagingHosts\com.bifrost.browserhost";
    let edge_key = r"Software\Microsoft\Edge\NativeMessagingHosts\com.bifrost.browserhost";

    assert!(paths_equivalent_for_registry(
        &format!(
            "\"{}\"",
            chrome_manifest.display().to_string().replace('\\', "/")
        ),
        &chrome_manifest
    ));
    assert!(!paths_equivalent_for_registry("   ", &chrome_manifest));
    assert!(!paths_equivalent_for_registry(
        "/wrong/path.json",
        &chrome_manifest
    ));

    let reg = MockNativeHostRegistry::default();
    extract_bifrost_extension(dir.path()).unwrap();

    // Bug regression: writing ONLY JSON manifest without Windows registry keys must NOT report registered!
    std::fs::create_dir_all(&edge_hosts).unwrap();
    std::fs::write(&edge_manifest, "{}").unwrap();
    let st_json_only =
        probe_extension_bridge_status_with_dirs_and_registry(dir.path(), &host_dirs, Some(&reg))
            .await;
    assert!(!st_json_only.bifrost_native_host_registered);

    // Registry pointing to a different/stale path must also report NOT registered!
    reg.set(edge_key, r"C:\stale\com.bifrost.browserhost.json");
    let st_wrong_reg =
        probe_extension_bridge_status_with_dirs_and_registry(dir.path(), &host_dirs, Some(&reg))
            .await;
    assert!(!st_wrong_reg.bifrost_native_host_registered);

    // Full install writes both manifests AND both Edge & Chrome HKCU registry keys.
    let fake_exe = dir.path().join("bifrost.exe");
    let written =
        install_bifrost_native_host_in_with_registry(dir.path(), &fake_exe, &host_dirs, Some(&reg))
            .expect("install with mock registry");
    assert_eq!(written.len(), 2);
    assert_eq!(
        reg.get(chrome_key).as_deref(),
        Some(chrome_manifest.display().to_string().as_str())
    );
    assert_eq!(
        reg.get(edge_key).as_deref(),
        Some(edge_manifest.display().to_string().as_str())
    );

    let st_ok =
        probe_extension_bridge_status_with_dirs_and_registry(dir.path(), &host_dirs, Some(&reg))
            .await;
    assert!(st_ok.bifrost_native_host_registered);

    // Registry key present while manifest JSON files are deleted must report NOT registered!
    std::fs::remove_file(&chrome_manifest).unwrap();
    std::fs::remove_file(&edge_manifest).unwrap();
    let st_reg_only =
        probe_extension_bridge_status_with_dirs_and_registry(dir.path(), &host_dirs, Some(&reg))
            .await;
    assert!(!st_reg_only.bifrost_native_host_registered);

    // Reinstall, then uninstall removes both manifests and both registry keys.
    install_bifrost_native_host_in_with_registry(dir.path(), &fake_exe, &host_dirs, Some(&reg))
        .unwrap();
    let removed = uninstall_bifrost_native_host_in_with_registry(&host_dirs, Some(&reg)).unwrap();
    assert_eq!(removed, 4); // 2 files + 2 registry keys
    assert!(!chrome_manifest.exists());
    assert!(!edge_manifest.exists());
    assert!(reg.get(chrome_key).is_none());
    assert!(reg.get(edge_key).is_none());

    // Registry write failure propagates clear error.
    *reg.fail_write_subkey.lock() = Some(edge_key.to_string());
    let write_err =
        install_bifrost_native_host_in_with_registry(dir.path(), &fake_exe, &host_dirs, Some(&reg))
            .unwrap_err();
    assert!(write_err.to_string().contains("HKCU\\"));
    assert!(write_err.to_string().contains("Edge"));
    *reg.fail_write_subkey.lock() = None;

    // Registry read-back failure propagates error.
    *reg.fail_read_subkey.lock() = Some(chrome_key.to_string());
    let read_err =
        install_bifrost_native_host_in_with_registry(dir.path(), &fake_exe, &host_dirs, Some(&reg))
            .unwrap_err();
    assert!(read_err.to_string().contains("failed to verify"));
    *reg.fail_read_subkey.lock() = None;

    // Registry read-back mismatch propagates verification error.
    *reg.corrupt_read_value.lock() =
        Some((edge_key.to_string(), r"C:\wrong\host.json".to_string()));
    let mismatch_err =
        install_bifrost_native_host_in_with_registry(dir.path(), &fake_exe, &host_dirs, Some(&reg))
            .unwrap_err();
    assert!(mismatch_err.to_string().contains("verification failed"));
    *reg.corrupt_read_value.lock() = None;
}

#[tokio::test]
async fn windows_codex_compat_registry_backup_override_idempotency_and_restore() {
    let dir = tempdir().unwrap();
    let chrome_root = dir.path().join("Chrome").join("User Data");
    let edge_root = dir.path().join("Edge").join("User Data");
    std::fs::create_dir_all(&chrome_root).unwrap();
    std::fs::create_dir_all(&edge_root).unwrap();
    let chrome_hosts = chrome_root.join("NativeMessagingHosts");
    let edge_hosts = edge_root.join("NativeMessagingHosts");
    let host_dirs = vec![
        ("chrome".to_string(), chrome_hosts.clone()),
        ("edge".to_string(), edge_hosts.clone()),
    ];

    let chrome_codex_key = r"Software\Google\Chrome\NativeMessagingHosts\com.openai.codexextension";
    let edge_codex_key = r"Software\Microsoft\Edge\NativeMessagingHosts\com.openai.codexextension";

    // Seed an external Codex manifest referenced ONLY via Edge's Windows registry key.
    let external_dir = dir.path().join("ExternalCodex");
    std::fs::create_dir_all(&external_dir).unwrap();
    let external_codex_manifest = external_dir.join("com.openai.codexextension.json");
    let upstream_bin = r"C:\Program Files\OpenAI\Codex\codex-host.exe";
    std::fs::write(
        &external_codex_manifest,
        json!({
            "name": CODEX_NATIVE_HOST_NAME,
            "path": upstream_bin,
            "type": "stdio",
            "allowed_origins": ["chrome-extension://odlomjlbamekndcpllcnffbgeohgkmjh/"]
        })
        .to_string(),
    )
    .unwrap();

    let reg = MockNativeHostRegistry::default();
    assert!(!detect_codex_extension_host_in_with_registry(
        &[],
        Some(&reg)
    ));

    reg.set(
        edge_codex_key,
        &external_codex_manifest.display().to_string(),
    );
    assert!(detect_codex_extension_host_in_with_registry(
        &[],
        Some(&reg)
    ));

    // Enable Codex compat bridge: backs up Edge's original registry value + upstream_host_path,
    // records Chrome as None, writes manifests & updates both registry keys.
    let fake_exe = dir.path().join("bifrost.exe");
    let written =
        enable_codex_compat_bridge_in_with_registry(dir.path(), &fake_exe, &host_dirs, Some(&reg))
            .expect("enable codex compat with registry");
    assert_eq!(written.len(), 2);

    let chrome_compat_manifest = chrome_hosts.join(format!("{CODEX_NATIVE_HOST_NAME}.json"));
    let edge_compat_manifest = edge_hosts.join(format!("{CODEX_NATIVE_HOST_NAME}.json"));
    assert_eq!(
        reg.get(chrome_codex_key).as_deref(),
        Some(chrome_compat_manifest.display().to_string().as_str())
    );
    assert_eq!(
        reg.get(edge_codex_key).as_deref(),
        Some(edge_compat_manifest.display().to_string().as_str())
    );

    let backup_raw = std::fs::read_to_string(codex_backup_file_path(dir.path())).unwrap();
    let backup: CodexBackupRecord = serde_json::from_str(&backup_raw).unwrap();
    assert_eq!(backup.upstream_host_path.as_deref(), Some(upstream_bin));
    assert_eq!(
        backup
            .original_registry_values
            .get(edge_codex_key)
            .and_then(|v| v.as_deref()),
        Some(external_codex_manifest.display().to_string().as_str())
    );
    assert_eq!(
        backup.original_registry_values.get(chrome_codex_key),
        Some(&None)
    );

    // Status probe confirms codex_compat_enabled requires BOTH manifest and matching registry key.
    let st_enabled =
        probe_extension_bridge_status_with_dirs_and_registry(dir.path(), &host_dirs, Some(&reg))
            .await;
    assert!(st_enabled.codex_compat_enabled);

    // Calling enable a second time must be idempotent and NOT clobber backed-up original registry values.
    enable_codex_compat_bridge_in_with_registry(dir.path(), &fake_exe, &host_dirs, Some(&reg))
        .unwrap();
    let backup2: CodexBackupRecord =
        serde_json::from_str(&std::fs::read_to_string(codex_backup_file_path(dir.path())).unwrap())
            .unwrap();
    assert_eq!(
        backup2
            .original_registry_values
            .get(edge_codex_key)
            .and_then(|v| v.as_deref()),
        Some(external_codex_manifest.display().to_string().as_str())
    );

    // Restore: Edge registry key returns to external_codex_manifest; Chrome key is deleted!
    let restored =
        restore_codex_native_host_in_with_registry(dir.path(), &host_dirs, Some(&reg)).unwrap();
    assert!(restored >= 2);
    assert_eq!(
        reg.get(edge_codex_key).as_deref(),
        Some(external_codex_manifest.display().to_string().as_str())
    );
    assert!(reg.get(chrome_codex_key).is_none());
    assert!(!chrome_compat_manifest.exists());
    assert!(!edge_compat_manifest.exists());
    assert!(!codex_backup_file_path(dir.path()).exists());

    let st_restored =
        probe_extension_bridge_status_with_dirs_and_registry(dir.path(), &host_dirs, Some(&reg))
            .await;
    assert!(!st_restored.codex_compat_enabled);

    // Fallback cleanup without backup file: removing backup still cleans Bifrost compat registry keys.
    reg.remove(edge_codex_key);
    enable_codex_compat_bridge_in_with_registry(dir.path(), &fake_exe, &host_dirs, Some(&reg))
        .unwrap();
    std::fs::remove_file(codex_backup_file_path(dir.path())).unwrap();
    let cleaned =
        restore_codex_native_host_in_with_registry(dir.path(), &host_dirs, Some(&reg)).unwrap();
    assert!(cleaned >= 2);
    assert!(reg.get(chrome_codex_key).is_none());
    assert!(reg.get(edge_codex_key).is_none());

    // Without backup, restore must NOT touch an existing non-Bifrost Codex manifest or its registry key.
    let native_codex_file = edge_hosts.join(format!("{CODEX_NATIVE_HOST_NAME}.json"));
    let native_codex_body = json!({
        "name": CODEX_NATIVE_HOST_NAME,
        "path": upstream_bin,
        "type": "stdio"
    })
    .to_string();
    std::fs::write(&native_codex_file, &native_codex_body).unwrap();
    reg.set(edge_codex_key, &native_codex_file.display().to_string());
    let untouched =
        restore_codex_native_host_in_with_registry(dir.path(), &host_dirs, Some(&reg)).unwrap();
    assert_eq!(untouched, 0);
    assert!(native_codex_file.exists());
    assert_eq!(
        reg.get(edge_codex_key).as_deref(),
        Some(native_codex_file.display().to_string().as_str())
    );
}

#[cfg(target_os = "windows")]
#[test]
fn windows_hkcu_registry_real_roundtrip_on_isolated_test_key() {
    use crate::browser::extension::WindowsHkcuRegistry;
    let reg = WindowsHkcuRegistry;
    let subkey = format!(
        r"Software\Bifrost\TestNativeMessagingHosts\{}",
        uuid::Uuid::new_v4()
    );
    let expected = r"C:\Temp\com.bifrost.browserhost.json";

    assert_eq!(reg.read_default_value(&subkey).unwrap(), None);
    reg.write_default_value(&subkey, expected).unwrap();
    assert_eq!(
        reg.read_default_value(&subkey).unwrap().as_deref(),
        Some(expected)
    );
    assert!(reg.delete_key(&subkey).unwrap());
    assert!(!reg.delete_key(&subkey).unwrap());
    assert_eq!(reg.read_default_value(&subkey).unwrap(), None);
}
