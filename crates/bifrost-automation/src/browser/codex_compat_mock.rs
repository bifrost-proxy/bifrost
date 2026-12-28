use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

use base64::Engine as _;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::browser::extension::{
    bridge_endpoint_file_path, read_native_message, run_browser_host_with_io, write_native_message,
    BridgeProtocolMode,
};

pub(crate) struct PipeReader {
    rx: mpsc::Receiver<Vec<u8>>,
    stop: Option<Arc<AtomicBool>>,
    buf: Vec<u8>,
    pos: usize,
}

impl PipeReader {
    pub(crate) fn new(rx: mpsc::Receiver<Vec<u8>>) -> Self {
        Self {
            rx,
            stop: None,
            buf: Vec::new(),
            pos: 0,
        }
    }

    pub(crate) fn with_stop(rx: mpsc::Receiver<Vec<u8>>, stop: Arc<AtomicBool>) -> Self {
        Self {
            rx,
            stop: Some(stop),
            buf: Vec::new(),
            pos: 0,
        }
    }
}

impl Read for PipeReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        while self.pos >= self.buf.len() {
            if let Some(flag) = &self.stop {
                if flag.load(Ordering::SeqCst) {
                    return Ok(0);
                }
                match self.rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(chunk) => {
                        self.buf = chunk;
                        self.pos = 0;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(0),
                }
            } else {
                match self.rx.recv() {
                    Ok(chunk) => {
                        self.buf = chunk;
                        self.pos = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
        }
        let avail = self.buf.len() - self.pos;
        let n = avail.min(out.len());
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

pub(crate) struct PipeWriter {
    pub(crate) tx: mpsc::Sender<Vec<u8>>,
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.tx
            .send(buf.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "pipe closed"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn encode_frame(val: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    write_native_message(&mut out, val).unwrap();
    out
}

fn sample_png_b64(width: u32, height: u32) -> String {
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(b"IHDR");
    png.extend_from_slice(&width.to_be_bytes());
    png.extend_from_slice(&height.to_be_bytes());
    base64::engine::general_purpose::STANDARD.encode(&png)
}

#[derive(Clone, Debug)]
pub(crate) struct MockTab {
    pub(crate) id: i64,
    pub(crate) title: String,
    pub(crate) url: String,
    pub(crate) active: bool,
    pub(crate) internal: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LeaseOrigin {
    User,
    Agent,
}

/// Strict in-process emulator of the real OpenAI Codex Edge/Chrome extension (`background.js` Mj/Bb):
/// - Rejects `networkPolicy.rules` and requires `networkPolicy.constraints` array on `attach`.
/// - Rejects `params` on `executeCdp` and requires `commandParams`.
/// - Enforces `requireOwnedTab` (`claimUserTab` required for pre-existing user tabs before `attach`).
/// - Always creates `about:blank` on `createTab` (ignoring `url`), matching real `Uj`/`Ro`.
/// - Enforces `keep` array on `finalizeTabs`, closes unkept agent tabs, releases user tabs,
///   and records `ended_turns` to reject any reuse of an ended `turn_id`.
/// - Pushes real OpenAI `onCDPEvent` JSON-RPC notifications (`params.source.tabId`, `params.method`,
///   `params.params`) for console, downloads, network, dialogs, and page load events.
#[derive(Default)]
pub(crate) struct StrictCodexExtensionState {
    pub(crate) tabs: HashMap<i64, MockTab>,
    pub(crate) leases: HashMap<i64, (String, LeaseOrigin)>,
    pub(crate) attached: HashSet<i64>,
    pub(crate) ended_turns: HashSet<String>,
    pub(crate) active_session: Option<String>,
    pub(crate) next_tab_id: i64,
    pub(crate) cookies: Vec<Value>,
    pub(crate) local_storage: HashMap<String, String>,
    pub(crate) session_storage: HashMap<String, String>,
    pub(crate) last_typed_text: Option<String>,
    pub(crate) last_set_value: Option<String>,
    pub(crate) last_key_pressed: Option<String>,
    pub(crate) rpc_log: Vec<(String, Value)>,
    pub(crate) cdp_log: Vec<(i64, String, Value)>,
    pub(crate) observed_turns: Vec<String>,
    pub(crate) heartbeat_pongs: Vec<Value>,
    pub(crate) emit_dialog_on_reload: bool,
    pub(crate) simulate_close_race_tab: Option<i64>,
    pub(crate) simulate_close_race_keeps_tab: bool,
    pub(crate) force_close_non_race_error_tab: Option<i64>,
    pub(crate) force_attach_error_tab: Option<i64>,
    pub(crate) force_bring_to_front_error: bool,
    pub(crate) force_get_tabs_error: bool,
    pub(crate) malformed_session_tabs: bool,
    pub(crate) force_upload_other_error: bool,
    pub(crate) force_upload_js_exception: bool,
    pub(crate) force_navigate_error_url: Option<String>,
    pub(crate) dialog_open_tabs: HashSet<i64>,
    pub(crate) dialog_poisoned_tabs: HashSet<i64>,
    pub(crate) block_page_close_on_dialog: bool,
    pub(crate) detach_next_cdp_error: Option<String>,
    pub(crate) force_page_download_behavior_error: bool,
    pub(crate) force_hidden_visibility: bool,
    pub(crate) force_dom_drag_not_found: bool,
    pub(crate) active_tab_id: Option<i64>,
    pub(crate) history_entries: Vec<(i64, String, String)>,
    pub(crate) history_index: usize,
    pub(crate) disable_dom_snapshot: bool,
    pub(crate) require_accessibility_enable: bool,
    pub(crate) accessibility_enabled: bool,
    pub(crate) cdp_delay_ms: u64,
    pub(crate) mock_child_frames: Vec<String>,
}

impl StrictCodexExtensionState {
    pub(crate) fn new_with_user_tabs() -> Self {
        let mut st = Self {
            next_tab_id: 900,
            cookies: vec![json!({
                "name": "pref",
                "value": "zh-CN",
                "domain": "www.google.com",
                "path": "/"
            })],
            history_entries: vec![
                (
                    1,
                    "https://example.com/start".to_string(),
                    "Start".to_string(),
                ),
                (
                    2,
                    "https://www.google.com/".to_string(),
                    "Google".to_string(),
                ),
            ],
            history_index: 1,
            ..Default::default()
        };
        st.tabs.insert(
            101,
            MockTab {
                id: 101,
                title: "Pre-existing User Tab".to_string(),
                url: "https://example.com/user".to_string(),
                active: true,
                internal: false,
            },
        );
        st.tabs.insert(
            102,
            MockTab {
                id: 102,
                title: "Leftover Demo Tab".to_string(),
                url: "https://example.com/demo".to_string(),
                active: false,
                internal: false,
            },
        );
        st.tabs.insert(
            103,
            MockTab {
                id: 103,
                title: "Edge Settings".to_string(),
                url: "https://internal.blocked.test/settings".to_string(),
                active: false,
                internal: true,
            },
        );
        st.active_tab_id = Some(101);
        st
    }

    fn require_session_and_turn(
        &mut self,
        params: &Value,
    ) -> std::result::Result<(String, String), String> {
        let sid = params
            .get("session_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing required browser session_id".to_string())?
            .to_string();
        let tid = params
            .get("turn_id")
            .and_then(Value::as_str)
            .ok_or_else(|| "Missing required browser turn_id".to_string())?
            .to_string();
        if self.ended_turns.contains(&tid) {
            return Err(format!("Browser session {sid} turn {tid} has ended"));
        }
        self.active_session = Some(sid.clone());
        if self.observed_turns.last().map(String::as_str) != Some(tid.as_str()) {
            self.observed_turns.push(tid.clone());
        }
        Ok((sid, tid))
    }

    fn require_owned_tab(&self, sid: &str, tab_id: i64) -> std::result::Result<(), String> {
        match self.leases.get(&tab_id) {
            Some((owner, _)) if owner == sid => Ok(()),
            _ => Err(format!("Tab {tab_id} is not part of browser session {sid}")),
        }
    }

    pub(crate) fn handle_rpc(&mut self, req: &Value, in_tx: &mpsc::Sender<Vec<u8>>) -> Value {
        let id = req["id"].clone();
        let method = req["method"].as_str().unwrap_or("").to_string();
        let params = req.get("params").cloned().unwrap_or_else(|| json!({}));
        self.rpc_log.push((method.clone(), params.clone()));

        let res: std::result::Result<Option<Value>, String> = match method.as_str() {
            "ping" => Ok(Some(json!("pong"))),
            "getUserTabs" => {
                let _ = self.require_session_and_turn(&params);
                let mut list: Vec<&MockTab> = self.tabs.values().collect();
                list.sort_by_key(|t| t.id);
                let arr: Vec<Value> = list
                    .into_iter()
                    .map(|t| {
                        json!({
                            "id": t.id,
                            "title": t.title,
                            "url": t.url,
                            "providerTabId": format!("prov-{}", t.id),
                        })
                    })
                    .collect();
                Ok(Some(Value::Array(arr)))
            }
            "getTabs" => match self.require_session_and_turn(&params) {
                Err(e) => Err(e),
                Ok((sid, _)) => {
                    if self.force_get_tabs_error {
                        Err("simulated getTabs failure".to_string())
                    } else if self.malformed_session_tabs {
                        Ok(Some(json!([{"id": 101}, {"title": "missing id"}])))
                    } else {
                        let mut list: Vec<&MockTab> = self
                            .tabs
                            .values()
                            .filter(|t| self.leases.get(&t.id).is_some_and(|(o, _)| o == &sid))
                            .collect();
                        list.sort_by_key(|t| t.id);
                        Ok(Some(Value::Array(
                            list.into_iter()
                                .map(|t| {
                                    json!({
                                        "id": t.id,
                                        "title": t.title,
                                        "url": t.url,
                                        "active": t.active,
                                    })
                                })
                                .collect(),
                        )))
                    }
                }
            },
            "createTab" => match self.require_session_and_turn(&params) {
                Err(e) => Err(e),
                Ok((sid, _)) => {
                    self.next_tab_id += 1;
                    let tab_id = self.next_tab_id;
                    let tab = MockTab {
                        id: tab_id,
                        title: String::new(),
                        url: "about:blank".to_string(),
                        active: false,
                        internal: false,
                    };
                    self.tabs.insert(tab_id, tab);
                    self.leases.insert(tab_id, (sid, LeaseOrigin::Agent));
                    Ok(Some(json!({
                        "id": tab_id,
                        "title": "",
                        "active": true,
                        "url": "about:blank"
                    })))
                }
            },
            "claimUserTab" => match self.require_session_and_turn(&params) {
                Err(e) => Err(e),
                Ok((sid, _)) => {
                    let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(-1);
                    if self.dialog_open_tabs.contains(&tab_id)
                        || self.dialog_poisoned_tabs.contains(&tab_id)
                    {
                        self.dialog_poisoned_tabs.insert(tab_id);
                        return json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": 1, "message": format!("Tab {tab_id} has an unresponsive page during cleanup. Check for a browser prompt and retry when the page responds.") }
                        });
                    }
                    match self.tabs.get(&tab_id).cloned() {
                        None => Err(format!("Browser tab {tab_id} does not exist")),
                        Some(tab) if tab.internal => {
                            Err(format!("Edge internal tab {tab_id} cannot be claimed"))
                        }
                        Some(tab) => {
                            self.leases.insert(tab_id, (sid, LeaseOrigin::User));
                            Ok(Some(json!({
                                "id": tab.id,
                                "title": tab.title,
                                "url": tab.url,
                                "active": true,
                            })))
                        }
                    }
                }
            },
            "attach" => match self.require_session_and_turn(&params) {
                Err(e) => Err(e),
                Ok((sid, _)) => {
                    let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(-1);
                    if self.dialog_open_tabs.contains(&tab_id)
                        || self.dialog_poisoned_tabs.contains(&tab_id)
                    {
                        self.dialog_poisoned_tabs.insert(tab_id);
                        return json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "error": { "code": 1, "message": format!("Tab {tab_id} has an unresponsive page during cleanup. Check for a browser prompt and retry when the page responds.") }
                        });
                    }
                    if self.force_attach_error_tab == Some(tab_id) {
                        Err("access denied attaching debugger".to_string())
                    } else {
                        let Some(np) = params.get("networkPolicy") else {
                            return json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": 1, "message": "Browser attachment requires a network policy." }
                            });
                        };
                        if np.get("rules").is_some() {
                            return json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": 1, "message": "networkPolicy.rules is invalid; expected networkPolicy.constraints" }
                            });
                        }
                        if !np.get("constraints").is_some_and(Value::is_array) {
                            return json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": 1, "message": "Cannot read properties of undefined (reading 'length')" }
                            });
                        }
                        if let Err(e) = self.require_owned_tab(&sid, tab_id) {
                            Err(e)
                        } else if !self.tabs.contains_key(&tab_id) {
                            Err(format!("No tab with given id {tab_id}"))
                        } else {
                            self.attached.insert(tab_id);
                            Ok(None)
                        }
                    }
                }
            },
            "detach" => match self.require_session_and_turn(&params) {
                Err(e) => Err(e),
                Ok((sid, _)) => {
                    let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(-1);
                    if let Err(e) = self.require_owned_tab(&sid, tab_id) {
                        Err(e)
                    } else {
                        self.attached.remove(&tab_id);
                        Ok(None)
                    }
                }
            },
            "focusTab" => {
                let tab_id = params.get("tabId").and_then(Value::as_i64).unwrap_or(-1);
                if tab_id <= 0 {
                    Err("focusTab requires a positive integer tabId".to_string())
                } else if !self.tabs.contains_key(&tab_id) {
                    Err(format!("No tab with given id {tab_id}"))
                } else {
                    for (k, t) in &mut self.tabs {
                        t.active = *k == tab_id;
                    }
                    self.active_tab_id = Some(tab_id);
                    Ok(Some(json!(true)))
                }
            }
            "finalizeTabs" => match self.require_session_and_turn(&params) {
                Err(e) => Err(e),
                Ok((sid, tid)) => {
                    if params.get("tabIds").is_some() {
                        Err("finalizeTabs does not accept tabIds; expected keep array".to_string())
                    } else {
                        let Some(keep_arr) = params.get("keep").and_then(Value::as_array) else {
                            return json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": 1, "message": "finalizeTabs requires a keep array" }
                            });
                        };
                        let mut keep_ids = HashSet::new();
                        for entry in keep_arr {
                            let Some(keep_tid) = entry.get("tabId").and_then(Value::as_i64) else {
                                return json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": { "code": 1, "message": "finalizeTabs received invalid tab entry" }
                                });
                            };
                            let status = entry.get("status").and_then(Value::as_str).unwrap_or("");
                            if status != "handoff" && status != "deliverable" {
                                return json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": { "code": 1, "message": format!("finalizeTabs received invalid status {status}") }
                                });
                            }
                            if self.leases.get(&keep_tid).is_none_or(|(o, _)| o != &sid) {
                                return json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "error": { "code": 1, "message": format!("finalizeTabs cannot keep unknown tab {keep_tid}") }
                                });
                            }
                            keep_ids.insert(keep_tid);
                        }
                        let leased: Vec<(i64, LeaseOrigin)> = self
                            .leases
                            .iter()
                            .filter(|(_, (o, _))| o == &sid)
                            .map(|(k, (_, orig))| (*k, *orig))
                            .collect();
                        for (tab_id, origin) in leased {
                            self.attached.remove(&tab_id);
                            if keep_ids.contains(&tab_id) {
                                continue;
                            }
                            self.leases.remove(&tab_id);
                            if origin == LeaseOrigin::Agent {
                                self.tabs.remove(&tab_id);
                            }
                        }
                        self.ended_turns.insert(tid);
                        Ok(None)
                    }
                }
            },
            "executeCdp" => match self.require_session_and_turn(&params) {
                Err(e) => Err(e),
                Ok((sid, _)) => {
                    if params.get("params").is_some() {
                        Err(
                            "unexpected key 'params'; OpenAI executeCdp expects 'commandParams'"
                                .to_string(),
                        )
                    } else {
                        let tab_id = params
                            .pointer("/target/tabId")
                            .and_then(Value::as_i64)
                            .unwrap_or(-1);
                        let cdp_method = params.get("method").and_then(Value::as_str).unwrap_or("");
                        let Some(cmd_params) = params.get("commandParams") else {
                            return json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": 1, "message": "executeCdp missing commandParams" }
                            });
                        };
                        if self.dialog_poisoned_tabs.contains(&tab_id) {
                            Err(format!(
                                "Tab {tab_id} has an unresponsive page during cleanup. Check for a browser prompt and retry when the page responds."
                            ))
                        } else if let Err(e) = self.require_owned_tab(&sid, tab_id) {
                            Err(e)
                        } else if !self.attached.contains(&tab_id) {
                            Err("Debugger unattached".to_string())
                        } else if let Some(detach_err) = self.detach_next_cdp_error.take() {
                            if self.cdp_delay_ms > 0 {
                                std::thread::sleep(Duration::from_millis(self.cdp_delay_ms));
                            }
                            self.cdp_log
                                .push((tab_id, cdp_method.to_string(), cmd_params.clone()));
                            self.attached.remove(&tab_id);
                            Err(detach_err)
                        } else {
                            if self.cdp_delay_ms > 0 {
                                std::thread::sleep(Duration::from_millis(self.cdp_delay_ms));
                            }
                            self.cdp_log
                                .push((tab_id, cdp_method.to_string(), cmd_params.clone()));
                            self.handle_cdp(tab_id, cdp_method, cmd_params, in_tx)
                        }
                    }
                }
            },
            other => Err(format!("No handler registered for method: {other}")),
        };

        match res {
            Ok(Some(val)) => json!({ "jsonrpc": "2.0", "id": id, "result": val }),
            Ok(None) => json!({ "jsonrpc": "2.0", "id": id }),
            Err(msg) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": 1, "message": msg }
            }),
        }
    }

    fn push_on_cdp_event(in_tx: &mpsc::Sender<Vec<u8>>, tab_id: i64, method: &str, params: Value) {
        let _ = in_tx.send(encode_frame(&json!({
            "jsonrpc": "2.0",
            "method": "onCDPEvent",
            "params": {
                "source": { "tabId": tab_id },
                "method": method,
                "params": params,
            }
        })));
    }

    fn handle_cdp(
        &mut self,
        tab_id: i64,
        method: &str,
        params: &Value,
        in_tx: &mpsc::Sender<Vec<u8>>,
    ) -> std::result::Result<Option<Value>, String> {
        match method {
            "Accessibility.enable" => {
                self.accessibility_enabled = true;
                Ok(None)
            }
            "Page.enable"
            | "Runtime.enable"
            | "DOM.enable"
            | "Log.enable"
            | "Network.enable"
            | "DOM.focus"
            | "Input.dispatchMouseEvent"
            | "Emulation.setDeviceMetricsOverride"
            | "Emulation.clearDeviceMetricsOverride"
            | "Emulation.setEmulatedMedia" => Ok(None),
            "DOM.setFileInputFiles" => {
                if self.force_upload_other_error {
                    Err("node is not a file input".to_string())
                } else {
                    // Match real Chromium/Edge chrome.debugger.sendCommand restriction (-32000 Not allowed)
                    Err("{\"code\":-32000,\"message\":\"Not allowed\"}".to_string())
                }
            }
            "Page.bringToFront" => {
                if self.force_bring_to_front_error {
                    return Err("bringToFront blocked by policy".to_string());
                }
                for (k, t) in &mut self.tabs {
                    t.active = *k == tab_id;
                }
                self.active_tab_id = Some(tab_id);
                Ok(None)
            }
            "Page.close" => {
                if self.force_close_non_race_error_tab == Some(tab_id) {
                    return Err("permission denied closing pinned tab".to_string());
                }
                if self.block_page_close_on_dialog && self.dialog_open_tabs.contains(&tab_id) {
                    return Err("Page.close blocked by active JavaScript dialog".to_string());
                }
                if self.simulate_close_race_tab == Some(tab_id) {
                    self.attached.remove(&tab_id);
                    if !self.simulate_close_race_keeps_tab {
                        self.tabs.remove(&tab_id);
                        self.leases.remove(&tab_id);
                    }
                    return Err("Detached while handling command.".to_string());
                }
                self.tabs.remove(&tab_id);
                self.leases.remove(&tab_id);
                self.attached.remove(&tab_id);
                Ok(None)
            }
            "Page.navigate" => {
                let url = params
                    .get("url")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Page.navigate missing url".to_string())?;
                if self.force_navigate_error_url.as_deref() == Some(url) {
                    return Ok(Some(json!({
                        "frameId": "f-err",
                        "errorText": "net::ERR_NAME_NOT_RESOLVED"
                    })));
                }
                if let Some(tab) = self.tabs.get_mut(&tab_id) {
                    tab.url = url.to_string();
                    tab.title = if url.contains("google.com") {
                        "Google".to_string()
                    } else {
                        "Navigated Page".to_string()
                    };
                }
                let next_entry_id = (self.history_entries.len() as i64) + 1;
                self.history_entries.push((
                    next_entry_id,
                    url.to_string(),
                    "Navigated Page".to_string(),
                ));
                self.history_index = self.history_entries.len() - 1;

                Self::push_on_cdp_event(
                    in_tx,
                    tab_id,
                    "Runtime.consoleAPICalled",
                    json!({
                        "type": "error",
                        "args": [{ "value": "codex-console-err" }],
                        "timestamp": 1700000000.0
                    }),
                );
                Self::push_on_cdp_event(
                    in_tx,
                    tab_id,
                    "Browser.downloadWillBegin",
                    json!({
                        "guid": "codex-dl-1",
                        "url": "https://www.google.com/report.csv",
                        "suggestedFilename": "report.csv"
                    }),
                );
                Self::push_on_cdp_event(
                    in_tx,
                    tab_id,
                    "Browser.downloadProgress",
                    json!({ "guid": "codex-dl-1", "state": "completed" }),
                );
                Self::push_on_cdp_event(
                    in_tx,
                    tab_id,
                    "Network.responseReceived",
                    json!({
                        "requestId": "codex-req-1",
                        "timestamp": 1700000001.0,
                        "response": {
                            "url": format!("{url}/api/search"),
                            "status": 200,
                            "mimeType": "application/json"
                        }
                    }),
                );
                Self::push_on_cdp_event(in_tx, tab_id, "Page.domContentEventFired", json!({}));
                Self::push_on_cdp_event(in_tx, tab_id, "Page.loadEventFired", json!({}));

                Ok(Some(
                    json!({ "frameId": "main-frame", "loaderId": "loader-1" }),
                ))
            }
            "Page.reload" => {
                if self.emit_dialog_on_reload {
                    Self::push_on_cdp_event(
                        in_tx,
                        tab_id,
                        "Page.javascriptDialogOpening",
                        json!({
                            "type": "confirm",
                            "message": "Reload Google?",
                            "url": "https://www.google.com/"
                        }),
                    );
                }
                Self::push_on_cdp_event(in_tx, tab_id, "Page.loadEventFired", json!({}));
                Ok(None)
            }
            "Page.handleJavaScriptDialog" => {
                self.dialog_open_tabs.remove(&tab_id);
                Self::push_on_cdp_event(
                    in_tx,
                    tab_id,
                    "Page.javascriptDialogClosed",
                    json!({ "result": params.get("accept").and_then(Value::as_bool).unwrap_or(true) }),
                );
                Ok(None)
            }
            "Page.getNavigationHistory" => {
                let entries: Vec<Value> = self
                    .history_entries
                    .iter()
                    .map(|(eid, url, title)| json!({ "id": eid, "url": url, "title": title }))
                    .collect();
                Ok(Some(json!({
                    "currentIndex": self.history_index,
                    "entries": entries,
                })))
            }
            "Page.navigateToHistoryEntry" => {
                let eid = params.get("entryId").and_then(Value::as_i64).unwrap_or(0);
                if let Some(pos) = self
                    .history_entries
                    .iter()
                    .position(|(id, _, _)| *id == eid)
                {
                    self.history_index = pos;
                }
                Ok(None)
            }
            "Page.getFrameTree" => Ok(Some(json!({
                "frameTree": {
                    "frame": { "id": "main-frame" },
                    "childFrames": []
                }
            }))),
            "DOMSnapshot.captureSnapshot" => {
                if self.disable_dom_snapshot {
                    return Err("DOMSnapshot.captureSnapshot is not supported".to_string());
                }
                let mut strings = vec![json!("main-frame")];
                let mut documents = vec![json!({
                    "frameId": 0,
                    "scrollOffsetX": 0.0,
                    "scrollOffsetY": 0.0,
                    "nodes": {
                        "backendNodeId": [500, 501, 502, 503]
                    },
                    "layout": {
                        "nodeIndex": [1, 2, 3],
                        "bounds": [
                            [100.0, 200.0, 200.0, 40.0],
                            [100.0, 260.0, 140.0, 36.0],
                            [260.0, 260.0, 120.0, 36.0]
                        ]
                    }
                })];
                for fid in &self.mock_child_frames {
                    let str_idx = strings.len();
                    strings.push(json!(fid));
                    documents.push(json!({
                        "frameId": str_idx,
                        "scrollOffsetX": 0.0,
                        "scrollOffsetY": 0.0,
                        "nodes": { "backendNodeId": [] },
                        "layout": { "nodeIndex": [], "bounds": [] }
                    }));
                }
                Ok(Some(json!({
                    "documents": documents,
                    "strings": strings
                })))
            }
            "Accessibility.getFullAXTree" => {
                if self.require_accessibility_enable && !self.accessibility_enabled {
                    return Err("Accessibility agent is not enabled".to_string());
                }
                Ok(Some(json!({
                    "nodes": [
                        { "nodeId": "1", "role": { "value": "RootWebArea" }, "name": { "value": "Google" }, "childIds": ["2", "3", "4"] },
                        {
                            "nodeId": "2",
                            "backendDOMNodeId": 501,
                            "role": { "value": "combobox" },
                            "name": { "value": "Search" },
                            "properties": [
                                { "name": "focused", "value": { "value": true } },
                                { "name": "placeholder", "value": { "value": "Search Google" } }
                            ]
                        },
                        {
                            "nodeId": "3",
                            "backendDOMNodeId": 502,
                            "role": { "value": "button" },
                            "name": { "value": "Google Search" }
                        },
                        {
                            "nodeId": "4",
                            "backendDOMNodeId": 503,
                            "role": { "value": "combobox" },
                            "name": { "value": "Language" }
                        }
                    ]
                })))
            }
            "DOM.getBoxModel" => Ok(Some(json!({
                "model": {
                    "content": [100.0, 200.0, 300.0, 200.0, 300.0, 240.0, 100.0, 240.0],
                    "border": [100.0, 200.0, 300.0, 200.0, 300.0, 240.0, 100.0, 240.0]
                }
            }))),
            "DOM.resolveNode" => Ok(Some(json!({ "object": { "objectId": "obj-501" } }))),
            "Page.captureScreenshot" => Ok(Some(json!({ "data": sample_png_b64(1280, 720) }))),
            "Page.printToPDF" => {
                let pdf = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4\n%%EOF\n");
                Ok(Some(json!({ "data": pdf })))
            }
            "Input.insertText" => {
                self.last_typed_text = params
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                Ok(None)
            }
            "Input.dispatchKeyEvent" => {
                if params.get("type").and_then(Value::as_str) == Some("keyDown") {
                    self.last_key_pressed = params
                        .get("key")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                }
                Ok(None)
            }
            "Browser.setDownloadBehavior" => {
                Err("Browser.setDownloadBehavior is not allowed on tab target".to_string())
            }
            "Page.setDownloadBehavior" => {
                if self.force_page_download_behavior_error {
                    Err("Page.setDownloadBehavior is not allowed in extension debugger".to_string())
                } else {
                    Ok(None)
                }
            }
            "Network.getCookies" => Ok(Some(json!({ "cookies": self.cookies }))),
            "Network.setCookie" => {
                self.cookies.push(json!({
                    "name": params.get("name").and_then(Value::as_str).unwrap_or(""),
                    "value": params.get("value").and_then(Value::as_str).unwrap_or(""),
                    "domain": params.get("domain").and_then(Value::as_str).unwrap_or("www.google.com"),
                    "path": params.get("path").and_then(Value::as_str).unwrap_or("/")
                }));
                Ok(Some(json!({ "success": true })))
            }
            "Network.deleteCookies" => {
                let target_name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let target_domain = params.get("domain").and_then(Value::as_str);
                self.cookies.retain(|c| {
                    let name_matches = c.get("name").and_then(Value::as_str) == Some(target_name);
                    let domain_matches = match target_domain {
                        Some(td) => c.get("domain").and_then(Value::as_str) == Some(td),
                        None => true,
                    };
                    !(name_matches && domain_matches)
                });
                Ok(None)
            }
            "Network.clearBrowserCookies" => {
                self.cookies.clear();
                Ok(None)
            }
            "Network.getResponseBody" => Ok(Some(json!({
                "body": "{\"query\":\"你好\",\"ok\":true}",
                "base64Encoded": false
            }))),
            "Runtime.callFunctionOn" => {
                let fn_decl = params
                    .get("functionDeclaration")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if fn_decl.contains("elementFromPoint") {
                    Ok(Some(json!({
                        "result": {
                            "value": {
                                "ok": true, "ready": true, "found": true, "occluded": false,
                                "x": 100.0, "y": 200.0, "cx": 200.0, "cy": 220.0, "width": 200.0, "height": 40.0
                            }
                        }
                    })))
                } else if fn_decl.contains("selected_value") {
                    Ok(Some(json!({
                        "result": {
                            "value": {
                                "selected_value": "zh-CN",
                                "selected_label": "Chinese",
                                "selected_index": 0
                            }
                        }
                    })))
                } else if fn_decl.contains("HTMLTextAreaElement") {
                    let v = params
                        .pointer("/arguments/0/value")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    self.last_set_value = Some(v.clone());
                    Ok(Some(
                        json!({ "result": { "value": { "kind": "textarea", "value": v } } }),
                    ))
                } else if fn_decl.contains("new DataTransfer") && self.force_upload_js_exception {
                    Ok(Some(json!({
                        "exceptionDetails": { "text": "TypeError: cannot assign files" }
                    })))
                } else {
                    Ok(Some(json!({ "result": { "value": true } })))
                }
            }
            "Runtime.evaluate" => {
                if self.dialog_open_tabs.contains(&tab_id) {
                    self.dialog_poisoned_tabs.insert(tab_id);
                    return Err(format!(
                        "Tab {tab_id} has an unresponsive page during cleanup. Check for a browser prompt and retry when the page responds."
                    ));
                }
                let expr = params
                    .get("expression")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Runtime.evaluate missing expression".to_string())?;
                let by_val = params
                    .get("returnByValue")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if !by_val {
                    Ok(Some(json!({
                        "result": { "type": "object", "objectId": "obj-sel-501" }
                    })))
                } else if expr == "document.visibilityState" {
                    let vis = if self.force_hidden_visibility {
                        "hidden"
                    } else {
                        "visible"
                    };
                    Ok(Some(json!({ "result": { "value": vis } })))
                } else if expr == "document.readyState" {
                    Ok(Some(json!({ "result": { "value": "complete" } })))
                } else if expr.contains("dragstart") && expr.contains("dragover") {
                    if self.force_dom_drag_not_found {
                        Ok(Some(json!({
                            "result": { "value": { "ok": false, "reason": "source element not found" } }
                        })))
                    } else {
                        Ok(Some(json!({
                            "result": { "value": { "ok": true, "src_tag": "div", "dst_tag": "div", "draggable": true } }
                        })))
                    }
                } else if expr.contains("const rootSelector =") {
                    Ok(Some(json!({
                        "result": {
                            "value": {
                                "found": true,
                                "title": "Google",
                                "url": "https://www.google.com/",
                                "markdown": "# Google\n\nSearch results for 你好",
                                "text": "Google\nSearch results for 你好",
                                "headings": ["Google"],
                                "links": [{ "text": "你好 - Wikipedia", "href": "https://zh.wikipedia.org/wiki/你好" }],
                                "truncated": false
                            }
                        }
                    })))
                } else if expr.contains("elementFromPoint") {
                    Ok(Some(json!({
                        "result": {
                            "value": {
                                "ok": true, "ready": true, "found": true, "occluded": false,
                                "x": 100.0, "y": 200.0, "cx": 200.0, "cy": 220.0, "width": 200.0, "height": 40.0
                            }
                        }
                    })))
                } else if expr.contains("getBoundingClientRect") && expr.contains("scrollIntoView")
                {
                    Ok(Some(json!({
                        "result": { "value": { "x": 200.0, "y": 220.0, "width": 200.0, "height": 40.0 } }
                    })))
                } else if expr.contains("getComputedStyle") {
                    Ok(Some(json!({
                        "result": { "value": { "found": true, "visible": true } }
                    })))
                } else if expr.contains("innerText") {
                    Ok(Some(json!({ "result": { "value": true } })))
                } else if expr.contains("document.readyState === 'complete'") {
                    Ok(Some(json!({
                        "result": { "value": { "ready": true, "count": 4 } }
                    })))
                } else if expr.contains("localStorage.setItem") {
                    self.local_storage.insert("lang".into(), "zh".into());
                    Ok(Some(json!({ "result": { "value": true } })))
                } else if expr.contains("localStorage.getItem") {
                    let v = self
                        .local_storage
                        .get("lang")
                        .cloned()
                        .map(Value::String)
                        .unwrap_or(Value::Null);
                    Ok(Some(json!({ "result": { "value": v } })))
                } else if expr.contains("localStorage.removeItem") {
                    self.local_storage.remove("lang");
                    Ok(Some(json!({ "result": { "value": true } })))
                } else if expr.contains("localStorage.clear") {
                    self.local_storage.clear();
                    Ok(Some(json!({ "result": { "value": true } })))
                } else if expr.contains("sessionStorage.setItem") {
                    self.session_storage.insert("tok".into(), "abc".into());
                    Ok(Some(json!({ "result": { "value": true } })))
                } else if expr.contains("sessionStorage") && expr.contains("const entries =") {
                    Ok(Some(json!({ "result": { "value": self.session_storage } })))
                } else if expr.contains("sessionStorage.clear") {
                    self.session_storage.clear();
                    Ok(Some(json!({ "result": { "value": true } })))
                } else {
                    Ok(Some(
                        json!({ "result": { "value": format!("eval:{expr}") } }),
                    ))
                }
            }
            "Browser.getVersion" => Ok(Some(json!({ "product": "Edge/159.0" }))),
            other => Err(format!("Unsupported CDP method in strict mock: {other}")),
        }
    }
}

pub(crate) async fn spawn_strict_codex_host(
    data_dir: &std::path::Path,
) -> (
    Arc<Mutex<StrictCodexExtensionState>>,
    mpsc::Sender<Vec<u8>>,
    Arc<AtomicBool>,
    tokio::task::JoinHandle<crate::config::Result<()>>,
    std::thread::JoinHandle<()>,
) {
    let state = Arc::new(Mutex::new(StrictCodexExtensionState::new_with_user_tabs()));
    let stop = Arc::new(AtomicBool::new(false));
    let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
    let (out_tx, out_rx) = mpsc::channel::<Vec<u8>>();

    let dir_owned = data_dir.to_path_buf();
    let host_task = tokio::spawn(async move {
        run_browser_host_with_io(
            &dir_owned,
            BridgeProtocolMode::CodexCompat,
            PipeReader::new(in_rx),
            PipeWriter { tx: out_tx },
            Duration::from_secs(5),
        )
        .await
    });

    let ep_path = bridge_endpoint_file_path(data_dir);
    for _ in 0..100 {
        if ep_path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(ep_path.exists(), "browser-host.json must be created");

    let ext_state = Arc::clone(&state);
    let ext_in_tx = in_tx.clone();
    let ext_stop = Arc::clone(&stop);
    let ext_thread = std::thread::spawn(move || {
        let mut reader = PipeReader::with_stop(out_rx, ext_stop);
        while let Ok(Some(msg)) = read_native_message(&mut reader) {
            if msg.get("method").is_none() {
                ext_state.lock().heartbeat_pongs.push(msg);
                continue;
            }
            let reply = ext_state.lock().handle_rpc(&msg, &ext_in_tx);
            if ext_in_tx.send(encode_frame(&reply)).is_err() {
                break;
            }
        }
    });

    (state, in_tx, stop, host_task, ext_thread)
}
