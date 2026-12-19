use std::time::Duration;

use bifrost_core::{text::truncate_chars_with_suffix, BifrostError, Result};
use bifrost_storage::SyncConfig;
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::types::{RemoteBasicConfigSyncData, RemoteEnv, RemoteUser};

fn truncate_for_log(s: &str, max_len: usize) -> String {
    let suffix = format!("...(truncated, total {} bytes)", s.len());
    truncate_chars_with_suffix(s, max_len, &suffix)
}

#[derive(Debug, Deserialize)]
struct ApiEnvelope<T> {
    code: i32,
    message: String,
    #[serde(default)]
    data: Option<T>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RequestKind {
    Other,
    RuleCreate,
    RuleWrite,
    RuleRename,
}

impl RequestKind {
    fn is_rule_rejection(self, status: reqwest::StatusCode, body: &str) -> bool {
        use reqwest::StatusCode;

        match status {
            StatusCode::CONFLICT => self != Self::Other,
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => self == Self::RuleRename,
            // Some rule servers return name-validation errors with HTTP 404.
            StatusCode::NOT_FOUND if self == Self::RuleRename => {
                serde_json::from_str::<ApiEnvelope<serde_json::Value>>(body)
                    .is_ok_and(|reply| reply.code != 0)
            }
            _ => false,
        }
    }
}

impl ApiEnvelope<RemoteEnv> {
    fn confirmed_env(self, user_id: &str, name: &str, kind: RequestKind) -> Result<RemoteEnv> {
        if self.code != 0 {
            let message = format!(
                "sync server rejected rule '{}' (code {}): {}",
                name, self.code, self.message
            );
            return Err(match kind {
                RequestKind::RuleCreate | RequestKind::RuleRename => BifrostError::Rule(message),
                RequestKind::Other | RequestKind::RuleWrite => BifrostError::Network(message),
            });
        }
        let env = self.data.ok_or_else(|| {
            BifrostError::Network(format!("sync server returned empty data for rule '{name}'"))
        })?;
        if env.id.is_empty() || env.user_id != user_id || env.name != name {
            return Err(BifrostError::Rule(format!(
                "sync server did not confirm rule '{name}' for user '{user_id}': received id '{}' for user '{}' with name '{}'",
                env.id, env.user_id, env.name
            )));
        }
        Ok(env)
    }
}

#[derive(Debug, Deserialize, Default)]
struct EnvList {
    list: Vec<RemoteEnv>,
}

#[derive(Debug, Deserialize, Default)]
struct UserEnvelope {
    user_id: String,
    #[serde(default)]
    nickname: String,
    #[serde(default)]
    avatar: String,
    #[serde(default)]
    email: String,
}

#[derive(Debug, Serialize)]
struct CreateEnvRequest<'a> {
    user_id: &'a str,
    name: &'a str,
    rule: &'a str,
}

#[derive(Debug, Serialize)]
struct UpdateEnvRequest<'a> {
    id: &'a str,
    user_id: &'a str,
    name: &'a str,
    rule: &'a str,
}

#[derive(Debug, Serialize)]
pub struct SyncBasicConfigCheckItem {
    pub id: String,
    pub user_id: String,
    pub config_key: String,
    pub update_time: String,
    pub hash: String,
}

#[derive(Debug, Serialize)]
pub struct SyncBasicConfigUpdateItem {
    pub user_id: String,
    pub config_key: String,
    pub value_json: String,
    pub hash: String,
}

#[derive(Debug, Serialize)]
struct SyncBasicConfigRequest {
    user_ids: Vec<String>,
    check_list: Vec<SyncBasicConfigCheckItem>,
    update_list: Vec<SyncBasicConfigUpdateItem>,
    delete_list: Vec<serde_json::Value>,
}

#[derive(Clone)]
pub struct SyncHttpClient {
    http: reqwest::Client,
}

impl SyncHttpClient {
    pub fn new(config: &SyncConfig) -> Result<Self> {
        let http = bifrost_core::outbound_reqwest_client_builder()
            .connect_timeout(Duration::from_millis(config.connect_timeout_ms.max(500)))
            .redirect(reqwest::redirect::Policy::limited(10))
            .build()
            .map_err(|e| BifrostError::Network(format!("failed to build sync client: {e}")))?;
        Ok(Self { http })
    }

    pub async fn probe_reachable(&self, config: &SyncConfig) -> bool {
        let url = format!(
            "{}/v4/sso/check",
            config.remote_base_url.trim_end_matches('/')
        );
        match self.http.get(url).send().await {
            Ok(response) => response.status().is_success() || response.status().as_u16() == 401,
            Err(_) => false,
        }
    }

    pub fn login_url(&self, config: &SyncConfig, callback_url: &str) -> String {
        format!(
            "{}/v4/sso/login?next={}",
            config.remote_base_url.trim_end_matches('/'),
            urlencoding::encode(callback_url)
        )
    }

    pub fn login_url_with_reauth(&self, config: &SyncConfig, callback_url: &str) -> String {
        let login_url = self.login_url(config, callback_url);
        format!(
            "{}/v4/sso/logout?next={}",
            config.remote_base_url.trim_end_matches('/'),
            urlencoding::encode(&login_url)
        )
    }

    pub async fn get_user_info(
        &self,
        config: &SyncConfig,
        token: &str,
    ) -> Result<Option<RemoteUser>> {
        let url = format!(
            "{}/v4/sso/info",
            config.remote_base_url.trim_end_matches('/')
        );
        let response = self
            .http
            .get(url)
            .header("x-bifrost-token", token)
            .send()
            .await
            .map_err(|e| BifrostError::Network(format!("sync user info request failed: {e}")))?;

        if response.status().as_u16() == 401 {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(BifrostError::Network(format!(
                "sync user info returned HTTP {}",
                response.status()
            )));
        }
        let body = response
            .json::<ApiEnvelope<UserEnvelope>>()
            .await
            .map_err(|e| BifrostError::Network(format!("invalid sync user info response: {e}")))?;
        if body.code != 0 {
            return Err(BifrostError::Network(format!(
                "sync user info returned error code: {}",
                body.code
            )));
        }
        let Some(data) = body.data else {
            return Ok(None);
        };
        Ok(Some(RemoteUser {
            user_id: data.user_id,
            nickname: data.nickname,
            avatar: data.avatar,
            email: data.email,
        }))
    }

    pub async fn logout(&self, config: &SyncConfig, token: &str) -> Result<()> {
        let url = format!(
            "{}/v4/sso/logout",
            config.remote_base_url.trim_end_matches('/')
        );
        let _ = self
            .http
            .get(url)
            .header("x-bifrost-token", token)
            .send()
            .await
            .map_err(|e| BifrostError::Network(format!("sync logout request failed: {e}")))?;
        Ok(())
    }

    pub async fn search_envs(
        &self,
        config: &SyncConfig,
        token: &str,
        user_id: &str,
    ) -> Result<Vec<RemoteEnv>> {
        let url = format!(
            "{}/v4/env?user_id={}&offset=0&limit=500",
            config.remote_base_url.trim_end_matches('/'),
            urlencoding::encode(user_id)
        );
        let response: ApiEnvelope<EnvList> = self
            .request_json(
                reqwest::Method::GET,
                &url,
                token,
                None::<&()>,
                None::<&()>,
                RequestKind::Other,
            )
            .await?;
        Ok(response.data.map(|data| data.list).unwrap_or_default())
    }

    pub async fn create_env(
        &self,
        config: &SyncConfig,
        token: &str,
        user_id: &str,
        name: &str,
        rule: &str,
    ) -> Result<RemoteEnv> {
        let url = format!("{}/v4/env", config.remote_base_url.trim_end_matches('/'));
        let response: ApiEnvelope<RemoteEnv> = self
            .request_json(
                reqwest::Method::POST,
                &url,
                token,
                None::<&()>,
                Some(&CreateEnvRequest {
                    user_id,
                    name,
                    rule,
                }),
                RequestKind::RuleCreate,
            )
            .await?;
        let created = response.confirmed_env(user_id, name, RequestKind::RuleCreate)?;
        // An idempotent POST can return an existing rule without changing it.
        if created.rule != rule {
            return Err(BifrostError::Rule(format!(
                "cannot bind '{name}': the remote rule has different content; choose another name"
            )));
        }
        Ok(created)
    }

    pub async fn update_env(
        &self,
        config: &SyncConfig,
        token: &str,
        env: &RemoteEnv,
        name: &str,
        rule: &str,
    ) -> Result<RemoteEnv> {
        let url = format!(
            "{}/v4/env/{}",
            config.remote_base_url.trim_end_matches('/'),
            env.id
        );
        let kind = if name == env.name {
            RequestKind::RuleWrite
        } else {
            RequestKind::RuleRename
        };
        let response: ApiEnvelope<RemoteEnv> = self
            .request_json(
                reqwest::Method::PATCH,
                &url,
                token,
                None::<&()>,
                Some(&UpdateEnvRequest {
                    id: &env.id,
                    user_id: &env.user_id,
                    name,
                    rule,
                }),
                kind,
            )
            .await?;
        let updated = response.confirmed_env(&env.user_id, name, kind)?;
        if updated.id != env.id {
            return Err(BifrostError::Rule(format!(
                "sync update expected id '{}', received id '{}'",
                env.id, updated.id
            )));
        }
        Ok(updated)
    }

    pub async fn delete_env_by_id(
        &self,
        config: &SyncConfig,
        token: &str,
        remote_id: &str,
        remote_user_id: &str,
    ) -> Result<()> {
        let url = format!(
            "{}/v4/env/{}?user_id={}",
            config.remote_base_url.trim_end_matches('/'),
            remote_id,
            urlencoding::encode(remote_user_id)
        );
        let response = self
            .http
            .delete(&url)
            .header("x-bifrost-token", token)
            .header("Content-Type", "application/json")
            .send()
            .await
            .map_err(|e| BifrostError::Network(format!("sync request failed: {e}")))?;

        let status = response.status();
        if status.as_u16() == 401 {
            return Err(BifrostError::Network("sync unauthorized".to_string()));
        }
        if status.as_u16() == 404 {
            return Ok(());
        }

        let response_text = response.text().await.map_err(|e| {
            BifrostError::Network(format!(
                "sync response body read failed: {e} (method=DELETE url={url} status={status})"
            ))
        })?;

        if !status.is_success() {
            let preview = truncate_for_log(&response_text, 500);
            return Err(BifrostError::Network(format!(
                "sync delete failed with status {status} (url={url}): {preview}"
            )));
        }

        let _: ApiEnvelope<serde_json::Value> = serde_json::from_str(&response_text).map_err(|e| {
            let preview = truncate_for_log(&response_text, 500);
            BifrostError::Network(format!(
                "invalid sync response: {e} (method=DELETE url={url} status={status} body_preview={preview})"
            ))
        })?;
        Ok(())
    }

    pub async fn sync_basic_configs(
        &self,
        config: &SyncConfig,
        token: &str,
        user_id: &str,
        check_list: Vec<SyncBasicConfigCheckItem>,
        update_list: Vec<SyncBasicConfigUpdateItem>,
    ) -> Result<RemoteBasicConfigSyncData> {
        let url = format!(
            "{}/v4/config/sync",
            config.remote_base_url.trim_end_matches('/')
        );
        let response: ApiEnvelope<RemoteBasicConfigSyncData> = self
            .request_json(
                reqwest::Method::POST,
                &url,
                token,
                None::<&()>,
                Some(&SyncBasicConfigRequest {
                    user_ids: vec![user_id.to_string()],
                    check_list,
                    update_list,
                    delete_list: Vec::new(),
                }),
                RequestKind::Other,
            )
            .await?;
        response.data.ok_or_else(|| {
            BifrostError::Network("sync basic config returned empty data".to_string())
        })
    }

    pub async fn proxy_forward(
        &self,
        config: &SyncConfig,
        token: &str,
        method: reqwest::Method,
        path: &str,
        query: Option<&str>,
        body: Option<Vec<u8>>,
    ) -> Result<(u16, String, Vec<u8>)> {
        let mut url = format!("{}{}", config.remote_base_url.trim_end_matches('/'), path);
        if let Some(q) = query {
            if !q.is_empty() {
                url.push('?');
                url.push_str(q);
            }
        }
        let mut request = self
            .http
            .request(method, &url)
            .header("x-bifrost-token", token)
            .header("Content-Type", "application/json");
        if let Some(body) = body {
            request = request.body(body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| BifrostError::Network(format!("sync proxy request failed: {e}")))?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/json")
            .to_string();
        let body = response
            .bytes()
            .await
            .map_err(|e| BifrostError::Network(format!("sync proxy response read failed: {e}")))?
            .to_vec();
        Ok((status, content_type, body))
    }

    async fn request_json<Q, B, T>(
        &self,
        method: reqwest::Method,
        url: &str,
        token: &str,
        query: Option<&Q>,
        body: Option<&B>,
        kind: RequestKind,
    ) -> Result<T>
    where
        Q: Serialize + ?Sized,
        B: Serialize + ?Sized,
        T: DeserializeOwned,
    {
        let method_str = method.to_string();
        let mut request = self
            .http
            .request(method, url)
            .header("x-bifrost-token", token)
            .header("Content-Type", "application/json");
        if let Some(query) = query {
            request = request.query(query);
        }
        if let Some(body) = body {
            request = request.json(body);
        }

        let response = request
            .send()
            .await
            .map_err(|e| BifrostError::Network(format!("sync request failed: {e}")))?;
        let status = response.status();
        if status.as_u16() == 401 {
            return Err(BifrostError::Network("sync unauthorized".to_string()));
        }

        let response_text = response.text().await.map_err(|e| {
            BifrostError::Network(format!(
                "sync response body read failed: {e} (method={method_str} url={url} status={status})"
            ))
        })?;

        if !status.is_success() {
            // A create validation failure belongs to this account. Keep the
            // business error visible without falling back to another provider.
            if kind == RequestKind::RuleCreate && status == reqwest::StatusCode::NOT_FOUND {
                if let Ok(ApiEnvelope {
                    code: -10002,
                    message,
                    ..
                }) = serde_json::from_str::<ApiEnvelope<serde_json::Value>>(&response_text)
                {
                    return Err(BifrostError::Rule(format!(
                        "sync server rejected rule (HTTP 404, code -10002): {}",
                        truncate_for_log(&message, 500)
                    )));
                }
            }
            let preview = truncate_for_log(&response_text, 500);
            tracing::error!(
                target: "bifrost_sync::client",
                %method_str,
                %url,
                status = status.as_u16(),
                response_body = %preview,
                "sync request returned non-success status"
            );
            let message = format!("sync request failed with status {status} (method={method_str} url={url}): {preview}");
            return Err(if kind.is_rule_rejection(status, &response_text) {
                BifrostError::Rule(message)
            } else {
                BifrostError::Network(message)
            });
        }

        serde_json::from_str::<T>(&response_text).map_err(|e| {
            let preview = truncate_for_log(&response_text, 500);
            tracing::error!(
                target: "bifrost_sync::client",
                %method_str,
                %url,
                status = status.as_u16(),
                error = %e,
                response_body = %preview,
                "failed to decode sync response JSON"
            );
            BifrostError::Network(format!(
                "invalid sync response: {e} (method={method_str} url={url} status={status} body_preview={preview})"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // An address guaranteed to fail to connect quickly: TEST-NET-1 (RFC 5737)
    // is non-routable, so connect attempts fail fast without any listener.
    fn unreachable_config() -> SyncConfig {
        SyncConfig {
            remote_base_url: "http://192.0.2.1:9".to_string(),
            connect_timeout_ms: 500,
            ..SyncConfig::default()
        }
    }

    fn client() -> SyncHttpClient {
        SyncHttpClient::new(&unreachable_config()).expect("client builds")
    }

    #[test]
    fn truncate_for_log_passes_short_and_truncates_long() {
        // Short strings are returned unchanged.
        assert_eq!(truncate_for_log("hello", 100), "hello");
        // Long strings get truncated with a byte-count suffix.
        let long = "x".repeat(50);
        let out = truncate_for_log(&long, 10);
        assert!(out.contains("truncated"));
        assert!(out.contains("total 50 bytes"));
    }

    #[test]
    fn new_clamps_tiny_connect_timeout() {
        // connect_timeout_ms below 500 is clamped to 500 (no panic, builds ok).
        let cfg = SyncConfig {
            connect_timeout_ms: 1,
            ..SyncConfig::default()
        };
        assert!(SyncHttpClient::new(&cfg).is_ok());
    }

    #[test]
    fn login_url_encodes_callback_and_trims_slash() {
        let client = client();
        let cfg = SyncConfig {
            remote_base_url: "https://example.com/".to_string(),
            ..SyncConfig::default()
        };
        let url = client.login_url(&cfg, "http://127.0.0.1/cb?x=1");
        assert_eq!(
            url,
            "https://example.com/v4/sso/login?next=http%3A%2F%2F127.0.0.1%2Fcb%3Fx%3D1"
        );
    }

    #[test]
    fn login_url_with_reauth_wraps_logout_then_login() {
        let client = client();
        let cfg = SyncConfig {
            remote_base_url: "https://example.com".to_string(),
            ..SyncConfig::default()
        };
        let url = client.login_url_with_reauth(&cfg, "http://cb");
        assert!(url.starts_with("https://example.com/v4/sso/logout?next="));
        // The encoded inner login URL is present.
        assert!(url.contains("sso%2Flogin"));
    }

    #[tokio::test]
    async fn probe_reachable_is_false_when_unreachable() {
        let client = client();
        assert!(!client.probe_reachable(&unreachable_config()).await);
    }

    #[tokio::test]
    async fn get_user_info_errors_on_connection_failure() {
        let client = client();
        let err = client
            .get_user_info(&unreachable_config(), "tok")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn logout_errors_on_connection_failure() {
        let client = client();
        let err = client
            .logout(&unreachable_config(), "tok")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn search_envs_errors_on_connection_failure() {
        let client = client();
        let err = client
            .search_envs(&unreachable_config(), "tok", "user/id")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn create_env_errors_on_connection_failure() {
        let client = client();
        let err = client
            .create_env(&unreachable_config(), "tok", "u", "name", "rule")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn create_env_requires_a_confirmed_remote_binding() {
        let client = client();
        for (body, message) in [
            (r#"{"code":0,"message":"ok","data":null}"#, "empty data"),
            (
                r#"{"code":0,"message":"ok","data":{"user_id":"u","name":"draft"}}"#,
                "received id ''",
            ),
            (
                r#"{"code":0,"message":"ok","data":{"id":"R","user_id":"other","name":"draft"}}"#,
                "for user 'other'",
            ),
            (
                r#"{"code":1,"message":"name already exists","data":null}"#,
                "name already exists",
            ),
        ] {
            let base = spawn_canned_server("200 OK", body).await;
            let error = client
                .create_env(&config_for(&base), "tok", "u", "draft", "# New rule")
                .await
                .unwrap_err();
            assert!(error.to_string().contains(message));
        }
    }

    #[tokio::test]
    async fn update_env_errors_on_connection_failure() {
        let client = client();
        let env = RemoteEnv {
            id: "e1".into(),
            user_id: "u1".into(),
            name: "n".into(),
            ..RemoteEnv::default()
        };
        let err = client
            .update_env(&unreachable_config(), "tok", &env, "new-name", "rule")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn update_env_requires_confirmation_of_the_requested_rename() {
        use wiremock::matchers::{body_json, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let env = RemoteEnv {
            id: "e1".into(),
            user_id: "u1".into(),
            name: "draft".into(),
            ..RemoteEnv::default()
        };
        let server = MockServer::start().await;
        let config = config_for(&server.uri());
        let client = client();
        for (code, id, user_id, name, expected_error) in [
            (0, "e1", "u1", "rule-a", None),
            (0, "e1", "u1", "draft", Some("with name 'draft'")),
            (0, "e2", "u1", "rule-a", Some("received id 'e2'")),
            (0, "e1", "u2", "rule-a", Some("for user 'u2'")),
            (1, "e1", "u1", "rule-a", Some("name already exists")),
        ] {
            let _mock = Mock::given(method("PATCH"))
                .and(path("/v4/env/e1"))
                .and(body_json(serde_json::json!({
                    "id": "e1", "user_id": "u1", "name": "rule-a", "rule": "body A"
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": code,
                    "message": if code == 0 { "ok" } else { "name already exists" },
                    "data": {"id": id, "user_id": user_id, "name": name}
                })))
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let result = client
                .update_env(&config, "tok", &env, "rule-a", "body A")
                .await;
            match expected_error {
                Some(message) => assert!(result.unwrap_err().to_string().contains(message)),
                None => assert_eq!(result.unwrap().name, "rule-a"),
            }
        }
    }

    #[tokio::test]
    async fn delete_env_by_id_errors_on_connection_failure() {
        let client = client();
        let err = client
            .delete_env_by_id(&unreachable_config(), "tok", "id", "uid")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn proxy_forward_errors_on_connection_failure() {
        let client = client();
        let err = client
            .proxy_forward(
                &unreachable_config(),
                "tok",
                reqwest::Method::POST,
                "/v4/env",
                Some("a=1"),
                Some(b"{}".to_vec()),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn proxy_forward_empty_query_is_ignored() {
        // Exercises the `q.is_empty()` branch (query present but empty).
        let client = client();
        let err = client
            .proxy_forward(
                &unreachable_config(),
                "tok",
                reqwest::Method::GET,
                "/v4/env",
                Some(""),
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    // --- Loopback server fixtures exercising response-decoding branches ---

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// Spawn a one-shot loopback server that replies to a single request with a
    /// fixed raw HTTP response (status line + headers + body), then returns the
    /// base URL pointing at it.
    async fn spawn_canned_server(status_line: &'static str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = vec![0_u8; 4096];
                let _ = stream.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.flush().await;
            }
        });
        format!("http://{addr}")
    }

    fn config_for(base: &str) -> SyncConfig {
        SyncConfig {
            remote_base_url: base.to_string(),
            connect_timeout_ms: 500,
            ..SyncConfig::default()
        }
    }

    #[tokio::test]
    async fn get_user_info_returns_user_on_success() {
        let base = spawn_canned_server(
            "200 OK",
            r#"{"code":0,"message":"ok","data":{"user_id":"u1","nickname":"N","avatar":"a","email":"e@x"}}"#,
        )
        .await;
        let client = client();
        let user = client
            .get_user_info(&config_for(&base), "tok")
            .await
            .unwrap();
        assert_eq!(user.unwrap().user_id, "u1");
    }

    #[tokio::test]
    async fn get_user_info_returns_none_on_401() {
        let base = spawn_canned_server("401 Unauthorized", "").await;
        let client = client();
        let user = client
            .get_user_info(&config_for(&base), "tok")
            .await
            .unwrap();
        assert!(user.is_none());
    }

    #[tokio::test]
    async fn get_user_info_errors_on_non_success_status() {
        let base = spawn_canned_server("500 Internal Server Error", "boom").await;
        let client = client();
        let err = client
            .get_user_info(&config_for(&base), "tok")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn get_user_info_errors_on_nonzero_code() {
        let base =
            spawn_canned_server("200 OK", r#"{"code":7,"message":"nope","data":null}"#).await;
        let client = client();
        let err = client
            .get_user_info(&config_for(&base), "tok")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn get_user_info_returns_none_when_data_null() {
        let base = spawn_canned_server("200 OK", r#"{"code":0,"message":"ok","data":null}"#).await;
        let client = client();
        let user = client
            .get_user_info(&config_for(&base), "tok")
            .await
            .unwrap();
        assert!(user.is_none());
    }

    #[tokio::test]
    async fn search_envs_decodes_list_on_success() {
        let base = spawn_canned_server(
            "200 OK",
            r#"{"code":0,"message":"ok","data":{"list":[{"id":"e1","user_id":"u1","name":"n","rule":"r","create_time":"t","update_time":"t"}]}}"#,
        )
        .await;
        let client = client();
        let envs = client
            .search_envs(&config_for(&base), "tok", "u1")
            .await
            .unwrap();
        assert_eq!(envs.len(), 1);
        assert_eq!(envs[0].id, "e1");
    }

    #[tokio::test]
    async fn request_json_errors_on_401() {
        let base = spawn_canned_server("401 Unauthorized", "").await;
        let client = client();
        let err = client
            .search_envs(&config_for(&base), "tok", "u1")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn request_json_errors_on_invalid_json() {
        let base = spawn_canned_server("200 OK", "not-json").await;
        let client = client();
        let err = client
            .search_envs(&config_for(&base), "tok", "u1")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn request_json_errors_on_non_success_status() {
        let base = spawn_canned_server("503 Service Unavailable", "down").await;
        let client = client();
        let err = client
            .search_envs(&config_for(&base), "tok", "u1")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn delete_env_by_id_succeeds_on_ok() {
        let base = spawn_canned_server("200 OK", r#"{"code":0,"message":"ok","data":null}"#).await;
        let client = client();
        client
            .delete_env_by_id(&config_for(&base), "tok", "e1", "u1")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn delete_env_by_id_treats_404_as_success() {
        let base = spawn_canned_server("404 Not Found", "missing").await;
        let client = client();
        client
            .delete_env_by_id(&config_for(&base), "tok", "e1", "u1")
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn delete_env_by_id_errors_on_401() {
        let base = spawn_canned_server("401 Unauthorized", "").await;
        let client = client();
        let err = client
            .delete_env_by_id(&config_for(&base), "tok", "e1", "u1")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn delete_env_by_id_errors_on_non_success_status() {
        let base = spawn_canned_server("500 Internal Server Error", "boom").await;
        let client = client();
        let err = client
            .delete_env_by_id(&config_for(&base), "tok", "e1", "u1")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn delete_env_by_id_errors_on_invalid_json() {
        let base = spawn_canned_server("200 OK", "not-json").await;
        let client = client();
        let err = client
            .delete_env_by_id(&config_for(&base), "tok", "e1", "u1")
            .await
            .unwrap_err();
        assert!(matches!(err, BifrostError::Network(_)));
    }

    #[tokio::test]
    async fn proxy_forward_returns_status_and_body() {
        let base = spawn_canned_server("200 OK", r#"{"ok":true}"#).await;
        let client = client();
        let (status, content_type, body) = client
            .proxy_forward(
                &config_for(&base),
                "tok",
                reqwest::Method::GET,
                "/v4/env",
                Some("a=1"),
                Some(b"{}".to_vec()),
            )
            .await
            .unwrap();
        assert_eq!(status, 200);
        assert!(content_type.contains("application/json"));
        assert_eq!(body, br#"{"ok":true}"#);
    }

    #[tokio::test]
    async fn logout_succeeds_against_server() {
        let base = spawn_canned_server("200 OK", "").await;
        let client = client();
        client.logout(&config_for(&base), "tok").await.unwrap();
    }

    #[tokio::test]
    async fn probe_reachable_true_on_success_and_401() {
        let ok_base = spawn_canned_server("200 OK", "").await;
        let client = client();
        assert!(client.probe_reachable(&config_for(&ok_base)).await);

        let unauth_base = spawn_canned_server("401 Unauthorized", "").await;
        assert!(client.probe_reachable(&config_for(&unauth_base)).await);
    }
}
