use std::time::Duration;

use bifrost_core::direct_ureq_agent_builder;
use serde::Serialize;
use serde_json::{json, Value};

use crate::commands::client as admin_client;

pub const EXIT_OK: i32 = 0;
pub const EXIT_ERR: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_TIMEOUT: i32 = 124;

#[derive(Debug, Clone, Serialize)]
pub struct DevtoolsErrorPayload {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct DevtoolsCliError {
    pub exit_code: i32,
    pub payload: DevtoolsErrorPayload,
}

impl DevtoolsCliError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self {
            exit_code: EXIT_ERR,
            payload: DevtoolsErrorPayload {
                code: code.to_string(),
                message: message.into(),
                retryable: false,
                hint: None,
                candidates: None,
            },
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self {
            exit_code: EXIT_USAGE,
            payload: DevtoolsErrorPayload {
                code: "INVALID_ARGUMENT".to_string(),
                message: message.into(),
                retryable: false,
                hint: None,
                candidates: None,
            },
        }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self {
            exit_code: EXIT_TIMEOUT,
            payload: DevtoolsErrorPayload {
                code: "TIMEOUT".to_string(),
                message: message.into(),
                retryable: true,
                hint: Some(
                    "Increase --timeout or verify the target page is still online".to_string(),
                ),
                candidates: None,
            },
        }
    }

    pub fn retryable(mut self, value: bool) -> Self {
        self.payload.retryable = value;
        self
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.payload.hint = Some(hint.into());
        self
    }

    pub fn with_candidates(mut self, candidates: Value) -> Self {
        self.payload.candidates = Some(candidates);
        self
    }

    pub fn to_json_envelope(&self) -> Value {
        json!({
            "ok": false,
            "error": self.payload,
        })
    }
}

pub type DevtoolsResult<T> = Result<T, DevtoolsCliError>;

#[derive(Debug, Clone)]
pub struct DevtoolsApiClient {
    pub port: u16,
    pub base_url_override: Option<String>,
    pub bearer_token_override: Option<String>,
    pub timeout: Duration,
}

impl DevtoolsApiClient {
    pub fn new(port: u16, timeout: Duration) -> Self {
        Self {
            port,
            base_url_override: None,
            bearer_token_override: None,
            timeout,
        }
    }

    #[cfg(test)]
    pub fn with_base_url(base_url: impl Into<String>, timeout: Duration) -> Self {
        Self {
            port: 0,
            base_url_override: Some(base_url.into()),
            bearer_token_override: None,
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

    pub fn ws_url(&self, api_path: &str) -> String {
        let http = self.url(api_path);
        if let Some(rest) = http.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = http.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            http
        }
    }

    pub fn bearer_token(&self) -> Option<String> {
        self.bearer_token_override
            .clone()
            .or_else(admin_client::active_token)
    }

    fn build_agent(&self, read_timeout: Duration) -> bifrost_core::admin_http::Agent {
        direct_ureq_agent_builder()
            .timeout_connect(Duration::from_secs(5))
            .timeout_read(read_timeout)
            .build()
    }

    fn request(
        &self,
        agent: &bifrost_core::admin_http::Agent,
        method: &str,
        api_path: &str,
    ) -> bifrost_core::admin_http::Request {
        let url = self.url(api_path);
        if self.base_url_override.is_some() {
            let req = agent.request(method, &url);
            if let Some(token) = self.bearer_token() {
                req.set("Authorization", &format!("Bearer {token}"))
            } else {
                req
            }
        } else {
            admin_client::authenticated_request(agent, method, &url)
        }
    }

    pub fn get_json(&self, api_path: &str) -> DevtoolsResult<Value> {
        self.get_json_with_timeout(api_path, self.timeout + Duration::from_secs(5))
    }

    pub fn get_json_with_timeout(
        &self,
        api_path: &str,
        read_timeout: Duration,
    ) -> DevtoolsResult<Value> {
        let agent = self.build_agent(read_timeout);
        let resp = self.request(&agent, "GET", api_path).call();
        parse_ureq_json(resp, api_path)
    }

    pub fn post_json(&self, api_path: &str, body: &Value) -> DevtoolsResult<Value> {
        self.post_json_with_timeout(api_path, body, self.timeout + Duration::from_secs(5))
    }

    pub fn post_json_with_timeout(
        &self,
        api_path: &str,
        body: &Value,
        read_timeout: Duration,
    ) -> DevtoolsResult<Value> {
        let agent = self.build_agent(read_timeout);
        let resp = self
            .request(&agent, "POST", api_path)
            .set("Content-Type", "application/json")
            .send_string(&body.to_string());
        parse_ureq_json(resp, api_path)
    }

    pub fn put_json(&self, api_path: &str, body: &Value) -> DevtoolsResult<Value> {
        let agent = self.build_agent(self.timeout + Duration::from_secs(5));
        let resp = self
            .request(&agent, "PUT", api_path)
            .set("Content-Type", "application/json")
            .send_string(&body.to_string());
        parse_ureq_json(resp, api_path)
    }

    pub fn delete_json(&self, api_path: &str) -> DevtoolsResult<Value> {
        let agent = self.build_agent(self.timeout + Duration::from_secs(5));
        let resp = self.request(&agent, "DELETE", api_path).call();
        parse_ureq_json(resp, api_path)
    }

    pub fn try_get_json(&self, api_path: &str) -> Result<Value, (u16, String)> {
        let agent = self.build_agent(self.timeout + Duration::from_secs(5));
        match self.request(&agent, "GET", api_path).call() {
            Ok(resp) => {
                let text = resp.into_string().unwrap_or_default();
                serde_json::from_str(&text).map_err(|e| (500, format!("invalid json: {e}")))
            }
            Err(bifrost_core::admin_http::Error::Status(status, resp)) => {
                let text = resp.into_string().unwrap_or_default();
                Err((status, extract_error_message(&text).unwrap_or(text)))
            }
            Err(bifrost_core::admin_http::Error::Transport(err)) => Err((0, err.to_string())),
        }
    }
}

fn extract_error_message(body: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    parsed
        .get("error")
        .and_then(|v| v.as_str())
        .or_else(|| parsed.get("message").and_then(|v| v.as_str()))
        .map(str::to_string)
}

fn parse_ureq_json(
    resp: Result<bifrost_core::admin_http::Response, bifrost_core::admin_http::Error>,
    api_path: &str,
) -> DevtoolsResult<Value> {
    match resp {
        Ok(ok_resp) => {
            let text = ok_resp.into_string().map_err(|e| {
                DevtoolsCliError::new("IO_ERROR", format!("failed reading response body: {e}"))
            })?;
            serde_json::from_str(&text).map_err(|e| {
                DevtoolsCliError::new("PARSE_ERROR", format!("invalid JSON from {api_path}: {e}"))
            })
        }
        Err(bifrost_core::admin_http::Error::Status(504, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            let msg = extract_error_message(&body)
                .unwrap_or_else(|| format!("request timed out ({api_path})"));
            Err(DevtoolsCliError::timeout(msg))
        }
        Err(bifrost_core::admin_http::Error::Status(404, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            let msg = extract_error_message(&body)
                .unwrap_or_else(|| format!("resource not found ({api_path})"));
            Err(DevtoolsCliError::new("NOT_FOUND", msg))
        }
        Err(bifrost_core::admin_http::Error::Status(401 | 403, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            let msg = extract_error_message(&body)
                .unwrap_or_else(|| format!("unauthorized ({api_path})"));
            Err(DevtoolsCliError::new("UNAUTHORIZED", msg)
                .with_hint("Run `bifrost login` or check Admin API credentials"))
        }
        Err(bifrost_core::admin_http::Error::Status(status, resp)) => {
            let body = resp.into_string().unwrap_or_default();
            let msg = extract_error_message(&body)
                .unwrap_or_else(|| format!("HTTP {status} from {api_path}: {body}"));
            let code = if msg.contains("allowlist") {
                "ALLOWLIST_DENIED"
            } else if msg.contains("not connected") {
                "BRIDGE_DISCONNECTED"
            } else if msg.contains("timed out") {
                return Err(DevtoolsCliError::timeout(msg));
            } else {
                "API_ERROR"
            };
            let retryable = code == "BRIDGE_DISCONNECTED" || status >= 500;
            Err(DevtoolsCliError::new(code, msg).retryable(retryable))
        }
        Err(bifrost_core::admin_http::Error::Transport(err)) => {
            let detail = err.to_string();
            if detail.to_ascii_lowercase().contains("timed out") {
                return Err(DevtoolsCliError::timeout(format!(
                    "request timed out: {detail}"
                )));
            }
            Err(DevtoolsCliError::new(
                "PROXY_UNREACHABLE",
                format!("failed to connect to Bifrost Admin API ({api_path}): {detail}"),
            )
            .retryable(true)
            .with_hint("Check `bifrost status --format json` or pass `-p <port>`"))
        }
    }
}
