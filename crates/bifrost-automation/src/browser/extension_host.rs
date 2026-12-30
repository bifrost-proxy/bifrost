use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

use crate::browser::cdp::is_extension_session_broken_error_msg;
use crate::browser::extension::{
    bridge_endpoint_file_path, build_extension_wire_request, codex_backup_file_path,
    load_or_create_host_session_id, read_native_message, write_native_message,
    write_native_message_with_limit, BridgeEndpointFile, BridgeProtocolMode, CodexBackupRecord,
    MAX_BRIDGE_CALL_TIMEOUT, MAX_HOST_TAB_EVENTS, MAX_NATIVE_READ_BYTES, MIN_BRIDGE_CALL_TIMEOUT,
};
use crate::config::{AutomationError, Result};

/// Returns true when a CDP command is suspended by Chrome when a modal JS dialog opens,
/// matching the WebSocket early-release set in `cdp.rs`.
pub(crate) fn is_dialog_sensitive_cdp_method(method: &str) -> bool {
    matches!(
        method,
        "Input.dispatchMouseEvent"
            | "Input.dispatchKeyEvent"
            | "Runtime.evaluate"
            | "Runtime.callFunctionOn"
    )
}

pub(crate) fn write_bridge_endpoint_atomic(
    ep_path: &Path,
    info: &BridgeEndpointFile,
) -> Result<()> {
    if let Some(parent) = ep_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".browser-host.{}.{}.{}.tmp",
        info.pid,
        info.port,
        uuid::Uuid::new_v4()
    );
    let tmp_path = ep_path.with_file_name(tmp_name);
    let serialized = serde_json::to_string_pretty(info)?;
    std::fs::write(&tmp_path, serialized)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o600));
    }
    if let Err(err) = std::fs::rename(&tmp_path, ep_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(AutomationError::Io(err));
    }
    Ok(())
}

/// Removes `browser-host.json` on shutdown only when it still belongs to this host instance
/// (matching `pid`, `token`, and `port`), preventing Chrome and Edge dual-host exits from
/// deleting the other active browser's endpoint file.
pub(crate) fn remove_bridge_endpoint_if_owned(
    ep_path: &Path,
    expected_pid: u32,
    expected_token: &str,
    expected_port: u16,
) -> bool {
    let Ok(raw) = std::fs::read_to_string(ep_path) else {
        return false;
    };
    let Ok(current) = serde_json::from_str::<BridgeEndpointFile>(&raw) else {
        return false;
    };
    if current.pid == expected_pid
        && current.token == expected_token
        && current.port == expected_port
    {
        std::fs::remove_file(ep_path).is_ok()
    } else {
        debug!(
            expected_pid,
            expected_port,
            actual_pid = current.pid,
            actual_port = current.port,
            "skipping browser-host.json cleanup because another active host owns it"
        );
        false
    }
}

pub(crate) fn resolve_host_request_timeout(req: &Value, default_timeout: Duration) -> Duration {
    let Some(ms) = req.get("timeout_ms").and_then(Value::as_u64) else {
        return default_timeout;
    };
    let min_ms = MIN_BRIDGE_CALL_TIMEOUT.as_millis() as u64;
    let max_ms = MAX_BRIDGE_CALL_TIMEOUT.as_millis() as u64;
    let clamped = ms.clamp(min_ms, max_ms);
    // Leave a small margin below the client's TCP read timeout so structured host timeout
    // errors arrive before the client drops the socket.
    let adjusted = if clamped > 1_000 {
        clamped.saturating_sub(500)
    } else {
        clamped
    };
    Duration::from_millis(adjusted)
}

/// Runs the Chrome Native Messaging stdio host process (`bifrost remote browser-host`).
/// Exposes an authenticated loopback TCP bridge in `<data_dir>/run/browser-host.json`
/// and (in `CodexCompat` mode) transparently multiplexes with an upstream `ChatGPT for Chrome`
/// binary if one was backed up, so Codex itself keeps working seamlessly.
pub async fn run_browser_host_stdio(data_dir: &Path, mode: BridgeProtocolMode) -> Result<()> {
    run_browser_host_with_io(
        data_dir,
        mode,
        io::stdin(),
        io::stdout(),
        Duration::from_secs(14),
    )
    .await
}

pub(crate) fn extract_cdp_push_event(msg: &Value) -> Option<(i64, Value)> {
    if msg.get("id").is_some() {
        return None;
    }
    let parse_tab_id = |v: &Value| {
        v.as_i64()
            .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
    };
    if msg.get("method").and_then(Value::as_str) == Some("onCDPEvent") {
        let inner = msg.get("params")?;
        let tab_id = inner
            .pointer("/source/tabId")
            .or_else(|| inner.get("tabId"))
            .and_then(parse_tab_id)?;
        let cdp_method = inner.get("method").and_then(Value::as_str)?;
        let cdp_params = inner.get("params").cloned().unwrap_or_else(|| json!({}));
        return Some((
            tab_id,
            json!({ "method": cdp_method, "params": cdp_params }),
        ));
    }
    let is_cdp_event = msg.get("event").and_then(Value::as_str) == Some("cdpEvent");
    let method = msg.get("method").and_then(Value::as_str)?;
    let tab_id = msg
        .get("tabId")
        .or_else(|| {
            (!is_cdp_event)
                .then(|| msg.pointer("/params/tabId"))
                .flatten()
        })
        .and_then(parse_tab_id)?;
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
    Some((tab_id, json!({ "method": method, "params": params })))
}

fn push_host_tab_event(buffers: &Mutex<HashMap<i64, VecDeque<Value>>>, tab_id: i64, event: Value) {
    let mut guard = buffers.lock();
    let queue = guard.entry(tab_id).or_default();
    if queue.len() >= MAX_HOST_TAB_EVENTS {
        queue.pop_front();
    }
    queue.push_back(event);
}

fn release_pending_dialog_waiters(
    pending: &Mutex<HashMap<String, oneshot::Sender<Value>>>,
    dialog_sensitive: &Mutex<HashMap<String, i64>>,
    tab_id: i64,
    dialog_params: &Value,
) {
    let matching_ids: Vec<String> = {
        let mut guard = dialog_sensitive.lock();
        let ids: Vec<String> = guard
            .iter()
            .filter(|&(_, &tid)| tid == tab_id)
            .map(|(wire_id, _)| wire_id.clone())
            .collect();
        for id in &ids {
            guard.remove(id);
        }
        ids
    };
    if matching_ids.is_empty() {
        return;
    }
    let mut pend = pending.lock();
    for wire_id in matching_ids {
        if let Some(tx) = pend.remove(&wire_id) {
            let _ = tx.send(json!({
                "jsonrpc": "2.0",
                "id": wire_id,
                "result": {
                    "__bifrost_dialog_opened": dialog_params.clone(),
                },
            }));
        }
    }
}

pub(crate) fn forward_to_upstream_or_clear<W: Write>(
    upstream_stdin: &Mutex<Option<W>>,
    msg: &Value,
) -> bool {
    let mut guard = upstream_stdin.lock();
    if let Some(ref mut up_in) = *guard {
        match write_native_message_with_limit(up_in, msg, MAX_NATIVE_READ_BYTES) {
            Ok(()) => true,
            Err(err) => {
                warn!(error = %err, "upstream codex native host pipe failed; switching to standalone heartbeat");
                *guard = None;
                false
            }
        }
    } else {
        false
    }
}

pub(crate) async fn run_browser_host_with_io<R, W>(
    data_dir: &Path,
    mode: BridgeProtocolMode,
    mut stdin: R,
    stdout: W,
    request_timeout: Duration,
) -> Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let token = uuid::Uuid::new_v4().to_string();
    let session_id = load_or_create_host_session_id(data_dir);
    let turn_id = Arc::new(Mutex::new(uuid::Uuid::new_v4().to_string()));

    let ep_path = bridge_endpoint_file_path(data_dir);
    let ep_info = BridgeEndpointFile {
        port,
        token: token.clone(),
        mode,
        pid: std::process::id(),
        host_version: Some(env!("CARGO_PKG_VERSION").to_string()),
    };
    write_bridge_endpoint_atomic(&ep_path, &ep_info)?;

    let pending: Arc<Mutex<HashMap<String, oneshot::Sender<Value>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let pending_dialog_sensitive: Arc<Mutex<HashMap<String, i64>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let event_buffers: Arc<Mutex<HashMap<i64, VecDeque<Value>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let attached_tabs: Arc<Mutex<HashSet<i64>>> = Arc::new(Mutex::new(HashSet::new()));
    let tab_leases: Arc<Mutex<HashMap<i64, HostTabLease>>> = Arc::new(Mutex::new(HashMap::new()));
    let stdout_lock: Arc<Mutex<W>> = Arc::new(Mutex::new(stdout));
    let next_req_id = Arc::new(AtomicU64::new(1));

    // In CodexCompat mode, optionally spawn the backed-up original upstream host for transparent multiplexing.
    let mut upstream_child: Option<Child> = None;
    let upstream_stdin: Arc<Mutex<Option<std::process::ChildStdin>>> = Arc::new(Mutex::new(None));
    if mode == BridgeProtocolMode::CodexCompat {
        let backup_path = codex_backup_file_path(data_dir);
        if let Ok(raw) = std::fs::read_to_string(&backup_path) {
            if let Ok(backup) = serde_json::from_str::<CodexBackupRecord>(&raw) {
                if let Some(orig) = backup.upstream_host_path.filter(|p| Path::new(p).exists()) {
                    match Command::new(&orig)
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(mut child) => {
                            let child_in = child.stdin.take();
                            let child_out = child.stdout.take();
                            *upstream_stdin.lock() = child_in;
                            if let Some(mut reader) = child_out {
                                let stdout_fwd = stdout_lock.clone();
                                let upstream_in_on_exit = upstream_stdin.clone();
                                std::thread::spawn(move || {
                                    while let Ok(Some(msg)) = read_native_message(&mut reader) {
                                        let mut out = stdout_fwd.lock();
                                        match write_native_message(&mut *out, &msg) {
                                            Ok(()) => {}
                                            Err(AutomationError::Io(_)) => break,
                                            Err(err) => {
                                                warn!(error = %err, "dropped oversized upstream native host frame (>1 MiB)");
                                            }
                                        }
                                    }
                                    if upstream_in_on_exit.lock().take().is_some() {
                                        warn!("upstream codex native host exited; switching to standalone heartbeat");
                                    }
                                });
                            }
                            upstream_child = Some(child);
                            info!(
                                "codex-compat transparent multiplexing active with upstream host"
                            );
                        }
                        Err(e) => {
                            warn!(error = %e, "failed to spawn upstream codex native host; continuing standalone");
                        }
                    }
                }
            }
        }
    }

    // Background thread reading Chrome/Edge Native Messaging frames from stdin.
    let pending_reader = pending.clone();
    let dialog_sensitive_reader = pending_dialog_sensitive.clone();
    let event_buffers_reader = event_buffers.clone();
    let upstream_in_reader = upstream_stdin.clone();
    let stdout_reader = stdout_lock.clone();
    let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
    std::thread::spawn(move || {
        while let Ok(Some(msg)) = read_native_message(&mut stdin) {
            let id_str = msg.get("id").and_then(|v| {
                v.as_str()
                    .map(str::to_string)
                    .or_else(|| v.as_i64().map(|n| n.to_string()))
            });
            if let Some(id) = id_str {
                dialog_sensitive_reader.lock().remove(&id);
                if let Some(tx) = pending_reader.lock().remove(&id) {
                    let _ = tx.send(msg);
                    continue;
                }
            }
            if let Some((tab_id, ev)) = extract_cdp_push_event(&msg) {
                if ev.get("method").and_then(Value::as_str) == Some("Page.javascriptDialogOpening")
                {
                    let dialog_params = ev.get("params").cloned().unwrap_or_else(|| json!({}));
                    release_pending_dialog_waiters(
                        &pending_reader,
                        &dialog_sensitive_reader,
                        tab_id,
                        &dialog_params,
                    );
                }
                push_host_tab_event(&event_buffers_reader, tab_id, ev);
                if msg.get("event").and_then(Value::as_str) == Some("cdpEvent") {
                    continue;
                }
            }
            // Forward non-Bifrost frames to the upstream Codex host when alive; if the upstream
            // pipe fails or already closed, clear it so Bifrost seamlessly takes over heartbeat.
            let forwarded = forward_to_upstream_or_clear(&upstream_in_reader, &msg);
            if !forwarded
                && mode == BridgeProtocolMode::CodexCompat
                && msg.get("method").and_then(Value::as_str) == Some("ping")
                && msg.get("id").is_some()
            {
                let pong = json!({
                    "jsonrpc": "2.0",
                    "id": msg["id"],
                    "result": "pong",
                });
                let mut out = stdout_reader.lock();
                let _ = write_native_message(&mut *out, &pong);
            }
        }
        let _ = shutdown_tx.send(());
    });

    info!(
        port,
        ?mode,
        "bifrost browser native messaging host listening"
    );

    loop {
        tokio::select! {
            _ = &mut shutdown_rx => {
                debug!("browser native host stdin closed; shutting down");
                break;
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue; };
                let expected_token = token.clone();
                let pending_c = pending.clone();
                let dialog_sensitive_c = pending_dialog_sensitive.clone();
                let events_c = event_buffers.clone();
                let attached_c = attached_tabs.clone();
                let leases_c = tab_leases.clone();
                let stdout_c = stdout_lock.clone();
                let seq_c = next_req_id.clone();
                let sid = session_id.clone();
                let turn_id_c = turn_id.clone();
                tokio::spawn(async move {
                    let (read_half, mut write_half) = stream.into_split();
                    let mut reader = BufReader::new(read_half);
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                        return;
                    }
                    let req: Value = match serde_json::from_str(line.trim()) {
                        Ok(v) => v,
                        Err(e) => {
                            let _ = write_half.write_all(format!("{}\n", json!({"error": e.to_string()})).as_bytes()).await;
                            return;
                        }
                    };
                    if req.get("token").and_then(Value::as_str) != Some(expected_token.as_str()) {
                        let _ = write_half.write_all(format!("{}\n", json!({"error": "unauthorized"})).as_bytes()).await;
                        return;
                    }
                    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
                    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
                    let effective_timeout = resolve_host_request_timeout(&req, request_timeout);
                    let wire_id = format!("bifrost:{}", seq_c.fetch_add(1, Ordering::SeqCst));

                    if op == "isAttached" {
                        let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(0);
                        let attached = attached_c.lock().contains(&tab_id);
                        let reply = json!({
                            "jsonrpc": "2.0",
                            "id": wire_id,
                            "result": { "attached": attached },
                        });
                        let _ = write_half.write_all(format!("{reply}\n").as_bytes()).await;
                        let _ = write_half.flush().await;
                        return;
                    }

                    if op == "drainEvents" {
                        let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(0);
                        let buffered: Vec<Value> = events_c
                            .lock()
                            .remove(&tab_id)
                            .map(|d| d.into_iter().collect())
                            .unwrap_or_default();
                        if !buffered.is_empty() || mode == BridgeProtocolMode::CodexCompat {
                            let reply = json!({
                                "jsonrpc": "2.0",
                                "id": wire_id,
                                "result": { "events": buffered },
                            });
                            let _ = write_half.write_all(format!("{reply}\n").as_bytes()).await;
                            let _ = write_half.flush().await;
                            return;
                        }
                    }

                    let caller_sid = extract_host_caller_session_id(&params);
                    if op == "releaseTab" {
                        let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(0);
                        let reply = {
                            let mut leases = leases_c.lock();
                            if let Some(existing) = leases.get(&tab_id) {
                                if existing.owner != caller_sid {
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": wire_id,
                                        "error": {
                                            "code": -32009,
                                            "message": format!(
                                                "ownership_conflict: tab {tab_id} is claimed by session '{}'",
                                                existing.owner
                                            )
                                        }
                                    })
                                } else {
                                    leases.remove(&tab_id);
                                    json!({
                                        "jsonrpc": "2.0",
                                        "id": wire_id,
                                        "result": { "tabId": tab_id, "released": true }
                                    })
                                }
                            } else {
                                json!({
                                    "jsonrpc": "2.0",
                                    "id": wire_id,
                                    "result": { "tabId": tab_id, "released": false }
                                })
                            }
                        };
                        let _ = write_half.write_all(format!("{reply}\n").as_bytes()).await;
                        let _ = write_half.flush().await;
                        return;
                    }

                    if matches!(op, "claimTab" | "claimUserTab") {
                        let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(0);
                        if tab_id > 0 {
                            let conflict_owner = {
                                let leases = leases_c.lock();
                                leases
                                    .get(&tab_id)
                                    .filter(|lease| lease.owner != caller_sid)
                                    .map(|lease| lease.owner.clone())
                            };
                            if let Some(owner) = conflict_owner {
                                let reply = json!({
                                    "jsonrpc": "2.0",
                                    "id": wire_id,
                                    "error": {
                                        "code": -32009,
                                        "message": format!(
                                            "ownership_conflict: tab {tab_id} is already claimed by session '{owner}'"
                                        )
                                    }
                                });
                                let _ = write_half.write_all(format!("{reply}\n").as_bytes()).await;
                                let _ = write_half.flush().await;
                                return;
                            }
                            // In Bifrost native mode, tab claim is tracked locally per caller session
                            // on browser-host so multi-REPL lease conflicts fail fast without forwarding
                            // an unknown op to the extension.
                            if mode == BridgeProtocolMode::Bifrost {
                                leases_c
                                    .lock()
                                    .entry(tab_id)
                                    .or_insert_with(|| HostTabLease {
                                        owner: caller_sid.to_string(),
                                        temporary: false,
                                    });
                                let reply = json!({
                                    "jsonrpc": "2.0",
                                    "id": wire_id,
                                    "result": { "tabId": tab_id, "claimed": true }
                                });
                                let _ = write_half.write_all(format!("{reply}\n").as_bytes()).await;
                                let _ = write_half.flush().await;
                                return;
                            }
                        }
                    }

                    let mut effective_params = params.clone();
                    if op == "finalizeTabs" && mode == BridgeProtocolMode::CodexCompat {
                        // Preserve any tab still leased by another active caller session.
                        let other_tabs: Vec<i64> = leases_c
                            .lock()
                            .iter()
                            .filter(|(_, lease)| lease.owner != caller_sid)
                            .map(|(&tab_id, _)| tab_id)
                            .collect();
                        if !other_tabs.is_empty() {
                            if let Some(keep_arr) =
                                effective_params.get_mut("keep").and_then(Value::as_array_mut)
                            {
                                let present: HashSet<i64> = keep_arr
                                    .iter()
                                    .filter_map(|e| e.get("tabId").and_then(Value::as_i64))
                                    .collect();
                                for other_id in other_tabs {
                                    if !present.contains(&other_id) {
                                        keep_arr.push(json!({ "tabId": other_id, "status": "handoff" }));
                                    }
                                }
                            }
                        }
                    }

                    let tid = turn_id_c.lock().clone();
                    let wire_msg = build_extension_wire_request(mode, &wire_id, op, &effective_params, &sid, &tid);

                    let (tx, rx) = oneshot::channel();
                    pending_c.lock().insert(wire_id.clone(), tx);
                    if op == "executeCdp" {
                        if let (Some(tab_id), Some(cdp_method)) = (
                            params.get("tabId").and_then(Value::as_i64),
                            params.get("method").and_then(Value::as_str),
                        ) {
                            if is_dialog_sensitive_cdp_method(cdp_method) {
                                dialog_sensitive_c.lock().insert(wire_id.clone(), tab_id);
                            }
                        }
                    }
                    let write_res = {
                        let mut out = stdout_c.lock();
                        write_native_message(&mut *out, &wire_msg)
                    };
                    if let Err(e) = write_res {
                        pending_c.lock().remove(&wire_id);
                        dialog_sensitive_c.lock().remove(&wire_id);
                        let _ = write_half.write_all(format!("{}\n", json!({"error": e.to_string()})).as_bytes()).await;
                        return;
                    }
                    let reply = match tokio::time::timeout(effective_timeout, rx).await {
                        Ok(Ok(val)) => val,
                        _ => {
                            pending_c.lock().remove(&wire_id);
                            dialog_sensitive_c.lock().remove(&wire_id);
                            json!({"error": format!("extension timed out handling '{op}'")})
                        }
                    };
                    let err_val = reply.get("error").filter(|v| !v.is_null());
                    if err_val.is_none() {
                        if matches!(op, "claimTab" | "claimUserTab") {
                            if let Some(tab_id) = params.get("tabId").and_then(Value::as_i64) {
                                leases_c
                                    .lock()
                                    .entry(tab_id)
                                    .or_insert_with(|| HostTabLease {
                                        owner: caller_sid.to_string(),
                                        temporary: false,
                                    });
                            }
                        } else if op == "createTab" {
                            let claim = params
                                .get("claim")
                                .and_then(Value::as_bool)
                                .unwrap_or(true);
                            if claim {
                                let created_id = reply
                                    .pointer("/result/id")
                                    .or_else(|| reply.pointer("/result/tabId"))
                                    .and_then(|v| {
                                        v.as_i64().or_else(|| {
                                            v.as_str().and_then(|s| s.parse::<i64>().ok())
                                        })
                                    });
                                if let Some(tab_id) = created_id {
                                    leases_c.lock().insert(
                                        tab_id,
                                        HostTabLease {
                                            owner: caller_sid.to_string(),
                                            temporary: true,
                                        },
                                    );
                                }
                            }
                        } else if matches!(op, "attach" | "executeCdp") {
                            if let Some(tab_id) = params.get("tabId").and_then(Value::as_i64) {
                                attached_c.lock().insert(tab_id);
                            }
                        } else if matches!(op, "closeTab" | "detach") {
                            if let Some(tab_id) = params.get("tabId").and_then(Value::as_i64) {
                                attached_c.lock().remove(&tab_id);
                                events_c.lock().remove(&tab_id);
                                if op == "closeTab" {
                                    leases_c.lock().remove(&tab_id);
                                }
                            }
                        } else if op == "finalizeTabs" {
                            leases_c
                                .lock()
                                .retain(|_, lease| lease.owner != caller_sid);
                            if mode == BridgeProtocolMode::CodexCompat {
                                let keep_ids: HashSet<i64> = effective_params
                                    .get("keep")
                                    .and_then(Value::as_array)
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|entry| entry.get("tabId").and_then(Value::as_i64))
                                    .collect();
                                attached_c.lock().retain(|tab_id| keep_ids.contains(tab_id));
                                events_c.lock().retain(|tab_id, _| keep_ids.contains(tab_id));
                                let mut guard = turn_id_c.lock();
                                if *guard == tid {
                                    *guard = uuid::Uuid::new_v4().to_string();
                                }
                            }
                        }
                    } else if matches!(op, "executeCdp" | "closeTab" | "attach") {
                        if let (Some(tab_id), Some(err_v)) =
                            (params.get("tabId").and_then(Value::as_i64), err_val)
                        {
                            if is_extension_session_broken_error_msg(&err_v.to_string()) {
                                attached_c.lock().remove(&tab_id);
                            }
                        }
                    }
                    let _ = write_half.write_all(format!("{reply}\n").as_bytes()).await;
                    let _ = write_half.flush().await;
                });
            }
        }
    }

    if let Some(mut child) = upstream_child {
        let _ = child.kill();
        let _ = child.wait();
    }
    let _ = remove_bridge_endpoint_if_owned(&ep_path, ep_info.pid, &ep_info.token, ep_info.port);
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HostTabLease {
    owner: String,
    temporary: bool,
}

fn extract_host_caller_session_id(params: &Value) -> &str {
    params
        .get("callerSessionId")
        .or_else(|| params.get("_session_id"))
        .or_else(|| params.get("session_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
}
