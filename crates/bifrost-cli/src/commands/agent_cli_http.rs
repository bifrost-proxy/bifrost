use std::io::Read;
use std::path::Path;
use std::time::Duration;

use bifrost_core::direct_ureq_agent_builder;
use serde::Serialize;
use serde_json::{json, Value};

use crate::cli::DevtoolsFormat;
use crate::commands::client as admin_client;

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERR: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_TIMEOUT: i32 = 124;

#[derive(Debug, Clone, Serialize)]
pub struct AgentCliErrorBody {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AgentCliError {
    pub exit_code: i32,
    pub body: AgentCliErrorBody,
}

impl AgentCliError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            exit_code: EXIT_ERR,
            body: AgentCliErrorBody {
                code: code.to_string(),
                message: message.into(),
                retryable: false,
                hint: None,
            },
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            exit_code: EXIT_USAGE,
            body: AgentCliErrorBody {
                code: "INVALID_ARGUMENT".to_string(),
                message: message.into(),
                retryable: false,
                hint: None,
            },
        }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self {
            exit_code: EXIT_TIMEOUT,
            body: AgentCliErrorBody {
                code: "TIMEOUT".to_string(),
                message: message.into(),
                retryable: true,
                hint: Some("Increase --timeout or verify the target condition".to_string()),
            },
        }
    }

    pub fn retryable(mut self, value: bool) -> Self {
        self.body.retryable = value;
        self
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.body.hint = Some(hint.into());
        self
    }

    pub fn to_json_envelope(&self) -> Value {
        json!({
            "ok": false,
            "error": self.body,
        })
    }
}

pub type AgentCliResult<T> = Result<T, AgentCliError>;

#[derive(Debug, Clone)]
pub struct AdminJsonClient {
    pub port: u16,
    pub base_url_override: Option<String>,
    pub timeout: Duration,
}

impl AdminJsonClient {
    pub fn new(port: u16, timeout: Duration) -> Self {
        Self {
            port,
            base_url_override: None,
            timeout,
        }
    }

    #[cfg(test)]
    pub fn with_base_url(base_url: impl Into<String>, timeout: Duration) -> Self {
        Self {
            port: 0,
            base_url_override: Some(base_url.into()),
            timeout,
        }
    }

    pub fn url(&self, api_path: &str) -> String {
        if let Some(base) = &self.base_url_override {
            let trimmed = base.trim_end_matches('/');
            let normalized = if api_path.starts_with('/') {
                api_path.to_string()
            } else {
                format!("/{api_path}")
            };
            return format!("{trimmed}/_bifrost/api{normalized}");
        }
        admin_client::api_url(self.port, api_path)
    }

    fn agent(&self, read_timeout: Duration) -> ureq::Agent {
        direct_ureq_agent_builder()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(read_timeout)
            .build()
    }

    fn req(&self, agent: &ureq::Agent, method: &str, api_path: &str) -> ureq::Request {
        let url = self.url(api_path);
        if self.base_url_override.is_some() {
            agent.request(method, &url)
        } else {
            admin_client::authenticated_request(agent, method, &url)
        }
    }

    pub fn get_json(&self, api_path: &str) -> AgentCliResult<Value> {
        let agent = self.agent(self.timeout + Duration::from_secs(5));
        parse_json_response(self.req(&agent, "GET", api_path).call(), api_path)
    }

    pub fn get_text(&self, api_path: &str) -> AgentCliResult<String> {
        let agent = self.agent(self.timeout + Duration::from_secs(5));
        parse_text_response(self.req(&agent, "GET", api_path).call(), api_path)
    }

    pub fn post_json(&self, api_path: &str, body: &Value) -> AgentCliResult<Value> {
        let agent = self.agent(self.timeout + Duration::from_secs(5));
        let resp = self
            .req(&agent, "POST", api_path)
            .set("Content-Type", "application/json")
            .send_string(&body.to_string());
        parse_json_response(resp, api_path)
    }

    pub fn post_empty(&self, api_path: &str) -> AgentCliResult<Value> {
        let agent = self.agent(self.timeout + Duration::from_secs(5));
        parse_json_response(self.req(&agent, "POST", api_path).call(), api_path)
    }

    pub fn put_json(&self, api_path: &str, body: &Value) -> AgentCliResult<Value> {
        let agent = self.agent(self.timeout + Duration::from_secs(5));
        let resp = self
            .req(&agent, "PUT", api_path)
            .set("Content-Type", "application/json")
            .send_string(&body.to_string());
        parse_json_response(resp, api_path)
    }

    pub fn patch_json(&self, api_path: &str, body: &Value) -> AgentCliResult<Value> {
        let agent = self.agent(self.timeout + Duration::from_secs(5));
        let resp = self
            .req(&agent, "PATCH", api_path)
            .set("Content-Type", "application/json")
            .send_string(&body.to_string());
        parse_json_response(resp, api_path)
    }

    pub fn delete_json(&self, api_path: &str) -> AgentCliResult<Value> {
        let agent = self.agent(self.timeout + Duration::from_secs(5));
        parse_json_response(self.req(&agent, "DELETE", api_path).call(), api_path)
    }
}

fn extract_err_msg(body: &str) -> Option<String> {
    let v: Value = serde_json::from_str(body).ok()?;
    v.get("error")
        .and_then(Value::as_str)
        .or_else(|| v.get("message").and_then(Value::as_str))
        .map(str::to_string)
}

fn map_ureq_err(err: ureq::Error, api_path: &str) -> AgentCliError {
    match err {
        ureq::Error::Status(status, resp) => {
            let body = resp.into_string().unwrap_or_default();
            let msg = extract_err_msg(&body)
                .unwrap_or_else(|| format!("HTTP {status} from {api_path}: {body}"));
            match status {
                404 => AgentCliError::new("NOT_FOUND", msg),
                401 | 403 => AgentCliError::new("UNAUTHORIZED", msg)
                    .with_hint("Run `bifrost login` or verify Admin credentials"),
                409 => AgentCliError::new("CONFLICT", msg),
                504 => AgentCliError::timeout(msg),
                s if s >= 500 => AgentCliError::new("SERVER_ERROR", msg).retryable(true),
                _ => AgentCliError::new("API_ERROR", msg),
            }
        }
        ureq::Error::Transport(err) => {
            let detail = err.to_string();
            if detail.to_ascii_lowercase().contains("timed out") {
                return AgentCliError::timeout(format!("request timed out: {detail}"));
            }
            AgentCliError::new(
                "PROXY_UNREACHABLE",
                format!("failed connecting to Bifrost Admin API ({api_path}): {detail}"),
            )
            .retryable(true)
            .with_hint(
                "Check `bifrost status --format json` or pass `-p <port>` / `--device <target>`",
            )
        }
    }
}

fn parse_text_response(
    resp: Result<ureq::Response, ureq::Error>,
    api_path: &str,
) -> AgentCliResult<String> {
    match resp {
        Ok(ok) => ok
            .into_string()
            .map_err(|e| AgentCliError::new("IO_ERROR", format!("failed reading body: {e}"))),
        Err(err) => Err(map_ureq_err(err, api_path)),
    }
}

fn parse_json_response(
    resp: Result<ureq::Response, ureq::Error>,
    api_path: &str,
) -> AgentCliResult<Value> {
    let text = parse_text_response(resp, api_path)?;
    if text.trim().is_empty() {
        return Ok(json!({ "ok": true }));
    }
    serde_json::from_str(&text).map_err(|e| {
        AgentCliError::new("PARSE_ERROR", format!("invalid JSON from {api_path}: {e}"))
    })
}

pub fn effective_format(format: DevtoolsFormat, json_flag: bool) -> DevtoolsFormat {
    if json_flag && format == DevtoolsFormat::Text {
        DevtoolsFormat::Json
    } else {
        format
    }
}

pub fn print_json_value(value: &Value, format: DevtoolsFormat) {
    match format {
        DevtoolsFormat::JsonPretty => {
            println!(
                "{}",
                serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
            );
        }
        _ => {
            println!(
                "{}",
                serde_json::to_string(value).unwrap_or_else(|_| value.to_string())
            );
        }
    }
}

pub fn print_cli_error(err: &AgentCliError, format: DevtoolsFormat) {
    match format {
        DevtoolsFormat::Text => {
            eprintln!("error [{}]: {}", err.body.code, err.body.message);
            if let Some(hint) = &err.body.hint {
                eprintln!("hint: {hint}");
            }
        }
        _ => print_json_value(&err.to_json_envelope(), format),
    }
}

pub fn parse_duration_ms(raw: &str, max_ms: u64) -> AgentCliResult<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AgentCliError::usage("duration cannot be empty"));
    }
    let (num_str, mult) = if let Some(s) = trimmed.strip_suffix("ms") {
        (s, 1u64)
    } else if let Some(s) = trimmed.strip_suffix('s') {
        (s, 1_000u64)
    } else if let Some(s) = trimmed.strip_suffix('m') {
        (s, 60_000u64)
    } else if let Some(s) = trimmed.strip_suffix('h') {
        (s, 3_600_000u64)
    } else {
        (trimmed, 1_000u64)
    };
    let n: u64 = num_str.trim().parse().map_err(|_| {
        AgentCliError::usage(format!(
            "invalid duration '{raw}', expected formats like 500ms, 5s, 2m"
        ))
    })?;
    let ms = n.saturating_mul(mult);
    if ms == 0 || ms > max_ms {
        return Err(AgentCliError::usage(format!(
            "duration '{raw}' must be between 1ms and {max_ms}ms"
        )));
    }
    Ok(ms)
}

pub fn read_optional_body(
    inline: Option<String>,
    file: Option<&Path>,
    from_stdin: bool,
    label: &str,
) -> AgentCliResult<Option<String>> {
    let count =
        usize::from(inline.is_some()) + usize::from(file.is_some()) + usize::from(from_stdin);
    if count > 1 {
        return Err(AgentCliError::usage(format!(
            "provide at most one source for {label}: inline, --file, or --stdin"
        )));
    }
    if let Some(s) = inline {
        return Ok(Some(s));
    }
    if let Some(p) = file {
        let content = std::fs::read_to_string(p).map_err(|e| {
            AgentCliError::new(
                "IO_ERROR",
                format!("failed reading {label} '{}': {e}", p.display()),
            )
        })?;
        return Ok(Some(content));
    }
    if from_stdin {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| AgentCliError::new("IO_ERROR", format!("failed reading stdin: {e}")))?;
        return Ok(Some(buf));
    }
    Ok(None)
}

pub fn parse_header_pair(raw: &str) -> AgentCliResult<(String, String)> {
    let (k, v) = raw.split_once(':').ok_or_else(|| {
        AgentCliError::usage(format!("invalid header '{raw}', expected Name:Value"))
    })?;
    let key = k.trim();
    if key.is_empty() {
        return Err(AgentCliError::usage(format!(
            "invalid header '{raw}', header name cannot be empty"
        )));
    }
    Ok((key.to_string(), v.trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn helpers_cover_duration_headers_body_and_error_formatting() {
        assert_eq!(parse_duration_ms("500ms", 60_000).unwrap(), 500);
        assert_eq!(parse_duration_ms("2s", 60_000).unwrap(), 2_000);
        assert_eq!(parse_duration_ms("1m", 120_000).unwrap(), 60_000);
        assert_eq!(parse_duration_ms("1h", 3_600_000).unwrap(), 3_600_000);
        assert_eq!(parse_duration_ms("3", 60_000).unwrap(), 3_000);
        assert!(parse_duration_ms("", 60_000).is_err());
        assert!(parse_duration_ms("abc", 60_000).is_err());
        assert!(parse_duration_ms("0ms", 60_000).is_err());
        assert!(parse_duration_ms("99999ms", 1000).is_err());

        assert_eq!(
            parse_header_pair("X-Test: hello:world").unwrap(),
            ("X-Test".to_string(), "hello:world".to_string())
        );
        assert!(parse_header_pair("NoColon").is_err());
        assert!(parse_header_pair(": empty").is_err());

        let dir = tempfile::tempdir().unwrap();
        let body_path = dir.path().join("body.txt");
        std::fs::write(&body_path, "file-body").unwrap();
        assert_eq!(
            read_optional_body(Some("inline".into()), None, false, "body").unwrap(),
            Some("inline".into())
        );
        assert_eq!(
            read_optional_body(None, Some(&body_path), false, "body").unwrap(),
            Some("file-body".into())
        );
        assert_eq!(read_optional_body(None, None, false, "body").unwrap(), None);
        assert!(read_optional_body(Some("a".into()), Some(&body_path), false, "body").is_err());
        let missing = dir.path().join("missing.txt");
        assert!(read_optional_body(None, Some(&missing), false, "body").is_err());

        assert_eq!(
            effective_format(DevtoolsFormat::Text, true),
            DevtoolsFormat::Json
        );
        assert_eq!(
            effective_format(DevtoolsFormat::JsonPretty, false),
            DevtoolsFormat::JsonPretty
        );
        print_json_value(&json!({"ok": true}), DevtoolsFormat::JsonPretty);
        print_json_value(&json!({"ok": true}), DevtoolsFormat::Json);

        let err = AgentCliError::timeout("waited too long")
            .retryable(true)
            .with_hint("retry later");
        assert_eq!(err.exit_code, EXIT_TIMEOUT);
        print_cli_error(&err, DevtoolsFormat::Text);
        print_cli_error(&err, DevtoolsFormat::Json);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn admin_json_client_maps_http_status_empty_and_parse_errors() {
        let server = MockServer::start().await;
        for (route, status, body) in [
            ("/_bifrost/api/err401", 401, r#"{"error":"unauthorized"}"#),
            ("/_bifrost/api/err404", 404, r#"{"message":"not found"}"#),
            ("/_bifrost/api/err409", 409, r#"{"error":"conflict"}"#),
            (
                "/_bifrost/api/err504",
                504,
                r#"{"error":"gateway timeout"}"#,
            ),
            ("/_bifrost/api/err500", 500, "internal failure"),
            ("/_bifrost/api/err400", 400, r#"{"error":"bad request"}"#),
            ("/_bifrost/api/empty", 200, ""),
            ("/_bifrost/api/badjson", 200, "not-json"),
        ] {
            Mock::given(method("GET"))
                .and(path(route))
                .respond_with(ResponseTemplate::new(status).set_body_string(body))
                .mount(&server)
                .await;
        }
        let client = AdminJsonClient::with_base_url(server.uri(), Duration::from_secs(2));
        assert_eq!(
            client.get_json("/err401").unwrap_err().body.code,
            "UNAUTHORIZED"
        );
        assert_eq!(
            client.get_json("/err404").unwrap_err().body.code,
            "NOT_FOUND"
        );
        assert_eq!(
            client.get_json("/err409").unwrap_err().body.code,
            "CONFLICT"
        );
        assert_eq!(
            client.get_json("/err504").unwrap_err().exit_code,
            EXIT_TIMEOUT
        );
        assert_eq!(
            client.get_json("/err500").unwrap_err().body.code,
            "SERVER_ERROR"
        );
        assert_eq!(
            client.get_json("/err400").unwrap_err().body.code,
            "API_ERROR"
        );
        assert_eq!(client.get_json("/empty").unwrap()["ok"], true);
        assert_eq!(
            client.get_json("/badjson").unwrap_err().body.code,
            "PARSE_ERROR"
        );

        let unreachable = AdminJsonClient::with_base_url(
            "http://127.0.0.1:1".to_string(),
            Duration::from_millis(200),
        );
        assert_eq!(
            unreachable.get_json("/x").unwrap_err().body.code,
            "PROXY_UNREACHABLE"
        );
    }
}
