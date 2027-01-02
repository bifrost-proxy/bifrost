use crate::error::{Result, ScriptError};
use crate::types::*;
use base64::Engine as _;
use bifrost_sandbox::js::{self, Array, Ctx, Function, Object, Rest, Value};
use serde_json::Value as JsonValue;
use std::cell::RefCell;
use std::collections::HashMap;
use std::net::{IpAddr, ToSocketAddrs};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use tracing::{debug, error, info, warn};

const DEFAULT_NETWORK_TIMEOUT_MS: u64 = 5_000;
const DEFAULT_MAX_FILE_BYTES: usize = 1024 * 1024; // 1MiB
const DEFAULT_MAX_NET_REQUEST_BYTES: usize = 256 * 1024; // 256KiB
const DEFAULT_MAX_NET_RESPONSE_BYTES: usize = 1024 * 1024; // 1MiB
const MAX_STREAM_OUTPUTS_PER_CALLBACK: usize = 1024;
const MAX_STREAM_OUTPUT_BYTES_PER_CALLBACK: usize = 16 * 1024 * 1024;
const MAX_RETAINED_SCRIPT_LOG_ENTRIES: usize = 1024;

fn quick_js_error(error: js::Error) -> ScriptError {
    ScriptError::QuickJsError(error.to_string())
}

fn stream_js_error(error: js::Error) -> ScriptError {
    ScriptError::ExecutionFailed(error.to_string())
}

fn parse_stream_js_output(value: Value<'_>) -> Result<StreamScriptOutput> {
    if let Some(string) = value.as_string() {
        return string
            .to_string()
            .map(StreamScriptOutput::Raw)
            .map_err(stream_js_error);
    }
    let object: Object = value.get().map_err(stream_js_error)?;
    Ok(StreamScriptOutput::Event {
        id: object.get("id").map_err(stream_js_error)?,
        event: object.get("event").map_err(stream_js_error)?,
        data: object.get("data").map_err(stream_js_error)?,
        retry: object.get("retry").map_err(stream_js_error)?,
    })
}

fn parse_stream_js_outputs(value: Value<'_>) -> Result<Vec<StreamScriptOutput>> {
    if value.is_null() || value.is_undefined() {
        return Ok(Vec::new());
    }
    if value.is_array() {
        let array: Array = value.get().map_err(stream_js_error)?;
        if array.len() > MAX_STREAM_OUTPUTS_PER_CALLBACK {
            return Err(ScriptError::ExecutionFailed(format!(
                "stream callback output count exceeds {MAX_STREAM_OUTPUTS_PER_CALLBACK}"
            )));
        }
        let outputs: Vec<_> = array
            .iter::<Value>()
            .map(|value| parse_stream_js_output(value.map_err(stream_js_error)?))
            .collect::<Result<_>>()?;
        validate_stream_outputs(&outputs)?;
        return Ok(outputs);
    }
    let outputs = vec![parse_stream_js_output(value)?];
    validate_stream_outputs(&outputs)?;
    Ok(outputs)
}

fn validate_stream_outputs(outputs: &[StreamScriptOutput]) -> Result<()> {
    let bytes = outputs.iter().try_fold(0usize, |total, output| {
        let size = match output {
            StreamScriptOutput::Raw(raw) => raw.len(),
            StreamScriptOutput::Event {
                id, event, data, ..
            } => {
                id.as_ref().map_or(0, String::len)
                    + event.as_ref().map_or(0, String::len)
                    + data.len()
                    + 64
            }
        };
        total.checked_add(size).ok_or_else(|| {
            ScriptError::ExecutionFailed("stream callback output size overflow".to_string())
        })
    })?;
    if bytes > MAX_STREAM_OUTPUT_BYTES_PER_CALLBACK {
        return Err(ScriptError::ExecutionFailed(format!(
            "stream callback output exceeds {MAX_STREAM_OUTPUT_BYTES_PER_CALLBACK} bytes"
        )));
    }
    Ok(())
}

fn normalize_stream_js_step(value: Value<'_>) -> Result<StreamScriptStep> {
    if value.is_null() || value.is_undefined() || value.is_string() || value.is_array() {
        return Ok(StreamScriptStep {
            outputs: parse_stream_js_outputs(value)?,
            ..Default::default()
        });
    }

    let object: Object = value.get().map_err(stream_js_error)?;
    let is_step = object.contains_key("output").map_err(stream_js_error)?
        || object.contains_key("outputs").map_err(stream_js_error)?
        || object.contains_key("done").map_err(stream_js_error)?
        || object.contains_key("delayMs").map_err(stream_js_error)?;
    if !is_step {
        return Ok(StreamScriptStep {
            outputs: vec![parse_stream_js_output(object.into_value())?],
            ..Default::default()
        });
    }

    let outputs_value: Value = if object.contains_key("outputs").map_err(stream_js_error)? {
        object.get("outputs").map_err(stream_js_error)?
    } else if object.contains_key("output").map_err(stream_js_error)? {
        object.get("output").map_err(stream_js_error)?
    } else {
        Value::new_null(object.ctx().clone())
    };
    Ok(StreamScriptStep {
        outputs: parse_stream_js_outputs(outputs_value)?,
        delay_ms: object
            .get::<_, Option<u64>>("delayMs")
            .map_err(stream_js_error)?
            .unwrap_or(0),
        done: object
            .get::<_, Option<bool>>("done")
            .map_err(stream_js_error)?
            .unwrap_or(false),
    })
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct SandboxConfig {
    pub timeout_ms: u64,
    pub max_memory: usize,
    /// 当为 Some 时，启用 `file.xxx`，并将所有路径限制在该目录下（相对路径）。
    pub file_root: Option<PathBuf>,
    /// 额外允许访问的系统目录（绝对路径）。
    pub file_allowed_dirs: Vec<PathBuf>,
    /// 是否允许脚本发起网络请求（`net.xxx`）。
    pub allow_network: bool,
    /// 是否允许 `net.fetch` 访问回环、私网、链路本地和云元数据地址。
    pub allow_private_network: bool,
    pub network_timeout_ms: u64,
    pub max_file_bytes: usize,
    pub max_net_request_bytes: usize,
    pub max_net_response_bytes: usize,
}

fn bytes_to_hex_limited(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    let truncated = bytes.len() > max_bytes;
    let slice = &bytes[..bytes.len().min(max_bytes)];
    let mut out = String::with_capacity(slice.len().saturating_mul(2));
    for b in slice {
        use std::fmt::Write;
        let _ = write!(&mut out, "{:02x}", b);
    }
    (out, truncated)
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            timeout_ms: 10000,
            max_memory: 32 * 1024 * 1024,
            file_root: None,
            file_allowed_dirs: Vec::new(),
            allow_network: false,
            allow_private_network: false,
            network_timeout_ms: DEFAULT_NETWORK_TIMEOUT_MS,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_net_request_bytes: DEFAULT_MAX_NET_REQUEST_BYTES,
            max_net_response_bytes: DEFAULT_MAX_NET_RESPONSE_BYTES,
        }
    }
}

fn validate_net_fetch_target(
    url: &reqwest::Url,
    allow_private_network: bool,
) -> std::result::Result<(), String> {
    if allow_private_network {
        return Ok(());
    }

    let host = url
        .host_str()
        .ok_or_else(|| "net.fetch URL must include a host".to_string())?;
    let host_lower = host.trim_matches('.').to_ascii_lowercase();
    if host_lower == "localhost" || host_lower.ends_with(".localhost") {
        return Err("net.fetch target is not allowed: localhost is private".to_string());
    }

    let ip_host = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = ip_host.parse::<IpAddr>() {
        return validate_public_ip(ip);
    }

    let port = url
        .port_or_known_default()
        .ok_or_else(|| "net.fetch URL must include a port for unknown schemes".to_string())?;
    let resolved = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("resolve net.fetch target failed: {e}"))?;
    for addr in resolved {
        validate_public_ip(addr.ip())?;
    }
    Ok(())
}

fn validate_public_ip(ip: IpAddr) -> std::result::Result<(), String> {
    if is_private_netfetch_ip(ip) {
        Err(format!(
            "net.fetch target is not allowed: {ip} is private or non-routable"
        ))
    } else {
        Ok(())
    }
}

fn is_private_netfetch_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_multicast()
                || ip.is_documentation()
                || a == 0
                || a == 10
                || a == 127
                || (a == 100 && (64..=127).contains(&b))
                || (a == 169 && b == 254)
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 198 && (18..=19).contains(&b))
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || (segments[0] & 0xfe00) == 0xfc00
                || (segments[0] & 0xffc0) == 0xfe80
                || (segments[0] == 0x2001 && segments[1] == 0x0db8)
        }
    }
}

pub(crate) type WorkerIoBroker = std::sync::Arc<
    dyn Fn(WorkerIoRequest) -> std::result::Result<serde_json::Value, String> + Send + Sync,
>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(crate) enum WorkerIoRequest {
    FileReadText {
        path: String,
    },
    FileWriteText {
        path: String,
        content: String,
    },
    FileAppendText {
        path: String,
        content: String,
    },
    FileExists {
        path: String,
    },
    FileRemove {
        path: String,
    },
    FileListDir {
        path: Option<String>,
    },
    NetFetch {
        url: String,
        options_json: Option<String>,
    },
}

pub(crate) fn execute_worker_io(
    config: &SandboxConfig,
    req: WorkerIoRequest,
) -> std::result::Result<serde_json::Value, String> {
    match req {
        WorkerIoRequest::FileReadText { path } => {
            exec_file_read_text(config, &path).map(serde_json::Value::String)
        }
        WorkerIoRequest::FileWriteText { path, content } => {
            exec_file_write_text(config, &path, &content).map(serde_json::Value::Bool)
        }
        WorkerIoRequest::FileAppendText { path, content } => {
            exec_file_append_text(config, &path, &content).map(serde_json::Value::Bool)
        }
        WorkerIoRequest::FileExists { path } => {
            exec_file_exists(config, &path).map(serde_json::Value::Bool)
        }
        WorkerIoRequest::FileRemove { path } => {
            exec_file_remove(config, &path).map(serde_json::Value::Bool)
        }
        WorkerIoRequest::FileListDir { path } => exec_file_list_dir(config, path.as_deref())
            .and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string())),
        WorkerIoRequest::NetFetch { url, options_json } => {
            exec_net_fetch(config, &url, options_json.as_deref()).map(serde_json::Value::String)
        }
    }
}

fn ensure_file_root(config: &SandboxConfig) -> std::result::Result<(), String> {
    if let Some(ref root) = config.file_root {
        std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn exec_file_read_text(config: &SandboxConfig, path: &str) -> std::result::Result<String, String> {
    ensure_file_root(config)?;
    let full = resolve_file_path(
        config.file_root.as_deref(),
        &config.file_allowed_dirs,
        path,
        false,
    )
    .map_err(|e| e.to_string())?;
    let metadata = std::fs::metadata(&full).map_err(|e| e.to_string())?;
    let size = metadata.len() as usize;
    if size > config.max_file_bytes {
        return Err(format!(
            "文件过大: {} bytes (limit {})",
            size, config.max_file_bytes
        ));
    }
    std::fs::read_to_string(&full).map_err(|e| e.to_string())
}

fn exec_file_write_text(
    config: &SandboxConfig,
    path: &str,
    content: &str,
) -> std::result::Result<bool, String> {
    ensure_file_root(config)?;
    if content.len() > config.max_file_bytes {
        return Err(format!(
            "写入内容过大: {} bytes (limit {})",
            content.len(),
            config.max_file_bytes
        ));
    }
    let full = resolve_file_path(
        config.file_root.as_deref(),
        &config.file_allowed_dirs,
        path,
        true,
    )
    .map_err(|e| e.to_string())?;
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(&full, content).map_err(|e| e.to_string())?;
    Ok(true)
}

fn exec_file_append_text(
    config: &SandboxConfig,
    path: &str,
    content: &str,
) -> std::result::Result<bool, String> {
    use std::io::Write;
    ensure_file_root(config)?;
    if content.len() > config.max_file_bytes {
        return Err(format!(
            "追加内容过大: {} bytes (limit {})",
            content.len(),
            config.max_file_bytes
        ));
    }
    let full = resolve_file_path(
        config.file_root.as_deref(),
        &config.file_allowed_dirs,
        path,
        true,
    )
    .map_err(|e| e.to_string())?;
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&full)
        .map_err(|e| e.to_string())?;
    f.write_all(content.as_bytes()).map_err(|e| e.to_string())?;
    Ok(true)
}

fn exec_file_exists(config: &SandboxConfig, path: &str) -> std::result::Result<bool, String> {
    ensure_file_root(config)?;
    let full = resolve_file_path(
        config.file_root.as_deref(),
        &config.file_allowed_dirs,
        path,
        false,
    )
    .map_err(|e| e.to_string())?;
    Ok(full.exists())
}

fn exec_file_remove(config: &SandboxConfig, path: &str) -> std::result::Result<bool, String> {
    ensure_file_root(config)?;
    let full = resolve_file_path(
        config.file_root.as_deref(),
        &config.file_allowed_dirs,
        path,
        false,
    )
    .map_err(|e| e.to_string())?;
    if full.is_dir() {
        std::fs::remove_dir_all(&full).map_err(|e| e.to_string())?;
    } else if full.exists() {
        std::fs::remove_file(&full).map_err(|e| e.to_string())?;
    }
    Ok(true)
}

fn exec_file_list_dir(
    config: &SandboxConfig,
    path: Option<&str>,
) -> std::result::Result<Vec<String>, String> {
    ensure_file_root(config)?;
    let rel = path.unwrap_or(".");
    let full = resolve_file_path(
        config.file_root.as_deref(),
        &config.file_allowed_dirs,
        rel,
        false,
    )
    .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&full).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        if let Some(name) = entry.file_name().to_str() {
            out.push(name.to_string());
        }
    }
    out.sort();
    Ok(out)
}

fn exec_net_fetch(
    config: &SandboxConfig,
    url: &str,
    options_json: Option<&str>,
) -> std::result::Result<String, String> {
    if !config.allow_network {
        return Err("net API 未启用".to_string());
    }
    let parsed = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!("仅允许 http/https，当前为: {}", scheme));
    }

    let mut method = "GET".to_string();
    let mut headers = HashMap::<String, String>::new();
    let mut body: Option<String> = None;
    let mut body_bytes: Option<Vec<u8>> = None;
    let mut req_timeout_ms = config.network_timeout_ms;

    if let Some(json) = options_json {
        let v: JsonValue = serde_json::from_str(json).map_err(|e| e.to_string())?;
        if let Some(m) = v.get("method").and_then(|x| x.as_str()) {
            method = m.to_string();
        }
        if let Some(t) = v.get("timeoutMs").and_then(|x| x.as_u64()) {
            req_timeout_ms = t;
        }
        if let Some(h) = v.get("headers").and_then(|x| x.as_object()) {
            for (k, vv) in h {
                let val = vv
                    .as_str()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| vv.to_string());
                headers.insert(k.to_string(), val);
            }
        }
        if let Some(b) = v.get("body") {
            match b {
                JsonValue::Null => body = None,
                JsonValue::String(s) => body = Some(s.clone()),
                other => body = Some(other.to_string()),
            }
        }
        if let Some(b64) = v.get("bodyBase64").and_then(|x| x.as_str()) {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| e.to_string())?;
            body_bytes = Some(decoded);
            body = None;
        }
    }

    let body_len = body_bytes
        .as_ref()
        .map(|b| b.len())
        .or_else(|| body.as_ref().map(|b| b.len()));
    if let Some(len) = body_len {
        if len > config.max_net_request_bytes {
            return Err(format!(
                "请求体过大: {} bytes (limit {})",
                len, config.max_net_request_bytes
            ));
        }
    }

    validate_net_fetch_target(&parsed, config.allow_private_network)?;

    let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
    let client = bifrost_core::outbound_blocking_reqwest_client_builder()
        .timeout(std::time::Duration::from_millis(req_timeout_ms))
        .build()
        .map_err(|e| e.to_string())?;

    let mut req = client.request(m, parsed);
    for (k, v) in headers.iter() {
        req = req.header(k, v);
    }
    if let Some(b) = body_bytes {
        req = req.body(b);
    } else if let Some(b) = body {
        req = req.body(b);
    }

    let resp = req.send().map_err(|e| e.to_string())?;
    let status = resp.status();

    let mut resp_headers = HashMap::<String, String>::new();
    for (k, v) in resp.headers().iter() {
        resp_headers.insert(k.to_string(), v.to_str().unwrap_or("").to_string());
    }

    use std::io::Read;
    let mut buf = Vec::new();
    let mut limited = resp.take(config.max_net_response_bytes as u64);
    std::io::Read::read_to_end(&mut limited, &mut buf).map_err(|e| e.to_string())?;
    if buf.len() >= config.max_net_response_bytes {
        return Err(format!(
            "响应体过大，已达到限制: {} bytes",
            config.max_net_response_bytes
        ));
    }
    let body_text = String::from_utf8_lossy(&buf).to_string();

    let out = serde_json::json!({
        "status": status.as_u16(),
        "ok": status.is_success(),
        "headers": resp_headers,
        "body": body_text,
    });
    Ok(out.to_string())
}

pub struct Sandbox {
    pub(crate) client_app_lookup: Option<crate::ClientAppLookup>,
    pub(crate) io_broker: Option<WorkerIoBroker>,
    context: bifrost_sandbox::Sandbox,
    config: SandboxConfig,
}

impl Sandbox {
    pub fn new(config: SandboxConfig) -> Result<Self> {
        let context = bifrost_sandbox::Sandbox::new(
            config.max_memory,
            Duration::from_millis(config.timeout_ms),
        )
        .map_err(quick_js_error)?;

        if let Some(ref root) = config.file_root {
            std::fs::create_dir_all(root)?;
        }

        debug!(
            target: "bifrost::script",
            timeout_ms = config.timeout_ms,
            max_memory = config.max_memory,
            "Sandbox created with timeout and memory limits"
        );

        Ok(Self {
            client_app_lookup: None,
            io_broker: None,
            context,
            config,
        })
    }

    /// Worker-side constructor: never touches the host filesystem directly;
    /// `file.*` and `net.fetch` calls are brokered back to the parent process
    /// over stdio so the worker remains locked inside its OS kernel sandbox.
    pub(crate) fn new_worker(config: SandboxConfig, broker: WorkerIoBroker) -> Result<Self> {
        let context = bifrost_sandbox::Sandbox::new(
            config.max_memory,
            Duration::from_millis(config.timeout_ms),
        )
        .map_err(quick_js_error)?;

        Ok(Self {
            client_app_lookup: None,
            io_broker: Some(broker),
            context,
            config,
        })
    }

    fn check_and_return_timeout_error<T>(&self) -> Option<Result<T>> {
        if self.context.interrupted() {
            Some(Err(ScriptError::Timeout(self.config.timeout_ms)))
        } else {
            None
        }
    }

    pub fn execute_request_script(
        &mut self,
        script: &str,
        request: &RequestData,
        ctx: &ScriptContext,
    ) -> Result<(RequestModifications, Vec<ScriptLogEntry>)> {
        let logs = Rc::new(RefCell::new(Vec::new()));
        let modifications = Rc::new(RefCell::new(RequestModifications::default()));
        let request_headers = Rc::new(RefCell::new(request.headers.clone()));
        let request_body = Rc::new(RefCell::new(request.body.clone()));
        let request_method = Rc::new(RefCell::new(request.method.clone()));

        let eval_result = self.context.with(|js_ctx| {
            self.setup_log_object(
                &js_ctx,
                logs.clone(),
                ctx.script_name.clone(),
                ctx.request_id.clone(),
            )?;
            self.setup_ctx_object(&js_ctx, ctx, "request")?;
            self.setup_request_object(
                &js_ctx,
                request,
                request_headers.clone(),
                request_body.clone(),
                request_method.clone(),
            )?;
            self.setup_file_object(&js_ctx)?;
            self.setup_net_object(&js_ctx)?;

            if let Err(e) = js_ctx.eval::<(), _>(script) {
                let exc = js_ctx.catch();
                let err_detail = if exc.is_exception() || exc.is_error() {
                    if let Some(exc_obj) = exc.as_object() {
                        let msg = exc_obj.get::<_, String>("message").ok().unwrap_or_default();
                        let stack = exc_obj.get::<_, String>("stack").ok().unwrap_or_default();
                        if !msg.is_empty() {
                            if !stack.is_empty() {
                                format!("{}\n{}", msg, stack)
                            } else {
                                msg
                            }
                        } else {
                            format!("{:?}", exc)
                        }
                    } else if let Some(exc_str) = exc.clone().into_string() {
                        exc_str.to_string().unwrap_or_else(|_| format!("{:?}", exc))
                    } else {
                        format!("{:?}", exc)
                    }
                } else {
                    format!("{:?}", exc)
                };
                return Err(ScriptError::ExecutionFailed(format!(
                    "{}: {}",
                    e, err_detail
                )));
            }

            // Reading every enumerable field here would invoke clientApp
            // even when the script never touched it. Only copy mutations.
            let request_snapshot: String = js_ctx
                .eval("JSON.stringify(typeof request.toJSON === 'function' ? request : {method: request.method, headers: request.headers, body: request.body})")
                .map_err(|e| ScriptError::ExecutionFailed(e.to_string()))?;
            if let Ok(snapshot) = serde_json::from_str::<JsonValue>(&request_snapshot) {
                if let Some(obj) = snapshot.as_object() {
                    if let Some(method) = obj.get("method").and_then(|v| v.as_str()) {
                        *request_method.borrow_mut() = method.to_string();
                    }
                    match obj.get("body") {
                        Some(JsonValue::Null) | None => {
                            *request_body.borrow_mut() = None;
                        }
                        Some(value) => {
                            *request_body.borrow_mut() = Some(
                                value
                                    .as_str()
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| value.to_string()),
                            );
                        }
                    }
                    if let Some(headers) = obj.get("headers").and_then(|v| v.as_object()) {
                        let mut new_headers = HashMap::new();
                        for (k, v) in headers {
                            let value = v
                                .as_str()
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| v.to_string());
                            new_headers.insert(k.to_string(), value);
                        }
                        *request_headers.borrow_mut() = new_headers;
                    }
                }
            }

            Ok::<(), ScriptError>(())
        });

        if let Some(timeout_err) = self.check_and_return_timeout_error() {
            warn!(
                target: "bifrost::script",
                script_name = %ctx.script_name,
                timeout_ms = self.config.timeout_ms,
                "Script execution timed out"
            );
            return timeout_err;
        }

        eval_result?;

        let mut mods = modifications.borrow_mut();
        let headers = request_headers.borrow();
        let body = request_body.borrow();
        let method = request_method.borrow();

        if *headers != request.headers {
            mods.headers = Some(headers.clone());
        }
        if *body != request.body {
            mods.body = body.clone();
        }
        if *method != request.method {
            mods.method = Some(method.clone());
        }

        let logs_result = logs.borrow().clone();
        let mods_result = mods.clone();

        Ok((mods_result, logs_result))
    }

    pub fn execute_response_script(
        &mut self,
        script: &str,
        response: &ResponseData,
        ctx: &ScriptContext,
    ) -> Result<(ResponseModifications, Vec<ScriptLogEntry>)> {
        let logs = Rc::new(RefCell::new(Vec::new()));
        let modifications = Rc::new(RefCell::new(ResponseModifications::default()));
        let response_headers = Rc::new(RefCell::new(response.headers.clone()));
        let response_body = Rc::new(RefCell::new(response.body.clone()));
        let response_status = Rc::new(RefCell::new(response.status));
        let response_status_text = Rc::new(RefCell::new(response.status_text.clone()));

        let eval_result = self.context.with(|js_ctx| {
            self.setup_log_object(
                &js_ctx,
                logs.clone(),
                ctx.script_name.clone(),
                ctx.request_id.clone(),
            )?;
            self.setup_ctx_object(&js_ctx, ctx, "response")?;
            self.setup_response_object(
                &js_ctx,
                response,
                response_headers.clone(),
                response_body.clone(),
                response_status.clone(),
                response_status_text.clone(),
            )?;
            self.setup_file_object(&js_ctx)?;
            self.setup_net_object(&js_ctx)?;

            if let Err(e) = js_ctx.eval::<(), _>(script) {
                let exc = js_ctx.catch();
                let err_detail = if exc.is_exception() || exc.is_error() {
                    if let Some(exc_obj) = exc.as_object() {
                        let msg = exc_obj.get::<_, String>("message").ok().unwrap_or_default();
                        let stack = exc_obj.get::<_, String>("stack").ok().unwrap_or_default();
                        if !msg.is_empty() {
                            if !stack.is_empty() {
                                format!("{}\n{}", msg, stack)
                            } else {
                                msg
                            }
                        } else {
                            format!("{:?}", exc)
                        }
                    } else if let Some(exc_str) = exc.clone().into_string() {
                        exc_str.to_string().unwrap_or_else(|_| format!("{:?}", exc))
                    } else {
                        format!("{:?}", exc)
                    }
                } else {
                    format!("{:?}", exc)
                };
                return Err(ScriptError::ExecutionFailed(format!(
                    "{}: {}",
                    e, err_detail
                )));
            }

            let response_snapshot: String = js_ctx
                .eval("JSON.stringify(typeof response.toJSON === 'function' ? response : {status: response.status, statusText: response.statusText, headers: response.headers, body: response.body})")
                .map_err(|e| ScriptError::ExecutionFailed(e.to_string()))?;
            if let Ok(snapshot) = serde_json::from_str::<JsonValue>(&response_snapshot) {
                if let Some(obj) = snapshot.as_object() {
                    if let Some(status) = obj.get("status").and_then(|v| v.as_u64()) {
                        *response_status.borrow_mut() = status as u16;
                    }
                    if let Some(status_text) = obj.get("statusText").and_then(|v| v.as_str()) {
                        *response_status_text.borrow_mut() = status_text.to_string();
                    }
                    match obj.get("body") {
                        Some(JsonValue::Null) | None => {
                            *response_body.borrow_mut() = None;
                        }
                        Some(value) => {
                            *response_body.borrow_mut() = Some(
                                value
                                    .as_str()
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| value.to_string()),
                            );
                        }
                    }
                    if let Some(headers) = obj.get("headers").and_then(|v| v.as_object()) {
                        let mut new_headers = HashMap::new();
                        for (k, v) in headers {
                            let value = v
                                .as_str()
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| v.to_string());
                            new_headers.insert(k.to_string(), value);
                        }
                        *response_headers.borrow_mut() = new_headers;
                    }
                }
            }

            Ok::<(), ScriptError>(())
        });

        if let Some(timeout_err) = self.check_and_return_timeout_error() {
            warn!(
                target: "bifrost::script",
                script_name = %ctx.script_name,
                timeout_ms = self.config.timeout_ms,
                "Script execution timed out"
            );
            return timeout_err;
        }

        eval_result?;

        let mut mods = modifications.borrow_mut();
        let headers = response_headers.borrow();
        let body = response_body.borrow();
        let status = *response_status.borrow();
        let status_text = response_status_text.borrow();

        if *headers != response.headers {
            mods.headers = Some(headers.clone());
        }
        if *body != response.body {
            mods.body = body.clone();
        }
        if status != response.status {
            mods.status = Some(status);
        }
        if *status_text != response.status_text {
            mods.status_text = Some(status_text.clone());
        }

        let logs_result = logs.borrow().clone();
        let mods_result = mods.clone();

        Ok((mods_result, logs_result))
    }

    pub fn initialize_response_stream_script(
        &mut self,
        script: &str,
        response: &ResponseData,
        ctx: &ScriptContext,
    ) -> Result<(StreamScriptMode, StreamScriptStep)> {
        let logs = Rc::new(RefCell::new(Vec::new()));
        self.context.with(|js_ctx| {
            self.setup_log_object(
                &js_ctx,
                logs,
                ctx.script_name.clone(),
                ctx.request_id.clone(),
            )?;
            self.setup_ctx_object(&js_ctx, ctx, "stream_start")?;
            self.setup_response_object(
                &js_ctx,
                response,
                Rc::new(RefCell::new(response.headers.clone())),
                Rc::new(RefCell::new(response.body.clone())),
                Rc::new(RefCell::new(response.status)),
                Rc::new(RefCell::new(response.status_text.clone())),
            )?;
            let stream = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
            stream.set("mode", "transform").map_err(quick_js_error)?;
            js_ctx
                .globals()
                .set("stream", stream)
                .map_err(quick_js_error)?;
            js_ctx
                .eval::<(), _>(script)
                .map_err(|e| ScriptError::ExecutionFailed(e.to_string()))?;
            let mode: String = js_ctx
                .eval("String(stream.mode || 'transform')")
                .map_err(|e| ScriptError::ExecutionFailed(e.to_string()))?;
            let initial: Value = js_ctx
                .eval("stream.output")
                .map_err(|e| ScriptError::ExecutionFailed(e.to_string()))?;
            match mode.as_str() {
                "mock" => {
                    let has_next: bool = js_ctx
                        .eval("typeof stream.next === 'function'")
                        .map_err(|e| ScriptError::ExecutionFailed(e.to_string()))?;
                    if !has_next {
                        return Err(ScriptError::ExecutionFailed(
                            "mock stream requires stream.next callback".to_string(),
                        ));
                    }
                    Ok((StreamScriptMode::Mock, normalize_stream_js_step(initial)?))
                }
                "transform" => Ok((
                    StreamScriptMode::Transform,
                    normalize_stream_js_step(initial)?,
                )),
                _ => Err(ScriptError::ExecutionFailed(format!(
                    "unsupported stream.mode '{mode}'"
                ))),
            }
        })
    }

    pub fn execute_response_stream_callback(
        &mut self,
        callback: &str,
        phase: &str,
        event: Option<&StreamScriptEvent>,
    ) -> Result<StreamScriptStep> {
        self.context.with(|js_ctx| {
            let globals = js_ctx.globals();
            let ctx_obj: Object = globals.get("ctx").map_err(quick_js_error)?;
            ctx_obj.set("phase", phase).map_err(quick_js_error)?;
            let stream: Object = globals.get("stream").map_err(quick_js_error)?;
            let function: Option<Function> = stream.get(callback).map_err(quick_js_error)?;
            let Some(function) = function else {
                return Ok(StreamScriptStep::default());
            };
            let value: Value = if let Some(event) = event {
                let event_object = Object::new(js_ctx.clone()).map_err(stream_js_error)?;
                event_object
                    .set("id", event.id.clone())
                    .map_err(stream_js_error)?;
                event_object
                    .set("event", event.event.clone())
                    .map_err(stream_js_error)?;
                event_object
                    .set("data", event.data.clone())
                    .map_err(stream_js_error)?;
                event_object
                    .set("retry", event.retry)
                    .map_err(stream_js_error)?;
                stream
                    .set("event", event_object.clone())
                    .map_err(stream_js_error)?;
                let result = function.call((event_object,)).map_err(stream_js_error);
                stream
                    .set("event", Value::new_undefined(js_ctx.clone()))
                    .map_err(stream_js_error)?;
                result?
            } else {
                function.call(()).map_err(stream_js_error)?
            };
            normalize_stream_js_step(value)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn execute_decode_script(
        &mut self,
        script: &str,
        phase: &str,
        request: &RequestData,
        request_body_bytes: &[u8],
        response: &ResponseData,
        response_body_bytes: &[u8],
        ctx: &ScriptContext,
    ) -> Result<(DecodeOutput, Vec<ScriptLogEntry>)> {
        // 为避免把大体积二进制直接塞进 JS（尤其是 hex），这里对展示型字段做截断。
        const MAX_HEX_BYTES: usize = 256 * 1024;

        let logs = Rc::new(RefCell::new(Vec::new()));

        let eval_result = self.context.with(|js_ctx| {
            self.setup_log_object(
                &js_ctx,
                logs.clone(),
                ctx.script_name.clone(),
                ctx.request_id.clone(),
            )?;
            self.setup_ctx_object(&js_ctx, ctx, phase)?;

            if phase.eq_ignore_ascii_case("response") {
                // 响应阶段：仅提供 response（并在 response.request 中携带 request 快照）
                // 为兼容性，额外把 request 快照挂到全局 request（不包含二进制 body）
                self.setup_decode_request_snapshot_object(&js_ctx, &response.request)?;
                self.setup_decode_response_object(
                    &js_ctx,
                    response,
                    response_body_bytes,
                    MAX_HEX_BYTES,
                )?;
            } else {
                // 请求阶段：仅提供 request
                self.setup_decode_request_object(
                    &js_ctx,
                    request,
                    request_body_bytes,
                    MAX_HEX_BYTES,
                )?;
                js_ctx
                    .globals()
                    .set("response", Value::new_null(js_ctx.clone()))
                    .map_err(quick_js_error)?;
            }

            self.setup_file_object(&js_ctx)?;
            self.setup_net_object(&js_ctx)?;

            let out_val = match js_ctx.eval::<Value, _>(script) {
                Ok(v) => v,
                Err(e) => {
                    let exc = js_ctx.catch();
                    let err_detail = if exc.is_exception() || exc.is_error() {
                        if let Some(exc_obj) = exc.as_object() {
                            let msg = exc_obj.get::<_, String>("message").ok().unwrap_or_default();
                            let stack = exc_obj.get::<_, String>("stack").ok().unwrap_or_default();
                            if !msg.is_empty() {
                                if !stack.is_empty() {
                                    format!("{}\n{}", msg, stack)
                                } else {
                                    msg
                                }
                            } else {
                                format!("{:?}", exc)
                            }
                        } else if let Some(exc_str) = exc.clone().into_string() {
                            exc_str.to_string().unwrap_or_else(|_| format!("{:?}", exc))
                        } else {
                            format!("{:?}", exc)
                        }
                    } else {
                        format!("{:?}", exc)
                    };
                    return Err(ScriptError::ExecutionFailed(format!(
                        "{}: {}",
                        e, err_detail
                    )));
                }
            };

            let output = self.parse_decode_output_from_js(&js_ctx, out_val)?;
            Ok::<DecodeOutput, ScriptError>(output)
        });

        if let Some(timeout_err) = self.check_and_return_timeout_error() {
            warn!(
                target: "bifrost::script",
                script_name = %ctx.script_name,
                timeout_ms = self.config.timeout_ms,
                "Script execution timed out"
            );
            return timeout_err;
        }

        let output = eval_result?;
        let logs_result = logs.borrow().clone();
        Ok((output, logs_result))
    }

    fn setup_log_object(
        &self,
        js_ctx: &Ctx,
        logs: Rc<RefCell<Vec<ScriptLogEntry>>>,
        script_name: String,
        request_id: String,
    ) -> Result<()> {
        let log = Object::new(js_ctx.clone()).map_err(quick_js_error)?;

        for level in ["log", "debug", "info", "warn", "error"] {
            let logs_clone = logs.clone();
            let script_name_clone = script_name.clone();
            let request_id_clone = request_id.clone();
            let level_enum = match level {
                "log" => ScriptLogLevel::Info,
                "debug" => ScriptLogLevel::Debug,
                "info" => ScriptLogLevel::Info,
                "warn" => ScriptLogLevel::Warn,
                "error" => ScriptLogLevel::Error,
                _ => unreachable!(),
            };

            let func = Function::new(js_ctx.clone(), move |args: Rest<Value>| {
                let message = args
                    .0
                    .iter()
                    .map(|v| {
                        if let Some(s) = v.as_string() {
                            if let Ok(s) = s.to_string() {
                                return s;
                            }
                        }
                        format!("{:?}", v)
                    })
                    .collect::<Vec<_>>()
                    .join(" ");

                match level_enum {
                    ScriptLogLevel::Debug => {
                        debug!(
                            target: "bifrost::script",
                            script = %script_name_clone,
                            request_id = %request_id_clone,
                            "{}",
                            message
                        );
                    }
                    ScriptLogLevel::Info => {
                        info!(
                            target: "bifrost::script",
                            script = %script_name_clone,
                            request_id = %request_id_clone,
                            "{}",
                            message
                        );
                    }
                    ScriptLogLevel::Warn => {
                        warn!(
                            target: "bifrost::script",
                            script = %script_name_clone,
                            request_id = %request_id_clone,
                            "{}",
                            message
                        );
                    }
                    ScriptLogLevel::Error => {
                        error!(
                            target: "bifrost::script",
                            script = %script_name_clone,
                            request_id = %request_id_clone,
                            "{}",
                            message
                        );
                    }
                }

                let mut logs = logs_clone.borrow_mut();
                if logs.len() < MAX_RETAINED_SCRIPT_LOG_ENTRIES {
                    logs.push(ScriptLogEntry {
                        timestamp: chrono::Utc::now().timestamp_millis() as u64,
                        level: level_enum,
                        message,
                        args: None,
                    });
                }
            })
            .map_err(quick_js_error)?;

            log.set(level, func).map_err(quick_js_error)?;
        }

        let globals = js_ctx.globals();
        globals.set("log", log.clone()).map_err(quick_js_error)?;
        globals.set("console", log).map_err(quick_js_error)?;

        Ok(())
    }

    fn setup_ctx_object(
        &self,
        js_ctx: &Ctx,
        script_ctx: &ScriptContext,
        phase: &str,
    ) -> Result<()> {
        let ctx_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;

        ctx_obj
            .set("requestId", script_ctx.request_id.clone())
            .map_err(quick_js_error)?;
        ctx_obj
            .set("scriptName", script_ctx.script_name.clone())
            .map_err(quick_js_error)?;
        ctx_obj
            .set("scriptType", script_ctx.script_type.to_string())
            .map_err(quick_js_error)?;

        ctx_obj
            .set("phase", phase.to_string())
            .map_err(quick_js_error)?;

        let values_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
        for (k, v) in &script_ctx.values {
            values_obj
                .set(k.as_str(), v.clone())
                .map_err(quick_js_error)?;
        }
        ctx_obj.set("values", values_obj).map_err(quick_js_error)?;

        let rules_array = js::Array::new(js_ctx.clone()).map_err(quick_js_error)?;
        for (i, rule) in script_ctx.matched_rules.iter().enumerate() {
            let rule_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
            rule_obj
                .set("pattern", rule.pattern.clone())
                .map_err(quick_js_error)?;
            rule_obj
                .set("protocol", rule.protocol.clone())
                .map_err(quick_js_error)?;
            rule_obj
                .set("value", rule.value.clone())
                .map_err(quick_js_error)?;
            rules_array.set(i, rule_obj).map_err(quick_js_error)?;
        }
        ctx_obj
            .set("matchedRules", rules_array)
            .map_err(quick_js_error)?;

        let globals = js_ctx.globals();
        globals.set("ctx", ctx_obj).map_err(quick_js_error)?;

        Ok(())
    }

    fn setup_client_app<'js>(&self, req: &Object<'js>, request: &RequestData) -> Result<()> {
        use bifrost_sandbox::js::Accessor;
        let Some(lookup) = self
            .client_app_lookup
            .clone()
            .filter(|_| request.client_app.is_none())
        else {
            return req
                .set("clientApp", request.client_app.clone())
                .map_err(quick_js_error);
        };
        // Keep the normal enumerable, writable property. Don't infer intent
        // from source text: even a computed name or destructuring is a read.
        use bifrost_sandbox::js::{Property, This};
        let value = std::cell::OnceCell::new();
        req.prop(
            "clientApp",
            Accessor::from(move || value.get_or_init(|| lookup()).clone())
                .set(move |This(req): This<Object<'js>>, new: Value<'js>| {
                    req.prop(
                        "clientApp",
                        Property::from(new).writable().enumerable().configurable(),
                    )
                })
                .enumerable()
                .configurable(),
        )
        .map_err(quick_js_error)
    }

    fn setup_request_object(
        &self,
        js_ctx: &Ctx,
        request: &RequestData,
        _headers: Rc<RefCell<HashMap<String, String>>>,
        _body: Rc<RefCell<Option<String>>>,
        _method: Rc<RefCell<String>>,
    ) -> Result<()> {
        let req = Object::new(js_ctx.clone()).map_err(quick_js_error)?;

        req.set("url", request.url.clone())
            .map_err(quick_js_error)?;
        req.set("host", request.host.clone())
            .map_err(quick_js_error)?;
        req.set("path", request.path.clone())
            .map_err(quick_js_error)?;
        req.set("protocol", request.protocol.clone())
            .map_err(quick_js_error)?;
        req.set("clientIp", request.client_ip.clone())
            .map_err(quick_js_error)?;
        self.setup_client_app(&req, request)?;
        req.set("method", request.method.clone())
            .map_err(quick_js_error)?;

        let headers_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
        for (k, v) in &request.headers {
            headers_obj
                .set(k.as_str(), v.clone())
                .map_err(quick_js_error)?;
        }
        req.set("headers", headers_obj).map_err(quick_js_error)?;

        if let Some(b) = &request.body {
            req.set("body", b.clone()).map_err(quick_js_error)?;
        } else {
            req.set("body", Value::new_null(js_ctx.clone()))
                .map_err(quick_js_error)?;
        }

        let globals = js_ctx.globals();
        globals.set("request", req).map_err(quick_js_error)?;

        Ok(())
    }

    fn setup_response_object(
        &self,
        js_ctx: &Ctx,
        response: &ResponseData,
        _headers: Rc<RefCell<HashMap<String, String>>>,
        _body: Rc<RefCell<Option<String>>>,
        _status: Rc<RefCell<u16>>,
        _status_text: Rc<RefCell<String>>,
    ) -> Result<()> {
        let res = Object::new(js_ctx.clone()).map_err(quick_js_error)?;

        res.set("status", response.status).map_err(quick_js_error)?;
        res.set("statusText", response.status_text.clone())
            .map_err(quick_js_error)?;

        let headers_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
        for (k, v) in &response.headers {
            headers_obj
                .set(k.as_str(), v.clone())
                .map_err(quick_js_error)?;
        }
        res.set("headers", headers_obj).map_err(quick_js_error)?;

        if let Some(b) = &response.body {
            res.set("body", b.clone()).map_err(quick_js_error)?;
        } else {
            res.set("body", Value::new_null(js_ctx.clone()))
                .map_err(quick_js_error)?;
        }

        let req_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
        req_obj
            .set("url", response.request.url.clone())
            .map_err(quick_js_error)?;
        req_obj
            .set("method", response.request.method.clone())
            .map_err(quick_js_error)?;
        req_obj
            .set("host", response.request.host.clone())
            .map_err(quick_js_error)?;
        req_obj
            .set("path", response.request.path.clone())
            .map_err(quick_js_error)?;

        let req_headers_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
        for (k, v) in &response.request.headers {
            req_headers_obj
                .set(k.as_str(), v.clone())
                .map_err(quick_js_error)?;
        }
        req_obj
            .set("headers", req_headers_obj)
            .map_err(quick_js_error)?;

        if let Some(b) = &response.request.body {
            req_obj.set("body", b.clone()).map_err(quick_js_error)?;
        } else {
            req_obj
                .set("body", Value::new_null(js_ctx.clone()))
                .map_err(quick_js_error)?;
        }

        self.setup_client_app(&req_obj, &response.request)?;
        res.set("request", req_obj).map_err(quick_js_error)?;

        let globals = js_ctx.globals();
        globals.set("response", res).map_err(quick_js_error)?;

        Ok(())
    }

    fn setup_decode_request_object(
        &self,
        js_ctx: &Ctx,
        request: &RequestData,
        body_bytes: &[u8],
        max_inline_bytes: usize,
    ) -> Result<()> {
        let req = Object::new(js_ctx.clone()).map_err(quick_js_error)?;

        req.set("url", request.url.clone())
            .map_err(quick_js_error)?;
        req.set("host", request.host.clone())
            .map_err(quick_js_error)?;
        req.set("path", request.path.clone())
            .map_err(quick_js_error)?;
        req.set("protocol", request.protocol.clone())
            .map_err(quick_js_error)?;
        req.set("clientIp", request.client_ip.clone())
            .map_err(quick_js_error)?;
        self.setup_client_app(&req, request)?;
        req.set("method", request.method.clone())
            .map_err(quick_js_error)?;

        let headers_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
        for (k, v) in &request.headers {
            headers_obj
                .set(k.as_str(), v.clone())
                .map_err(quick_js_error)?;
        }
        req.set("headers", headers_obj).map_err(quick_js_error)?;

        let (body_hex, body_hex_truncated) = bytes_to_hex_limited(body_bytes, max_inline_bytes);
        let body_text =
            String::from_utf8_lossy(&body_bytes[..body_bytes.len().min(max_inline_bytes)])
                .to_string();
        let body_text_truncated = body_bytes.len() > max_inline_bytes;

        req.set("body", body_text).map_err(quick_js_error)?;
        req.set("bodySize", body_bytes.len() as u64)
            .map_err(quick_js_error)?;
        req.set("bodyHex", body_hex).map_err(quick_js_error)?;
        req.set(
            "bodyBase64",
            base64::engine::general_purpose::STANDARD.encode(body_bytes),
        )
        .map_err(quick_js_error)?;
        req.set("bodyHexTruncated", body_hex_truncated)
            .map_err(quick_js_error)?;
        req.set("bodyTextTruncated", body_text_truncated)
            .map_err(quick_js_error)?;

        let globals = js_ctx.globals();
        globals.set("request", req).map_err(quick_js_error)?;

        Ok(())
    }

    fn setup_decode_request_snapshot_object(
        &self,
        js_ctx: &Ctx,
        request: &RequestData,
    ) -> Result<()> {
        let req = Object::new(js_ctx.clone()).map_err(quick_js_error)?;

        req.set("url", request.url.clone())
            .map_err(quick_js_error)?;
        req.set("host", request.host.clone())
            .map_err(quick_js_error)?;
        req.set("path", request.path.clone())
            .map_err(quick_js_error)?;
        req.set("protocol", request.protocol.clone())
            .map_err(quick_js_error)?;
        req.set("clientIp", request.client_ip.clone())
            .map_err(quick_js_error)?;
        self.setup_client_app(&req, request)?;
        req.set("method", request.method.clone())
            .map_err(quick_js_error)?;

        let headers_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
        for (k, v) in &request.headers {
            headers_obj
                .set(k.as_str(), v.clone())
                .map_err(quick_js_error)?;
        }
        req.set("headers", headers_obj).map_err(quick_js_error)?;

        req.set("body", Value::new_null(js_ctx.clone()))
            .map_err(quick_js_error)?;
        req.set("bodySize", 0u64).map_err(quick_js_error)?;
        req.set("bodyHex", "".to_string()).map_err(quick_js_error)?;
        req.set("bodyBase64", "".to_string())
            .map_err(quick_js_error)?;
        req.set("bodyHexTruncated", false).map_err(quick_js_error)?;
        req.set("bodyTextTruncated", false)
            .map_err(quick_js_error)?;

        let globals = js_ctx.globals();
        globals.set("request", req).map_err(quick_js_error)?;

        Ok(())
    }

    fn setup_decode_response_object(
        &self,
        js_ctx: &Ctx,
        response: &ResponseData,
        body_bytes: &[u8],
        max_inline_bytes: usize,
    ) -> Result<()> {
        let res = Object::new(js_ctx.clone()).map_err(quick_js_error)?;

        res.set("status", response.status).map_err(quick_js_error)?;
        res.set("statusText", response.status_text.clone())
            .map_err(quick_js_error)?;

        let headers_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
        for (k, v) in &response.headers {
            headers_obj
                .set(k.as_str(), v.clone())
                .map_err(quick_js_error)?;
        }
        res.set("headers", headers_obj).map_err(quick_js_error)?;

        let (body_hex, body_hex_truncated) = bytes_to_hex_limited(body_bytes, max_inline_bytes);
        let body_text =
            String::from_utf8_lossy(&body_bytes[..body_bytes.len().min(max_inline_bytes)])
                .to_string();
        let body_text_truncated = body_bytes.len() > max_inline_bytes;

        res.set("body", body_text).map_err(quick_js_error)?;
        res.set("bodySize", body_bytes.len() as u64)
            .map_err(quick_js_error)?;
        res.set("bodyHex", body_hex).map_err(quick_js_error)?;
        res.set(
            "bodyBase64",
            base64::engine::general_purpose::STANDARD.encode(body_bytes),
        )
        .map_err(quick_js_error)?;
        res.set("bodyHexTruncated", body_hex_truncated)
            .map_err(quick_js_error)?;
        res.set("bodyTextTruncated", body_text_truncated)
            .map_err(quick_js_error)?;

        let req_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
        req_obj
            .set("url", response.request.url.clone())
            .map_err(quick_js_error)?;
        req_obj
            .set("method", response.request.method.clone())
            .map_err(quick_js_error)?;
        req_obj
            .set("host", response.request.host.clone())
            .map_err(quick_js_error)?;
        req_obj
            .set("path", response.request.path.clone())
            .map_err(quick_js_error)?;
        req_obj
            .set("protocol", response.request.protocol.clone())
            .map_err(quick_js_error)?;
        req_obj
            .set("clientIp", response.request.client_ip.clone())
            .map_err(quick_js_error)?;
        self.setup_client_app(&req_obj, &response.request)?;

        let req_headers_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;
        for (k, v) in &response.request.headers {
            req_headers_obj
                .set(k.as_str(), v.clone())
                .map_err(quick_js_error)?;
        }
        req_obj
            .set("headers", req_headers_obj)
            .map_err(quick_js_error)?;

        res.set("request", req_obj).map_err(quick_js_error)?;

        let globals = js_ctx.globals();
        globals.set("response", res).map_err(quick_js_error)?;

        Ok(())
    }

    fn parse_decode_output_from_js<'js>(
        &self,
        js_ctx: &Ctx<'js>,
        out_val: Value<'js>,
    ) -> Result<DecodeOutput> {
        let mut v = out_val;
        if v.is_undefined() || v.is_null() {
            if let Ok(v2) = js_ctx.eval::<Value, _>("ctx.output") {
                if !v2.is_undefined() && !v2.is_null() {
                    v = v2;
                }
            }
        }
        if v.is_undefined() || v.is_null() {
            if let Ok(v2) = js_ctx.eval::<Value, _>("output") {
                if !v2.is_undefined() && !v2.is_null() {
                    v = v2;
                }
            }
        }

        if v.is_undefined() || v.is_null() {
            return Err(ScriptError::ExecutionFailed(
                "decode 脚本未输出结果：请返回 {data,code,msg} 或设置 ctx.output/output"
                    .to_string(),
            ));
        }

        // 允许直接返回 JSON 字符串
        let json_text = if let Some(s) = v.clone().into_string() {
            s.to_string()
                .map_err(|e| ScriptError::ExecutionFailed(e.to_string()))?
        } else {
            let globals = js_ctx.globals();
            globals
                .set("__bifrost_decode_output", v)
                .map_err(quick_js_error)?;
            js_ctx
                .eval::<String, _>("JSON.stringify(__bifrost_decode_output)")
                .map_err(|e| ScriptError::ExecutionFailed(e.to_string()))?
        };

        let parsed: JsonValue = serde_json::from_str(&json_text).map_err(|e| {
            ScriptError::ExecutionFailed(format!("decode 输出不是有效 JSON: {}", e))
        })?;
        let obj = parsed.as_object().ok_or_else(|| {
            ScriptError::ExecutionFailed("decode 输出必须是 JSON object".to_string())
        })?;

        let code = obj
            .get("code")
            .and_then(|v| v.as_str())
            .ok_or_else(|| {
                ScriptError::ExecutionFailed("decode 输出缺少字符串字段 code".to_string())
            })?
            .to_string();
        let data = obj
            .get("data")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let msg = obj
            .get("msg")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        Ok(DecodeOutput { data, code, msg })
    }

    fn setup_file_object(&self, js_ctx: &Ctx) -> Result<()> {
        let file_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;

        let enabled = self.config.file_root.is_some() || !self.config.file_allowed_dirs.is_empty();
        file_obj.set("enabled", enabled).map_err(quick_js_error)?;

        let cfg = self.config.clone();
        let broker = self.io_broker.clone();
        let read_text = Function::new(js_ctx.clone(), move |path: String| -> js::Result<String> {
            if let Some(ref broker) = broker {
                let val = broker(WorkerIoRequest::FileReadText { path })
                    .map_err(|e| js_err("file", "readText", e))?;
                return val
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| js_err("file", "readText", "invalid host file reply"));
            }
            exec_file_read_text(&cfg, &path).map_err(|e| js_err("file", "readText", e))
        });
        file_obj
            .set("readText", read_text)
            .map_err(quick_js_error)?;

        let cfg = self.config.clone();
        let broker = self.io_broker.clone();
        let write_text = Function::new(
            js_ctx.clone(),
            move |path: String, content: String| -> js::Result<bool> {
                if let Some(ref broker) = broker {
                    let val = broker(WorkerIoRequest::FileWriteText { path, content })
                        .map_err(|e| js_err("file", "writeText", e))?;
                    return val
                        .as_bool()
                        .ok_or_else(|| js_err("file", "writeText", "invalid host file reply"));
                }
                exec_file_write_text(&cfg, &path, &content)
                    .map_err(|e| js_err("file", "writeText", e))
            },
        );
        file_obj
            .set("writeText", write_text)
            .map_err(quick_js_error)?;

        let cfg = self.config.clone();
        let broker = self.io_broker.clone();
        let append_text = Function::new(
            js_ctx.clone(),
            move |path: String, content: String| -> js::Result<bool> {
                if let Some(ref broker) = broker {
                    let val = broker(WorkerIoRequest::FileAppendText { path, content })
                        .map_err(|e| js_err("file", "appendText", e))?;
                    return val
                        .as_bool()
                        .ok_or_else(|| js_err("file", "appendText", "invalid host file reply"));
                }
                exec_file_append_text(&cfg, &path, &content)
                    .map_err(|e| js_err("file", "appendText", e))
            },
        );
        file_obj
            .set("appendText", append_text)
            .map_err(quick_js_error)?;

        let cfg = self.config.clone();
        let broker = self.io_broker.clone();
        let exists = Function::new(js_ctx.clone(), move |path: String| -> js::Result<bool> {
            if let Some(ref broker) = broker {
                let val = broker(WorkerIoRequest::FileExists { path })
                    .map_err(|e| js_err("file", "exists", e))?;
                return val
                    .as_bool()
                    .ok_or_else(|| js_err("file", "exists", "invalid host file reply"));
            }
            exec_file_exists(&cfg, &path).map_err(|e| js_err("file", "exists", e))
        });
        file_obj.set("exists", exists).map_err(quick_js_error)?;

        let cfg = self.config.clone();
        let broker = self.io_broker.clone();
        let remove = Function::new(js_ctx.clone(), move |path: String| -> js::Result<bool> {
            if let Some(ref broker) = broker {
                let val = broker(WorkerIoRequest::FileRemove { path })
                    .map_err(|e| js_err("file", "remove", e))?;
                return val
                    .as_bool()
                    .ok_or_else(|| js_err("file", "remove", "invalid host file reply"));
            }
            exec_file_remove(&cfg, &path).map_err(|e| js_err("file", "remove", e))
        });
        file_obj.set("remove", remove).map_err(quick_js_error)?;

        let cfg = self.config.clone();
        let broker = self.io_broker.clone();
        let list_dir = Function::new(
            js_ctx.clone(),
            move |path: Option<String>| -> js::Result<Vec<String>> {
                if let Some(ref broker) = broker {
                    let val = broker(WorkerIoRequest::FileListDir { path })
                        .map_err(|e| js_err("file", "listDir", e))?;
                    return serde_json::from_value(val).map_err(|e| js_err("file", "listDir", e));
                }
                exec_file_list_dir(&cfg, path.as_deref()).map_err(|e| js_err("file", "listDir", e))
            },
        );
        file_obj.set("listDir", list_dir).map_err(quick_js_error)?;

        let globals = js_ctx.globals();
        globals.set("file", file_obj).map_err(quick_js_error)?;

        Ok(())
    }

    fn setup_net_object(&self, js_ctx: &Ctx) -> Result<()> {
        let net_obj = Object::new(js_ctx.clone()).map_err(quick_js_error)?;

        net_obj
            .set("enabled", self.config.allow_network)
            .map_err(quick_js_error)?;

        let cfg = self.config.clone();
        let broker = self.io_broker.clone();

        // 说明：由于 QuickJS 在当前模式下为同步执行，网络接口采用阻塞请求，并返回 JSON 字符串。
        // JS 侧可用 JSON.parse(...) 获取结构化结果。
        let fetch = Function::new(
            js_ctx.clone(),
            move |url: String, options_json: Option<String>| -> js::Result<String> {
                if let Some(ref broker) = broker {
                    let val = broker(WorkerIoRequest::NetFetch { url, options_json })
                        .map_err(|e| js_err("net", "fetch", e))?;
                    return val
                        .as_str()
                        .map(str::to_string)
                        .ok_or_else(|| js_err("net", "fetch", "invalid host net reply"));
                }
                exec_net_fetch(&cfg, &url, options_json.as_deref())
                    .map_err(|e| js_err("net", "fetch", e))
            },
        );

        net_obj.set("fetch", fetch).map_err(quick_js_error)?;
        // alias
        let fetch_alias: Function = net_obj.get("fetch").map_err(quick_js_error)?;
        net_obj
            .set("request", fetch_alias)
            .map_err(quick_js_error)?;

        let globals = js_ctx.globals();
        globals.set("net", net_obj).map_err(quick_js_error)?;

        Ok(())
    }
}

fn js_err<E: std::fmt::Display>(from: &'static str, to: &'static str, e: E) -> js::Error {
    js::Error::new_from_js_message(from, to, e.to_string())
}

fn resolve_file_path(
    primary_dir: Option<&Path>,
    allowed_dirs: &[PathBuf],
    user_path: &str,
    for_write: bool,
) -> std::io::Result<PathBuf> {
    if user_path.is_empty() {
        return Err(std::io::Error::other("路径不能为空"));
    }

    // 允许访问的根目录集合：primary_dir + allowed_dirs
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(p) = primary_dir {
        roots.push(p.to_path_buf());
    }
    roots.extend(allowed_dirs.iter().cloned());

    if roots.is_empty() {
        return Err(std::io::Error::other("file API 未启用"));
    }

    let p = Path::new(user_path);

    if p.is_absolute() {
        return resolve_under_roots(p, &roots, for_write);
    }

    // 相对路径：禁止 .. 等跳转
    for c in p.components() {
        match c {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir => return Err(std::io::Error::other("不允许使用 ..")),
            Component::RootDir | Component::Prefix(_) => {
                return Err(std::io::Error::other("不允许根路径/前缀"))
            }
        }
    }

    // 相对路径的落点目录：优先 primary_dir，否则使用 allowed_dirs 的第一个
    let base = primary_dir
        .or_else(|| allowed_dirs.first().map(|p| p.as_path()))
        .ok_or_else(|| std::io::Error::other("未配置可用目录"))?;

    resolve_under_roots(&base.join(p), &roots, for_write)
}

fn resolve_under_roots(
    path: &Path,
    roots: &[PathBuf],
    for_write: bool,
) -> std::io::Result<PathBuf> {
    let root_canons: Vec<PathBuf> = roots
        .iter()
        .map(|r| r.canonicalize().unwrap_or_else(|_| r.to_path_buf()))
        .collect();

    if path.exists() {
        let canon = path.canonicalize()?;
        if !root_canons.iter().any(|r| canon.starts_with(r)) {
            return Err(std::io::Error::other("路径超出允许目录范围"));
        }
        return Ok(canon);
    }

    // 不存在时：通过最近存在的父目录做一次 canonicalize 校验（防止符号链接逃逸）
    let mut parent = path.parent();
    while let Some(p) = parent {
        if p.exists() {
            let canon_parent = p.canonicalize()?;
            if !root_canons.iter().any(|r| canon_parent.starts_with(r)) {
                return Err(std::io::Error::other("路径超出允许目录范围"));
            }
            return Ok(path.to_path_buf());
        }
        parent = p.parent();
    }

    // 没有任何已存在的父目录，无法判断
    if for_write {
        Err(std::io::Error::other("目标路径父目录不存在"))
    } else {
        Ok(path.to_path_buf())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sandbox_creation() {
        let sandbox = Sandbox::new(SandboxConfig::default());
        assert!(sandbox.is_ok());
    }

    #[test]
    fn quick_js_setup_error_preserves_the_runtime_diagnostic() {
        let sandbox = Sandbox::new(SandboxConfig::default()).unwrap();
        let context = sandbox.context;
        context.with(|ctx| {
            let frozen: Object = ctx.eval("Object.freeze({ status: 200 })").unwrap();
            let err = frozen.set("status", 201).unwrap_err();
            let expected = err.to_string();
            assert!(
                matches!(quick_js_error(err), ScriptError::QuickJsError(message) if message == expected)
            );
        });
    }

    fn stream_test_response() -> ResponseData {
        ResponseData {
            status: 200,
            status_text: "OK".to_string(),
            headers: HashMap::new(),
            body: None,
            request: RequestData::default(),
        }
    }

    fn stream_test_context() -> ScriptContext {
        ScriptContext {
            request_id: "sandbox-stream".to_string(),
            script_name: "sandbox-stream".to_string(),
            script_type: ScriptType::Response,
            values: HashMap::new(),
            matched_rules: vec![],
        }
    }

    #[test]
    fn stream_step_normalization_covers_raw_event_array_and_metadata() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();
        let (mode, initial) = sandbox
            .initialize_response_stream_script(
                r#"
                    stream.mode = "transform";
                    stream.output = {
                        outputs: ["data: raw\\n\\n", { id: "1", event: "delta", data: "x", retry: 10 }],
                        delayMs: 12,
                        done: true
                    };
                    stream.onEnd = () => ({ data: "finished" });
                "#,
                &stream_test_response(),
                &stream_test_context(),
            )
            .unwrap();
        assert_eq!(mode, StreamScriptMode::Transform);
        assert_eq!(initial.outputs.len(), 2);
        assert_eq!(initial.delay_ms, 12);
        assert!(initial.done);
        assert_eq!(
            sandbox
                .execute_response_stream_callback("missing", "stream_end", None)
                .unwrap(),
            StreamScriptStep::default()
        );
        assert_eq!(
            sandbox
                .execute_response_stream_callback("onEnd", "stream_end", None)
                .unwrap()
                .outputs
                .len(),
            1
        );
    }

    #[test]
    fn stream_initialization_rejects_bad_modes_and_unproductive_mock() {
        for (script, expected) in [
            ("stream.mode = 'invalid';", "unsupported stream.mode"),
            ("stream.mode = 'mock';", "requires stream.next"),
        ] {
            let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();
            let error = sandbox
                .initialize_response_stream_script(
                    script,
                    &stream_test_response(),
                    &stream_test_context(),
                )
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn stream_outputs_enforce_count_and_byte_limits() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();
        sandbox
            .initialize_response_stream_script(
                r#"
                    stream.mode = "transform";
                    stream.onEvent = event => {
                        if (event.data === "count") return Array(1025).fill("x");
                        return "x".repeat(16 * 1024 * 1024 + 1);
                    };
                "#,
                &stream_test_response(),
                &stream_test_context(),
            )
            .unwrap();
        for (data, expected) in [("count", "output count"), ("bytes", "output exceeds")] {
            let error = sandbox
                .execute_response_stream_callback(
                    "onEvent",
                    "stream_event",
                    Some(&StreamScriptEvent {
                        data: data.to_string(),
                        ..Default::default()
                    }),
                )
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn stream_event_global_is_available_and_cleared() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();
        sandbox
            .initialize_response_stream_script(
                r#"
                    stream.onEvent = event => ({ data: stream.event.data + ":" + event.data });
                    stream.onEnd = () => ({ data: String(stream.event) });
                "#,
                &stream_test_response(),
                &stream_test_context(),
            )
            .unwrap();
        let step = sandbox
            .execute_response_stream_callback(
                "onEvent",
                "stream_event",
                Some(&StreamScriptEvent {
                    data: "value".to_string(),
                    ..Default::default()
                }),
            )
            .unwrap();
        assert!(
            matches!(&step.outputs[0], StreamScriptOutput::Event { data, .. } if data == "value:value")
        );
        let end = sandbox
            .execute_response_stream_callback("onEnd", "stream_end", None)
            .unwrap();
        assert!(
            matches!(&end.outputs[0], StreamScriptOutput::Event { data, .. } if data == "undefined")
        );
    }

    #[test]
    fn test_validate_net_fetch_target_allows_private_when_opted_in() {
        let url = reqwest::Url::parse("http://127.0.0.1/admin").unwrap();
        assert!(validate_net_fetch_target(&url, true).is_ok());
    }

    #[test]
    fn test_validate_net_fetch_target_rejects_missing_and_localhost_hosts() {
        let missing_host = reqwest::Url::parse("mailto:user@example.com").unwrap();
        let err = validate_net_fetch_target(&missing_host, false).unwrap_err();
        assert!(err.contains("host"));

        for host in ["localhost", "service.localhost", "localhost."] {
            let url = reqwest::Url::parse(&format!("http://{host}/")).unwrap();
            let err = validate_net_fetch_target(&url, false).unwrap_err();
            assert!(err.contains("localhost"));
        }
    }

    #[test]
    fn test_validate_public_ip_rejects_private_and_non_routable_ranges() {
        for ip in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "192.168.1.1",
            "198.18.0.1",
            "224.0.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
        ] {
            let parsed: IpAddr = ip.parse().unwrap();
            assert!(
                is_private_netfetch_ip(parsed),
                "expected {ip} to be blocked"
            );
            assert!(validate_public_ip(parsed).is_err());
        }
    }

    #[test]
    fn test_validate_public_ip_allows_public_ranges() {
        for ip in ["8.8.8.8", "1.1.1.1", "2001:4860:4860::8888"] {
            let parsed: IpAddr = ip.parse().unwrap();
            assert!(
                !is_private_netfetch_ip(parsed),
                "expected {ip} to be public"
            );
            assert!(validate_public_ip(parsed).is_ok());
        }
    }

    #[test]
    fn test_simple_script() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();
        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: Some("test".to_string()),
            headers: HashMap::new(),
            body: None,
        };

        let ctx = ScriptContext {
            request_id: "test-123".to_string(),
            script_name: "test".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            log.info("Processing request: " + request.url);
        "#;

        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_ok());

        let (_, logs) = result.unwrap();
        assert_eq!(logs.len(), 1);
        assert!(logs[0].message.contains("example.com"));
    }

    #[test]
    fn test_ctx_values_access() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();
        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };

        let mut values = HashMap::new();
        values.insert("API_TOKEN".to_string(), "secret-token".to_string());

        let matched_rules = vec![MatchedRuleInfo {
            pattern: "/api/*".to_string(),
            protocol: "https".to_string(),
            value: "backend".to_string(),
        }];

        let ctx = ScriptContext {
            request_id: "test-123".to_string(),
            script_name: "test".to_string(),
            script_type: ScriptType::Request,
            values,
            matched_rules,
        };

        let script = r#"
            var token = ctx.values.API_TOKEN;
            var rule = ctx.matchedRules[0];
            log.info("Token: " + token + ", rule=" + rule.pattern + "/" + rule.protocol + "/" + rule.value);
        "#;

        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_ok());

        let (_, logs) = result.unwrap();
        assert_eq!(logs.len(), 1);
        let msg = &logs[0].message;
        assert!(msg.contains("secret-token"));
        assert!(msg.contains("rule=/api/*"));
    }

    #[test]
    fn test_infinite_loop_timeout() {
        let mut sandbox = Sandbox::new(SandboxConfig {
            timeout_ms: 100,
            max_memory: 16 * 1024 * 1024,
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };

        let ctx = ScriptContext {
            request_id: "test-timeout".to_string(),
            script_name: "timeout-test".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            while(true) {}
        "#;

        let start = std::time::Instant::now();
        let result = sandbox.execute_request_script(script, &request, &ctx);
        let elapsed = start.elapsed();

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ScriptError::Timeout(_)));
        assert!(
            elapsed.as_millis() < 500,
            "Timeout should trigger within 500ms, took {:?}",
            elapsed
        );
    }

    #[test]
    fn test_cpu_intensive_timeout() {
        let mut sandbox = Sandbox::new(SandboxConfig {
            timeout_ms: 100,
            max_memory: 16 * 1024 * 1024,
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };

        let ctx = ScriptContext {
            request_id: "test-cpu".to_string(),
            script_name: "cpu-test".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            var sum = 0;
            for (var i = 0; i < 1000000000; i++) {
                sum += i;
            }
        "#;

        let start = std::time::Instant::now();
        let result = sandbox.execute_request_script(script, &request, &ctx);
        let elapsed = start.elapsed();

        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ScriptError::Timeout(_)));
        assert!(
            elapsed.as_millis() < 500,
            "Timeout should trigger within 500ms, took {:?}",
            elapsed
        );
    }

    #[test]
    fn test_file_read_write_in_sandbox() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut sandbox = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            file_allowed_dirs: vec![],
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: Some("test".to_string()),
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "test-file".to_string(),
            script_name: "file-test".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            file.writeText("state/hello.txt", "hello");
            var v = file.readText("state/hello.txt");
            log.info("file:", v);
        "#;

        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_ok());
        let (_, logs) = result.unwrap();
        assert!(logs.iter().any(|l| l.message.contains("hello")));
        assert!(tmp.path().join("state/hello.txt").exists());
    }

    #[test]
    fn test_file_path_traversal_denied() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut sandbox = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            file_allowed_dirs: vec![],
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "test-file".to_string(),
            script_name: "file-test".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        // 说明：当前实现禁止相对路径的 ..，避免逃逸
        let script = r#"
            file.readText("../evil.txt");
        "#;
        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("不允许") || err.contains("sandbox"));
    }

    #[test]
    fn test_file_absolute_path_allowed_when_configured() {
        let tmp = tempfile::TempDir::new().unwrap();
        let allow_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(allow_dir.path().join("a.txt"), "ok").unwrap();

        let mut sandbox = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            file_allowed_dirs: vec![allow_dir.path().to_path_buf()],
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "test-file".to_string(),
            script_name: "file-test".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let abs = allow_dir.path().join("a.txt").to_string_lossy().to_string();
        let script = format!(
            r#"
            var v = file.readText("{}");
            log.info("abs:", v);
            "#,
            abs.replace('\\', "\\\\")
        );

        let result = sandbox.execute_request_script(&script, &request, &ctx);
        assert!(result.is_ok());
        let (_, logs) = result.unwrap();
        assert!(logs.iter().any(|l| l.message.contains("ok")));
    }

    // ---------------------------------------------------------------------
    // Shared helpers for the expanded sandbox coverage tests below.
    // ---------------------------------------------------------------------
    fn req(method: &str) -> RequestData {
        RequestData {
            url: "https://example.com/api".to_string(),
            method: method.to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: Some("test".to_string()),
            headers: HashMap::new(),
            body: None,
        }
    }

    fn resp(status: u16) -> ResponseData {
        ResponseData {
            status,
            status_text: "OK".to_string(),
            headers: HashMap::new(),
            body: Some("original".to_string()),
            request: req("GET"),
        }
    }

    fn ctx(ty: ScriptType) -> ScriptContext {
        ScriptContext {
            request_id: "rid".to_string(),
            script_name: "s".to_string(),
            script_type: ty,
            values: HashMap::new(),
            matched_rules: vec![],
        }
    }

    // ----- request script mutations -----
    #[test]
    fn client_app_lookup_is_lazy_even_for_dynamic_scripts() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let count = Arc::new(AtomicUsize::new(0));
        let reads = count.clone();
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        sb.client_app_lookup = Some(Arc::new(move || {
            reads.fetch_add(1, Ordering::Relaxed);
            Some("Browser".to_owned())
        }));
        let mut request = req("GET");
        request.client_app = None;
        let scripts = [
            (
                "if (false) request.clientApp; request.body = request.method;",
                "GET",
                0,
            ),
            (
                "request.clientApp = {n:42}; request.body = String(request.clientApp.n);",
                "42",
                0,
            ),
            (
                "const {clientApp:app} = request; request.body = app + request['client' + 'App'];",
                "BrowserBrowser",
                1,
            ),
        ];
        for (script, body, expected) in scripts {
            let (mods, _) = sb
                .execute_request_script(script, &request, &ctx(ScriptType::Request))
                .unwrap();
            assert_eq!(mods.body.as_deref(), Some(body));
            assert_eq!(count.load(Ordering::Relaxed), expected);
        }
        let mut response = resp(200);
        response.request = request;
        let (mods, _) = sb
            .execute_response_script(
                "response.body = response.request.clientApp;",
                &response,
                &ctx(ScriptType::Response),
            )
            .unwrap();
        assert_eq!(mods.body.as_deref(), Some("Browser"));
        assert_eq!(count.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn test_request_script_mutates_method_body_headers() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let script = r#"
            request.method = "POST";
            request.body = "hello";
            request.headers["X-Test"] = "1";
        "#;
        let (mods, _logs) = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap();
        assert_eq!(mods.method.as_deref(), Some("POST"));
        assert_eq!(mods.body.as_deref(), Some("hello"));
        assert_eq!(
            mods.headers
                .as_ref()
                .and_then(|h| h.get("X-Test"))
                .map(|s| s.as_str()),
            Some("1")
        );
    }

    #[test]
    fn test_request_script_clears_body() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let mut r = req("POST");
        r.body = Some("had body".to_string());
        let script = r#"request.body = null;"#;
        let (mods, _logs) = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap();
        assert_eq!(mods.body, None);
    }

    #[test]
    fn test_request_script_runtime_error_is_reported() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let script = r#"throw new Error("boom");"#;
        let err = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
        assert!(err.to_string().contains("boom"));
    }

    #[test]
    fn test_log_levels_and_console_alias() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let script = r#"
            log.debug("d");
            log.warn("w");
            log.error("e");
            console.info("c");
        "#;
        let (_mods, logs) = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap();
        assert_eq!(logs.len(), 4);
        assert!(logs
            .iter()
            .any(|l| matches!(l.level, ScriptLogLevel::Debug)));
        assert!(logs.iter().any(|l| matches!(l.level, ScriptLogLevel::Warn)));
        assert!(logs
            .iter()
            .any(|l| matches!(l.level, ScriptLogLevel::Error)));
        assert!(logs.iter().any(|l| l.message == "c"));
    }

    #[test]
    fn test_ctx_matched_rules_visible_in_js() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let mut c = ctx(ScriptType::Request);
        c.matched_rules = vec![MatchedRuleInfo {
            pattern: "*.example.com".to_string(),
            protocol: "https".to_string(),
            value: "v1".to_string(),
        }];
        let script = r#"
            log.info("rule:" + ctx.matchedRules[0].pattern + ctx.matchedRules[0].value);
            log.info("phase:" + ctx.phase + " type:" + ctx.scriptType);
        "#;
        let (_mods, logs) = sb.execute_request_script(script, &r, &c).unwrap();
        assert!(logs.iter().any(|l| l.message.contains("*.example.com")));
        assert!(logs.iter().any(|l| l.message.contains("phase:request")));
    }

    // ----- response script mutations -----
    #[test]
    fn test_response_script_mutates_status_and_body() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = resp(200);
        let script = r#"
            response.status = 503;
            response.statusText = "Down";
            response.body = "new body";
            response.headers["X-Mod"] = "yes";
        "#;
        let (mods, _logs) = sb
            .execute_response_script(script, &r, &ctx(ScriptType::Response))
            .unwrap();
        assert_eq!(mods.status, Some(503));
        assert_eq!(mods.status_text.as_deref(), Some("Down"));
        assert_eq!(mods.body.as_deref(), Some("new body"));
        assert_eq!(
            mods.headers
                .as_ref()
                .and_then(|h| h.get("X-Mod"))
                .map(|s| s.as_str()),
            Some("yes")
        );
    }

    #[test]
    fn test_response_script_no_change_yields_empty_mods() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = resp(200);
        let script = r#"log.info("status=" + response.status + " " + response.request.method);"#;
        let (mods, logs) = sb
            .execute_response_script(script, &r, &ctx(ScriptType::Response))
            .unwrap();
        assert_eq!(mods.status, None);
        assert_eq!(mods.body, None);
        assert_eq!(mods.headers, None);
        assert!(logs.iter().any(|l| l.message.contains("status=200")));
    }

    #[test]
    fn test_response_script_clears_body() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = resp(200);
        let script = r#"response.body = null;"#;
        let (mods, _logs) = sb
            .execute_response_script(script, &r, &ctx(ScriptType::Response))
            .unwrap();
        assert_eq!(mods.body, None);
    }

    #[test]
    fn test_response_script_runtime_error() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = resp(200);
        let err = sb
            .execute_response_script(
                r#"throw new Error("rerr");"#,
                &r,
                &ctx(ScriptType::Response),
            )
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
        assert!(err.to_string().contains("rerr"));
    }

    // ----- decode scripts (request phase) -----
    #[test]
    fn test_decode_request_phase_reads_body_bytes_and_returns_output() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("POST");
        let resp_empty = ResponseData::default();
        let body = b"abc";
        let script = r#"
            log.info("size=" + request.bodySize + " hex=" + request.bodyHex);
            ({ code: "0", data: request.bodyHex, msg: "ok" });
        "#;
        let (out, logs) = sb
            .execute_decode_script(
                script,
                "request",
                &r,
                body,
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap();
        assert_eq!(out.code, "0");
        assert_eq!(out.data, "616263"); // hex of "abc"
        assert!(logs.iter().any(|l| l.message.contains("size=3")));
    }

    #[test]
    fn test_decode_request_phase_response_is_null() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let resp_empty = ResponseData::default();
        let script =
            r#"({ code: "0", data: (response === null) ? "isnull" : "notnull", msg: "" });"#;
        let (out, _logs) = sb
            .execute_decode_script(
                script,
                "request",
                &r,
                b"",
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap();
        assert_eq!(out.data, "isnull");
    }

    // ----- decode scripts (response phase) -----
    #[test]
    fn test_decode_response_phase_reads_response_and_request_snapshot() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let mut response = resp(201);
        response.request = req("PUT");
        let body = b"hello";
        let script = r#"
            ({ code: "0", data: response.bodyBase64 + "|" + request.method, msg: "" });
        "#;
        let (out, _logs) = sb
            .execute_decode_script(
                script,
                "response",
                &r,
                &[],
                &response,
                body,
                &ctx(ScriptType::Decode),
            )
            .unwrap();
        // base64("hello") = aGVsbG8=, request snapshot method is PUT
        assert!(out.data.starts_with("aGVsbG8="));
        assert!(out.data.ends_with("|PUT"));
    }

    #[test]
    fn test_decode_via_ctx_output_global() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let resp_empty = ResponseData::default();
        let script = r#"ctx.output = { code: "0", data: "viactx", msg: "" };"#;
        let (out, _logs) = sb
            .execute_decode_script(
                script,
                "request",
                &r,
                b"",
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap();
        assert_eq!(out.data, "viactx");
    }

    #[test]
    fn test_decode_via_output_global() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let resp_empty = ResponseData::default();
        let script = r#"var output = { code: "7", data: "viaglobal", msg: "m" };"#;
        let (out, _logs) = sb
            .execute_decode_script(
                script,
                "request",
                &r,
                b"",
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap();
        assert_eq!(out.code, "7");
        assert_eq!(out.data, "viaglobal");
        assert_eq!(out.msg, "m");
    }

    #[test]
    fn test_decode_returns_json_string() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let resp_empty = ResponseData::default();
        let script = r#"JSON.stringify({ code: "0", data: "fromstr", msg: "" });"#;
        let (out, _logs) = sb
            .execute_decode_script(
                script,
                "request",
                &r,
                b"",
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap();
        assert_eq!(out.data, "fromstr");
    }

    #[test]
    fn test_decode_missing_output_errors() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let resp_empty = ResponseData::default();
        let script = r#"log.info("no output");"#;
        let err = sb
            .execute_decode_script(
                script,
                "request",
                &r,
                b"",
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    #[test]
    fn test_decode_output_missing_code_errors() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let resp_empty = ResponseData::default();
        let script = r#"({ data: "x", msg: "y" });"#;
        let err = sb
            .execute_decode_script(
                script,
                "request",
                &r,
                b"",
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap_err();
        assert!(err.to_string().contains("code"));
    }

    #[test]
    fn test_decode_output_not_object_errors() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let resp_empty = ResponseData::default();
        let script = r#""[1,2,3]";"#;
        let err = sb
            .execute_decode_script(
                script,
                "request",
                &r,
                b"",
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    #[test]
    fn test_decode_runtime_error() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let resp_empty = ResponseData::default();
        let err = sb
            .execute_decode_script(
                r#"throw new Error("derr");"#,
                "request",
                &r,
                b"",
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap_err();
        assert!(err.to_string().contains("derr"));
    }

    // ----- file API extended -----
    #[test]
    fn test_file_append_exists_listdir_remove() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut sb = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        let script = r#"
            file.appendText("log.txt", "a");
            file.appendText("log.txt", "b");
            log.info("exists=" + file.exists("log.txt"));
            log.info("content=" + file.readText("log.txt"));
            file.writeText("other.txt", "x");
            var entries = file.listDir(".");
            log.info("list=" + entries.join(","));
            file.remove("other.txt");
            log.info("after=" + file.exists("other.txt"));
        "#;
        let (_m, logs) = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap();
        let joined: String = logs
            .iter()
            .map(|l| l.message.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("exists=true"));
        assert!(joined.contains("content=ab"));
        assert!(joined.contains("log.txt"));
        assert!(joined.contains("other.txt"));
        assert!(joined.contains("after=false"));
    }

    #[test]
    fn test_file_remove_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut sb = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        let script = r#"
            file.writeText("d/inside.txt", "x");
            file.remove("d");
            log.info("dir_exists=" + file.exists("d"));
        "#;
        let (_m, logs) = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap();
        assert!(logs.iter().any(|l| l.message.contains("dir_exists=false")));
    }

    #[test]
    fn test_file_write_too_large_errors() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut sb = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            max_file_bytes: 4,
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        let script = r#"file.writeText("big.txt", "abcdefgh");"#;
        let err = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    #[test]
    fn test_file_read_too_large_errors() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("big.txt"), "abcdefghij").unwrap();
        let mut sb = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            max_file_bytes: 4,
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        let err = sb
            .execute_request_script(
                r#"file.readText("big.txt");"#,
                &r,
                &ctx(ScriptType::Request),
            )
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    #[test]
    fn test_file_disabled_reports_not_enabled() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let script = r#"log.info("file_enabled=" + file.enabled);"#;
        let (_m, logs) = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap();
        assert!(logs
            .iter()
            .any(|l| l.message.contains("file_enabled=false")));
    }

    #[test]
    fn test_file_read_missing_errors() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut sb = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        let err = sb
            .execute_request_script(
                r#"file.readText("nope.txt");"#,
                &r,
                &ctx(ScriptType::Request),
            )
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    // ----- net API -----
    #[test]
    fn test_net_disabled_by_default() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let script = r#"log.info("net_enabled=" + net.enabled);"#;
        let (_m, logs) = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap();
        assert!(logs.iter().any(|l| l.message.contains("net_enabled=false")));
    }

    #[test]
    fn test_net_fetch_disabled_errors() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let err = sb
            .execute_request_script(
                r#"net.fetch("https://x.test/");"#,
                &r,
                &ctx(ScriptType::Request),
            )
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    #[test]
    fn test_net_fetch_rejects_non_http_scheme() {
        let mut sb = Sandbox::new(SandboxConfig {
            allow_network: true,
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        let err = sb
            .execute_request_script(
                r#"net.fetch("ftp://x.test/");"#,
                &r,
                &ctx(ScriptType::Request),
            )
            .unwrap_err();
        assert!(err.to_string().contains("http") || matches!(err, ScriptError::ExecutionFailed(_)));
    }

    #[test]
    fn test_net_fetch_rejects_invalid_url() {
        let mut sb = Sandbox::new(SandboxConfig {
            allow_network: true,
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        let err = sb
            .execute_request_script(r#"net.fetch("not a url");"#, &r, &ctx(ScriptType::Request))
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    #[test]
    fn test_net_fetch_rejects_private_targets_by_default() {
        let mut sb = Sandbox::new(SandboxConfig {
            allow_network: true,
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        for url in [
            "http://127.0.0.1/",
            "http://localhost/",
            "http://10.0.0.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]/",
        ] {
            let script = format!(r#"net.fetch("{url}", null);"#);
            let err = sb
                .execute_request_script(&script, &r, &ctx(ScriptType::Request))
                .unwrap_err();
            let message = err.to_string();
            assert!(
                message.contains("private") || message.contains("not allowed"),
                "expected private target rejection for {url}, got {message}"
            );
        }
    }

    #[test]
    fn test_net_fetch_request_body_too_large() {
        let mut sb = Sandbox::new(SandboxConfig {
            allow_network: true,
            max_net_request_bytes: 2,
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        let script =
            r#"net.fetch("https://x.test/", JSON.stringify({ method: "POST", body: "toolong" }));"#;
        let err = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    #[test]
    fn test_net_request_is_alias_for_fetch() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        // net.request exists and, being disabled, errors the same way as fetch.
        let err = sb
            .execute_request_script(
                r#"net.request("https://x.test/");"#,
                &r,
                &ctx(ScriptType::Request),
            )
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    // ----- dangerous globals removed -----
    #[test]
    fn test_dangerous_globals_removed() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let script = r#"log.info("eval=" + (typeof eval) + " Function=" + (typeof Function));"#;
        let (_m, logs) = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap();
        assert!(logs
            .iter()
            .any(|l| l.message.contains("eval=undefined")
                && l.message.contains("Function=undefined")));
    }

    // ----- absolute path outside allowed dirs denied -----
    #[test]
    fn test_file_absolute_path_outside_allowed_denied() {
        let tmp = tempfile::TempDir::new().unwrap();
        let outside = tempfile::TempDir::new().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "s").unwrap();
        let mut sb = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        let abs = outside
            .path()
            .join("secret.txt")
            .to_string_lossy()
            .replace('\\', "\\\\");
        let script = format!(r#"file.readText("{}");"#, abs);
        let err = sb
            .execute_request_script(&script, &r, &ctx(ScriptType::Request))
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    // ----- decode with default request (covers ResponseData/RequestData defaults) -----
    #[test]
    fn test_decode_request_phase_with_empty_body() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let resp_empty = ResponseData::default();
        let script = r#"({ code: "0", data: "size=" + request.bodySize, msg: "" });"#;
        let (out, _logs) = sb
            .execute_decode_script(
                script,
                "request",
                &r,
                &[],
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap();
        assert_eq!(out.data, "size=0");
    }

    // One-shot loopback HTTP fixture (same pattern used in engine/tests.rs) to
    // drive net.fetch's full request/response path: header injection, body
    // upload, status + headers + body readback, and JSON result shaping.
    #[test]
    fn test_net_fetch_success_round_trip() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(header_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&buf[..header_end + 4]);
                        let content_length = headers
                            .lines()
                            .find_map(|line| {
                                line.strip_prefix("Content-Length:")
                                    .or_else(|| line.strip_prefix("content-length:"))
                                    .and_then(|v| v.trim().parse::<usize>().ok())
                            })
                            .unwrap_or(0);
                        let body_start = header_end + 4;
                        if buf.len() >= body_start + content_length {
                            break;
                        }
                    }
                }
                let payload = "{\"ok\":true}";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });

        let mut sb = Sandbox::new(SandboxConfig {
            allow_network: true,
            allow_private_network: true,
            ..Default::default()
        })
        .unwrap();
        let r = req("GET");
        let script = format!(
            r#"
            var resp = JSON.parse(net.fetch("http://{addr}/x", JSON.stringify({{
                method: "POST",
                headers: {{ "X-Probe": "1" }},
                body: "payload"
            }})));
            log.info("status=" + resp.status + " ok=" + resp.ok + " body=" + resp.body);
            "#
        );
        let (_m, logs) = sb
            .execute_request_script(&script, &r, &ctx(ScriptType::Request))
            .unwrap();
        let _ = handle.join();
        assert!(logs
            .iter()
            .any(|l| l.message.contains("status=200") && l.message.contains("ok=true")));
        assert!(logs
            .iter()
            .any(|l| l.message.contains("\\\"ok\\\":true") || l.message.contains("ok\":true")));
    }

    // Populated headers exercise every "for (k, v) in &headers" injection loop
    // across request/response/decode setup, plus the snapshot header rebuild.
    #[test]
    fn test_request_script_with_existing_headers_round_trip() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let mut r = req("POST");
        r.headers.insert("X-In".to_string(), "v".to_string());
        r.body = Some("b".to_string());
        let script = r#"
            log.info("in=" + request.headers["X-In"]);
            request.headers["X-Added"] = "2";
        "#;
        let (mods, logs) = sb
            .execute_request_script(script, &r, &ctx(ScriptType::Request))
            .unwrap();
        assert!(logs.iter().any(|l| l.message.contains("in=v")));
        let h = mods.headers.expect("headers changed");
        assert_eq!(h.get("X-Added").map(|s| s.as_str()), Some("2"));
        assert_eq!(h.get("X-In").map(|s| s.as_str()), Some("v"));
    }

    #[test]
    fn test_response_script_with_existing_headers() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let mut r = resp(200);
        r.headers
            .insert("Server".to_string(), "bifrost".to_string());
        r.request
            .headers
            .insert("X-Req".to_string(), "rq".to_string());
        let script = r#"
            log.info("srv=" + response.headers["Server"] + " req=" + response.request.headers["X-Req"]);
        "#;
        let (_mods, logs) = sb
            .execute_response_script(script, &r, &ctx(ScriptType::Response))
            .unwrap();
        assert!(logs
            .iter()
            .any(|l| l.message.contains("srv=bifrost") && l.message.contains("req=rq")));
    }

    #[test]
    fn test_decode_request_phase_with_headers() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let mut r = req("POST");
        r.headers
            .insert("Content-Type".to_string(), "app/x".to_string());
        let resp_empty = ResponseData::default();
        let script = r#"({ code: "0", data: request.headers["Content-Type"], msg: "" });"#;
        let (out, _logs) = sb
            .execute_decode_script(
                script,
                "request",
                &r,
                b"x",
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap();
        assert_eq!(out.data, "app/x");
    }

    #[test]
    fn test_decode_response_phase_with_headers_and_no_client_app() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let mut response = resp(200);
        response.headers.insert("X-R".to_string(), "rv".to_string());
        response.request = req("GET");
        response.request.client_app = None;
        response
            .request
            .headers
            .insert("X-RR".to_string(), "rrv".to_string());
        let script = r#"
            ({ code: "0", data: response.headers["X-R"] + "|" + response.request.headers["X-RR"], msg: "" });
        "#;
        let (out, _logs) = sb
            .execute_decode_script(
                script,
                "response",
                &r,
                &[],
                &response,
                b"body",
                &ctx(ScriptType::Decode),
            )
            .unwrap();
        assert_eq!(out.data, "rv|rrv");
    }

    // Throwing a non-Error value drives the string/fallback exception-detail
    // extraction branches (else-if `into_string`).
    #[test]
    fn test_request_script_throws_string_value() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let err = sb
            .execute_request_script(
                r#"throw "plain string error";"#,
                &r,
                &ctx(ScriptType::Request),
            )
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    #[test]
    fn test_response_script_throws_string_value() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = resp(200);
        let err = sb
            .execute_response_script(r#"throw "rstr";"#, &r, &ctx(ScriptType::Response))
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }

    #[test]
    fn test_decode_script_throws_string_value() {
        let mut sb = Sandbox::new(SandboxConfig::default()).unwrap();
        let r = req("GET");
        let resp_empty = ResponseData::default();
        let err = sb
            .execute_decode_script(
                r#"throw "dstr";"#,
                "request",
                &r,
                b"",
                &resp_empty,
                &[],
                &ctx(ScriptType::Decode),
            )
            .unwrap_err();
        assert!(matches!(err, ScriptError::ExecutionFailed(_)));
    }
}

#[cfg(test)]
mod more_tests {
    use super::*;

    #[test]
    fn test_bytes_to_hex_limited_basic_and_truncated() {
        let (hex, truncated) = bytes_to_hex_limited(&[0x00, 0x01, 0xff], 10);
        assert_eq!(hex, "0001ff");
        assert!(!truncated);

        let (hex2, truncated2) = bytes_to_hex_limited(b"abcdef", 2);
        assert_eq!(hex2, "6162");
        assert!(truncated2);
    }

    #[test]
    fn test_resolve_file_path_basic_and_errors() {
        // 空路径
        let err = resolve_file_path(None, &[], "", false).unwrap_err();
        assert!(err.to_string().contains("路径不能为空"));

        // file API 未启用
        let err = resolve_file_path(None, &[], "a.txt", false).unwrap_err();
        assert!(err.to_string().contains("file API 未启用"));

        // 相对路径在 primary_dir 下正常解析
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join("a.txt"), "ok").unwrap();
        let p = resolve_file_path(Some(tmp.path()), &[], "a.txt", false).unwrap();
        assert_eq!(p.file_name().unwrap().to_string_lossy(), "a.txt");

        // 绝对路径不在允许目录下时被拒绝
        let allowed = tempfile::TempDir::new().unwrap();
        let other = tempfile::TempDir::new().unwrap();
        let err = resolve_file_path(
            Some(allowed.path()),
            &[],
            other.path().join("evil.txt").to_string_lossy().as_ref(),
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("路径超出允许目录范围"));

        // for_write=true 且父目录链上没有任何已存在目录时返回专用错误
        let roots = vec![PathBuf::from("nonexistent-root")];
        let err =
            resolve_under_roots(Path::new("nonexistent-root/child.txt"), &roots, true).unwrap_err();
        assert!(err.to_string().contains("目标路径父目录不存在"));

        // 只读场景下则允许返回原始路径
        let path =
            resolve_under_roots(Path::new("nonexistent-root/child.txt"), &roots, false).unwrap();
        assert_eq!(path, PathBuf::from("nonexistent-root/child.txt"));
    }

    #[test]
    fn test_net_fetch_disabled() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "net-disabled".to_string(),
            script_name: "net-disabled".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            net.fetch("http://127.0.0.1/", null);
        "#;

        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("net API 未启用"));
    }

    #[test]
    fn test_net_fetch_invalid_scheme() {
        let mut sandbox = Sandbox::new(SandboxConfig {
            allow_network: true,
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "net-invalid-scheme".to_string(),
            script_name: "net-invalid-scheme".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            net.fetch("ftp://example.com/resource", null);
        "#;

        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("仅允许 http/https"));
    }

    #[test]
    fn test_net_fetch_request_body_too_large() {
        let mut sandbox = Sandbox::new(SandboxConfig {
            allow_network: true,
            max_net_request_bytes: 8,
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "net-body-too-large".to_string(),
            script_name: "net-body-too-large".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            var opt = { method: "POST", body: "0123456789" };
            net.fetch("http://127.0.0.1/", JSON.stringify(opt));
        "#;

        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("请求体过大"));
    }

    #[test]
    fn test_net_fetch_body_null_and_object_request_too_large() {
        let mut sandbox = Sandbox::new(SandboxConfig {
            allow_network: true,
            max_net_request_bytes: 8,
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "net-body-variants".to_string(),
            script_name: "net-body-variants".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let big_b64 = base64::engine::general_purpose::STANDARD.encode(b"0123456789");

        let script = format!(
            r#"
            try {{
                var opt1 = {{ method: "POST", body: null, bodyBase64: "{big_b64}" }};
                net.fetch("http://127.0.0.1/", JSON.stringify(opt1));
            }} catch (e) {{
                log.error("nullBody:" + e.message);
            }}
            try {{
                var opt2 = {{ method: "POST", body: {{ nested: "0123456789" }} }};
                net.fetch("http://127.0.0.1/", JSON.stringify(opt2));
            }} catch (e) {{
                log.error("objBody:" + e.message);
            }}
            "#
        );

        let result = sandbox.execute_request_script(&script, &request, &ctx);
        assert!(result.is_ok());
        let (_, logs) = result.unwrap();
        let msgs: Vec<&str> = logs.iter().map(|l| l.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.contains("nullBody:")));
        assert!(msgs.iter().any(|m| m.contains("objBody:")));
        for msg in msgs {
            assert!(msg.contains("请求体过大"));
        }
    }

    #[test]
    fn test_net_fetch_response_body_too_large() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            use std::io::{Read, Write};

            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = "A".repeat(64);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });

        let mut sandbox = Sandbox::new(SandboxConfig {
            allow_network: true,
            allow_private_network: true,
            max_net_response_bytes: 16,
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "net-resp-too-large".to_string(),
            script_name: "net-resp-too-large".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = format!(
            r#"
            net.fetch("http://{addr}/big", null);
            "#
        );

        let result = sandbox.execute_request_script(&script, &request, &ctx);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("响应体过大"));
    }

    #[test]
    fn test_file_append_exists_remove_and_list_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut sandbox = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            file_allowed_dirs: vec![],
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: Some("test".to_string()),
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "file-append".to_string(),
            script_name: "file-append".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            if (!file.enabled) {
                throw new Error("file.disabled");
            }
            file.writeText("state/log.txt", "hello");
            file.appendText("state/log.txt", "-world");
            var names = file.listDir("state");
            log.info("names:" + names.join(","));
            var exists_before = file.exists("state/log.txt");
            log.info("exists_before:" + exists_before);
            file.remove("state/log.txt");
            var exists_after = file.exists("state/log.txt");
            log.info("exists_after:" + exists_after);
        "#;

        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_ok());
        let (_, logs) = result.unwrap();
        let msgs: Vec<&str> = logs.iter().map(|l| l.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.contains("names:log.txt")));
        assert!(msgs.iter().any(|m| m.contains("exists_before:true")));
        assert!(msgs.iter().any(|m| m.contains("exists_after:false")));
        assert!(!tmp.path().join("state/log.txt").exists());
    }

    #[test]
    fn test_decode_script_error_cases() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let response = ResponseData::default();
        let ctx = ScriptContext {
            request_id: "decode-errors".to_string(),
            script_name: "decode-errors".to_string(),
            script_type: ScriptType::Decode,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        // 未输出任何结果
        let script_no_output = "";
        let result = sandbox.execute_decode_script(
            script_no_output,
            "request",
            &request,
            b"body",
            &response,
            b"",
            &ctx,
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("未输出结果"));

        // 输出不是合法 JSON
        let script_invalid_json = r#"ctx.output = "not-json";"#;
        let result = sandbox.execute_decode_script(
            script_invalid_json,
            "request",
            &request,
            b"body",
            &response,
            b"",
            &ctx,
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("decode 输出不是有效 JSON"));

        // 缺少 code 字段
        let script_missing_code = r#"ctx.output = { data: "x", msg: "y" };"#;
        let result = sandbox.execute_decode_script(
            script_missing_code,
            "request",
            &request,
            b"body",
            &response,
            b"",
            &ctx,
        );
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("decode 输出缺少字符串字段 code"));
    }

    #[test]
    fn test_execute_response_script_js_exception_produces_error() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();

        let response = ResponseData {
            status: 200,
            status_text: "OK".to_string(),
            headers: HashMap::new(),
            body: Some("body".to_string()),
            request: RequestData::default(),
        };
        let ctx = ScriptContext {
            request_id: "resp-js-exc".to_string(),
            script_name: "resp-js-exc".to_string(),
            script_type: ScriptType::Response,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            function boom() { throw new Error("response boom"); }
            boom();
        "#;

        let result = sandbox.execute_response_script(script, &response, &ctx);
        assert!(result.is_err());
        let err = result.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("response boom"));
    }

    #[test]
    fn test_execute_decode_script_js_exception_produces_error() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();

        let request = RequestData::default();
        let response = ResponseData::default();
        let ctx = ScriptContext {
            request_id: "decode-js-exc".to_string(),
            script_name: "decode-js-exc".to_string(),
            script_type: ScriptType::Decode,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            function broken() { throw new Error("decode boom"); }
            broken();
        "#;

        let result =
            sandbox.execute_decode_script(script, "request", &request, b"", &response, b"", &ctx);
        assert!(result.is_err());
        let err = result.unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("decode boom"));
    }

    #[test]
    fn test_decode_script_non_object_json_error() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();

        let request = RequestData::default();
        let response = ResponseData::default();
        let ctx = ScriptContext {
            request_id: "decode-non-object".to_string(),
            script_name: "decode-non-object".to_string(),
            script_type: ScriptType::Decode,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"ctx.output = "123";"#;

        let result =
            sandbox.execute_decode_script(script, "request", &request, b"", &response, b"", &ctx);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("decode 输出必须是 JSON object"));
    }

    #[test]
    fn test_decode_script_uses_global_output_variable() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();

        let request = RequestData::default();
        let response = ResponseData::default();
        let ctx = ScriptContext {
            request_id: "decode-global-output".to_string(),
            script_name: "decode-global-output".to_string(),
            script_type: ScriptType::Decode,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            var output = { code: "0", data: "from-global", msg: "ok" };
        "#;

        let (out, _logs) = sandbox
            .execute_decode_script(script, "request", &request, b"", &response, b"", &ctx)
            .unwrap();

        assert_eq!(out.code, "0");
        assert_eq!(out.data, "from-global");
        assert_eq!(out.msg, "ok");
    }
}

#[cfg(test)]
mod more_tests_trunc_and_limits {
    use super::*;

    #[test]
    fn test_file_read_text_respects_max_file_bytes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut sandbox = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            max_file_bytes: 8,
            ..Default::default()
        })
        .unwrap();

        std::fs::write(tmp.path().join("big.txt"), "0123456789").unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "file-read-too-large".to_string(),
            script_name: "file-read-too-large".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            file.readText("big.txt");
        "#;

        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("文件过大"));
    }

    #[test]
    fn test_file_write_and_append_respects_max_file_bytes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut sandbox = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            max_file_bytes: 8,
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: Some("test".to_string()),
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "file-write-append".to_string(),
            script_name: "file-write-append".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            try {
                file.writeText("big.txt", "0123456789");
            } catch (e) {
                log.error("writeError:" + e.message);
            }
            try {
                file.appendText("ok.txt", "0123456789");
            } catch (e) {
                log.error("appendError:" + e.message);
            }
        "#;

        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_ok());
        let (_, logs) = result.unwrap();
        let msgs: Vec<&str> = logs.iter().map(|l| l.message.as_str()).collect();
        assert!(msgs.iter().any(|m| m.contains("writeError")));
        assert!(msgs.iter().any(|m| m.contains("写入内容过大")));
        assert!(msgs.iter().any(|m| m.contains("appendError")));
        assert!(msgs.iter().any(|m| m.contains("追加内容过大")));
    }

    #[test]
    fn test_file_remove_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("dir");
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("sub").join("a.txt"), "ok").unwrap();

        let mut sandbox = Sandbox::new(SandboxConfig {
            file_root: Some(tmp.path().to_path_buf()),
            file_allowed_dirs: vec![],
            ..Default::default()
        })
        .unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "file-remove-dir".to_string(),
            script_name: "file-remove-dir".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        assert!(dir.exists());

        let script = r#"
            file.remove("dir");
        "#;
        let result = sandbox.execute_request_script(script, &request, &ctx);
        assert!(result.is_ok());
        assert!(!tmp.path().join("dir").exists());
    }

    #[test]
    fn test_decode_request_body_truncation_flags() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();

        let request = RequestData {
            url: "https://example.com/api".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/api".to_string(),
            protocol: "https".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let response = ResponseData::default();
        let ctx = ScriptContext {
            request_id: "decode-trunc-req".to_string(),
            script_name: "decode-trunc-req".to_string(),
            script_type: ScriptType::Decode,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            ctx.output = {
              code: "0",
              data: JSON.stringify({
                bodySize: request.bodySize,
                hexTruncated: request.bodyHexTruncated,
                textTruncated: request.bodyTextTruncated
              }),
              msg: ""
            };
        "#;

        let big_body = vec![b'A'; 300 * 1024];
        let (out, _) = sandbox
            .execute_decode_script(script, "request", &request, &big_body, &response, &[], &ctx)
            .unwrap();

        let data: serde_json::Value = serde_json::from_str(&out.data).unwrap();
        assert_eq!(data["bodySize"].as_u64().unwrap(), big_body.len() as u64);
        assert!(data["hexTruncated"].as_bool().unwrap());
        assert!(data["textTruncated"].as_bool().unwrap());
    }

    #[test]
    fn test_decode_response_body_truncation_flags() {
        let mut sandbox = Sandbox::new(SandboxConfig::default()).unwrap();

        let mut req_headers = HashMap::new();
        req_headers.insert("X-Req".to_string(), "1".to_string());
        let request = RequestData {
            headers: req_headers.clone(),
            ..Default::default()
        };
        let mut resp_headers = HashMap::new();
        resp_headers.insert("X-Resp".to_string(), "2".to_string());
        let response = ResponseData {
            status: 200,
            status_text: "OK".to_string(),
            headers: resp_headers,
            body: None,
            request: RequestData {
                headers: req_headers,
                ..Default::default()
            },
        };
        let ctx = ScriptContext {
            request_id: "decode-trunc-resp".to_string(),
            script_name: "decode-trunc-resp".to_string(),
            script_type: ScriptType::Decode,
            values: HashMap::new(),
            matched_rules: vec![],
        };

        let script = r#"
            ctx.output = {
              code: "0",
              data: JSON.stringify({
                bodySize: response.bodySize,
                hexTruncated: response.bodyHexTruncated,
                textTruncated: response.bodyTextTruncated
              }),
              msg: ""
            };
        "#;

        let big_body = vec![b'B'; 300 * 1024];
        let (out, _) = sandbox
            .execute_decode_script(
                script,
                "response",
                &request,
                &[],
                &response,
                &big_body,
                &ctx,
            )
            .unwrap();

        let data: serde_json::Value = serde_json::from_str(&out.data).unwrap();
        assert_eq!(data["bodySize"].as_u64().unwrap(), big_body.len() as u64);
        assert!(data["hexTruncated"].as_bool().unwrap());
        assert!(data["textTruncated"].as_bool().unwrap());
    }

    #[test]
    fn test_worker_io_broker_covers_all_file_and_net_ops() {
        let tmp = tempfile::TempDir::new().unwrap();
        let cfg = SandboxConfig {
            file_root: Some(tmp.path().join("sandbox_root")),
            allow_network: true,
            allow_private_network: true,
            ..Default::default()
        };
        let broker_cfg = cfg.clone();
        let broker: WorkerIoBroker =
            std::sync::Arc::new(move |req| execute_worker_io(&broker_cfg, req));
        let mut sandbox = Sandbox::new_worker(cfg, broker).unwrap();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });

        let request = RequestData {
            url: "http://example.com/".to_string(),
            method: "GET".to_string(),
            host: "example.com".to_string(),
            path: "/".to_string(),
            protocol: "http".to_string(),
            client_ip: "127.0.0.1".to_string(),
            client_app: None,
            headers: HashMap::new(),
            body: None,
        };
        let ctx = ScriptContext {
            request_id: "worker-io".to_string(),
            script_name: "worker-io".to_string(),
            script_type: ScriptType::Request,
            values: HashMap::new(),
            matched_rules: vec![],
        };
        let script = format!(
            r#"
            const before = file.exists("a/test.txt");
            file.writeText("a/test.txt", "hi");
            file.appendText("a/test.txt", "!");
            const text = file.readText("a/test.txt");
            const entries = file.listDir("a");
            const after = file.exists("a/test.txt");
            file.remove("a/test.txt");
            const fetched = JSON.parse(net.fetch("http://{addr}/", null));
            request.body = JSON.stringify({{ before, text, entries, after, fetched: fetched.body }});
            "#
        );
        let (mods, _) = sandbox
            .execute_request_script(&script, &request, &ctx)
            .unwrap();
        let _ = srv.join();
        let v: serde_json::Value = serde_json::from_str(mods.body.as_deref().unwrap()).unwrap();
        assert_eq!(v["before"], false);
        assert_eq!(v["text"], "hi!");
        assert_eq!(v["entries"], serde_json::json!(["test.txt"]));
        assert_eq!(v["after"], true);
        assert_eq!(v["fetched"], "ok");

        // Cover invalid reply type handling in brokered closures.
        let bad_broker: WorkerIoBroker = std::sync::Arc::new(|_| Ok(serde_json::json!(12345)));
        let mut bad_sb = Sandbox::new_worker(
            SandboxConfig {
                file_root: Some(tmp.path().join("bad")),
                allow_network: true,
                ..Default::default()
            },
            bad_broker,
        )
        .unwrap();
        let err_script = r#"
            let errs = 0;
            for (const fn of [
                () => file.readText("a"),
                () => file.writeText("a", "b"),
                () => file.appendText("a", "b"),
                () => file.exists("a"),
                () => file.remove("a"),
                () => file.listDir("a"),
                () => net.fetch("http://example.com/", null),
            ]) {
                try { fn(); } catch (_) { errs++; }
            }
            request.body = String(errs);
        "#;
        let (mods, _) = bad_sb
            .execute_request_script(err_script, &request, &ctx)
            .unwrap();
        assert_eq!(mods.body.as_deref(), Some("7"));
    }
}
