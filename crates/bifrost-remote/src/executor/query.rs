use super::*;

impl RemoteInvokeExecutor {
    pub(super) fn parse_and_validate_args(&self, command: &RemoteCommand) -> Result<CommandArgs> {
        if matches!(
            command.kind,
            crate::types::CommandKind::ShellExec | crate::types::CommandKind::File
        ) {
            return Ok(CommandArgs::default());
        }

        let args: CommandArgs = match &command.args_json {
            Some(json_str) => serde_json::from_str(json_str)
                .map_err(|e| BifrostError::Config(format!("invalid args_json: {}", e)))?,
            None => CommandArgs::default(),
        };

        if let Some(ref id) = args.id {
            if id.len() > MAX_ID_LEN {
                return Err(BifrostError::Config(format!(
                    "id param too long: {} > {}",
                    id.len(),
                    MAX_ID_LEN
                )));
            }
            if !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return Err(BifrostError::Config(
                    "id param must contain only alphanumeric characters and hyphens".to_string(),
                ));
            }
        }

        if let Some(ref query) = args.query {
            if query.len() > MAX_QUERY_LEN {
                return Err(BifrostError::Config(format!(
                    "query param too long: {} > {}",
                    query.len(),
                    MAX_QUERY_LEN
                )));
            }
            if query.chars().any(|c| c.is_ascii_control()) {
                return Err(BifrostError::Config(
                    "query param must not contain ASCII control characters".to_string(),
                ));
            }
        }

        if let Some(ref d) = args.direction {
            if !ALLOWED_DIRECTIONS.contains(&d.as_str()) {
                return Err(BifrostError::Config(format!(
                    "direction must be one of: {}",
                    ALLOWED_DIRECTIONS.join(", ")
                )));
            }
        }

        if let Some(ref m) = args.method {
            if !ALLOWED_METHODS.contains(&m.as_str()) {
                return Err(BifrostError::Config(format!(
                    "method must be one of: {}",
                    ALLOWED_METHODS.join(", ")
                )));
            }
        }

        if let Some(ref p) = args.protocol {
            if !ALLOWED_PROTOCOLS.contains(&p.as_str()) {
                return Err(BifrostError::Config(format!(
                    "protocol must be one of: {}",
                    ALLOWED_PROTOCOLS.join(", ")
                )));
            }
        }

        validate_string_param(&args.host, "host", MAX_HOST_LEN, is_host_char)?;
        validate_string_param(&args.url, "url", MAX_URL_LEN, is_url_char)?;
        validate_string_param(&args.path, "path", MAX_PATH_LEN, is_path_char)?;
        validate_string_param(
            &args.content_type,
            "content_type",
            MAX_CONTENT_TYPE_LEN,
            is_content_type_char,
        )?;
        validate_string_param(
            &args.client_ip,
            "client_ip",
            MAX_CLIENT_IP_LEN,
            is_client_ip_char,
        )?;
        validate_string_param(
            &args.client_app,
            "client_app",
            MAX_CLIENT_APP_LEN,
            is_client_app_char,
        )?;

        for (name, val) in [
            ("status", args.status),
            ("status_min", args.status_min),
            ("status_max", args.status_max),
        ] {
            if let Some(v) = val {
                if !(100..=599).contains(&v) {
                    return Err(BifrostError::Config(format!(
                        "{} must be between 100 and 599, got {}",
                        name, v
                    )));
                }
            }
        }

        Ok(args)
    }

    pub(super) fn validate_query(&self, query: &CanonicalQueryCommand) -> Result<()> {
        match query {
            CanonicalQueryCommand::Search(args) => self.validate_search_args(args),
            CanonicalQueryCommand::TrafficList(args) => self.validate_traffic_list_args(args),
            CanonicalQueryCommand::TrafficGet(args) => self.validate_traffic_get_args(args),
            CanonicalQueryCommand::TrafficClear(_) => Err(BifrostError::Config(
                "traffic.clear is not enabled for remote invoke".to_string(),
            )),
        }
    }

    pub(super) fn validate_query_transport_kind(
        &self,
        kind: crate::types::CommandKind,
        query: &CanonicalQueryCommand,
    ) -> Result<()> {
        if kind == crate::types::CommandKind::QueryReadonly
            && query.capability() == bifrost_command::CommandCapability::Mutating
        {
            return Err(BifrostError::Config(format!(
                "mutating query '{}' cannot be sent as query.readonly",
                query.command_id()
            )));
        }
        Ok(())
    }

    pub(super) fn validate_search_args(&self, args: &SearchArgs) -> Result<()> {
        if args.keyword.len() > MAX_QUERY_LEN {
            return Err(BifrostError::Config(format!(
                "query param too long: {} > {}",
                args.keyword.len(),
                MAX_QUERY_LEN
            )));
        }
        if args.keyword.chars().any(|c| c.is_ascii_control()) {
            return Err(BifrostError::Config(
                "query param must not contain ASCII control characters".to_string(),
            ));
        }
        for domain in &args.filters.domains {
            validate_string_param(&Some(domain.clone()), "domain", MAX_HOST_LEN, is_host_char)?;
        }
        for content_type in &args.filters.content_types {
            validate_string_param(
                &Some(content_type.clone()),
                "content_type",
                MAX_CONTENT_TYPE_LEN,
                is_content_type_char,
            )?;
        }
        for protocol in &args.filters.protocols {
            let protocol = protocol.to_lowercase();
            if !ALLOWED_PROTOCOLS.contains(&protocol.as_str()) {
                return Err(BifrostError::Config(format!(
                    "unsupported protocol filter '{}'",
                    protocol
                )));
            }
        }
        for status_range in &args.filters.status_ranges {
            if !matches!(
                status_range.as_str(),
                "2xx" | "3xx" | "4xx" | "5xx" | "error"
            ) {
                return Err(BifrostError::Config(format!(
                    "unsupported status filter '{}'",
                    status_range
                )));
            }
        }
        for condition in &args.filters.conditions {
            match condition.field.as_str() {
                "method" if !ALLOWED_METHODS.contains(&condition.value.as_str()) => {
                    return Err(BifrostError::Config(format!(
                        "unsupported method filter '{}'",
                        condition.value
                    )));
                }
                "method" => {}
                "host" => validate_string_param(
                    &Some(condition.value.clone()),
                    "host",
                    MAX_HOST_LEN,
                    is_host_char,
                )?,
                "path" => validate_string_param(
                    &Some(condition.value.clone()),
                    "path",
                    MAX_PATH_LEN,
                    is_path_char,
                )?,
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn validate_traffic_list_args(&self, args: &TrafficListArgs) -> Result<()> {
        validate_string_param(&args.method, "method", 16, |c| c.is_ascii_uppercase())?;
        validate_string_param(&args.protocol, "protocol", 8, |c| c.is_ascii_lowercase())?;
        validate_string_param(&args.host, "host", MAX_HOST_LEN, is_host_char)?;
        validate_string_param(&args.url, "url", MAX_URL_LEN, is_url_char)?;
        validate_string_param(&args.path, "path", MAX_PATH_LEN, is_path_char)?;
        validate_string_param(
            &args.content_type,
            "content_type",
            MAX_CONTENT_TYPE_LEN,
            is_content_type_char,
        )?;
        validate_string_param(
            &args.client_ip,
            "client_ip",
            MAX_CLIENT_IP_LEN,
            is_client_ip_char,
        )?;
        validate_string_param(
            &args.client_app,
            "client_app",
            MAX_CLIENT_APP_LEN,
            is_client_app_char,
        )?;

        if let Some(method) = &args.method {
            if !ALLOWED_METHODS.contains(&method.as_str()) {
                return Err(BifrostError::Config(format!(
                    "unsupported method '{}'",
                    method
                )));
            }
        }
        if let Some(protocol) = &args.protocol {
            if !ALLOWED_PROTOCOLS.contains(&protocol.as_str()) {
                return Err(BifrostError::Config(format!(
                    "unsupported protocol '{}'",
                    protocol
                )));
            }
        }
        Ok(())
    }

    pub(super) fn validate_traffic_get_args(&self, args: &TrafficGetArgs) -> Result<()> {
        if args.id.len() > MAX_ID_LEN {
            return Err(BifrostError::Config(format!(
                "id param too long: {} > {}",
                args.id.len(),
                MAX_ID_LEN
            )));
        }
        if !args
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
        {
            return Err(BifrostError::Config(
                "id param must contain only alphanumeric characters and hyphens".to_string(),
            ));
        }
        Ok(())
    }

    pub(super) async fn dispatch_query_with_stdout_sink<F, Fut>(
        &self,
        query: &CanonicalQueryCommand,
        on_stdout: &mut F,
    ) -> Result<String>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        match query {
            CanonicalQueryCommand::Search(args) => {
                if self.query_backend.is_some() {
                    self.search_stream_via_service(args, on_stdout).await
                } else {
                    self.search_stream(
                        &args.keyword,
                        args.limit,
                        args.max_results,
                        args.max_scan,
                        on_stdout,
                    )
                    .await
                }
            }
            CanonicalQueryCommand::TrafficList(args) => {
                if let Some(service) = &self.query_backend {
                    let body = service.list_traffic_json(args).await?;
                    self.emit_stdout(on_stdout, body).await
                } else {
                    let legacy_args = self.command_args_from_traffic_list(args);
                    let body = self.list_traffic(&legacy_args).await?;
                    self.emit_stdout(on_stdout, body).await
                }
            }
            CanonicalQueryCommand::TrafficGet(args) => {
                if let Some(service) = &self.query_backend {
                    let body = service.get_traffic_json(args).await?;
                    self.emit_stdout(on_stdout, body).await
                } else {
                    let legacy_args = self.command_args_from_traffic_get(args);
                    let body = self.get_traffic(&args.id, &legacy_args).await?;
                    self.emit_stdout(on_stdout, body).await
                }
            }
            CanonicalQueryCommand::TrafficClear(_) => Err(BifrostError::Config(
                "traffic.clear is not enabled for remote invoke".to_string(),
            )),
        }
    }

    pub(super) fn command_args_from_traffic_list(&self, args: &TrafficListArgs) -> CommandArgs {
        CommandArgs {
            limit: args.limit,
            cursor: args.cursor,
            direction: Some(match args.direction {
                TrafficListDirection::Backward => "backward".to_string(),
                TrafficListDirection::Forward => "forward".to_string(),
            }),
            method: args.method.clone(),
            status: args.status,
            status_min: args.status_min,
            status_max: args.status_max,
            protocol: args.protocol.clone(),
            host: args.host.clone(),
            url: args.url.clone(),
            path: args.path.clone(),
            content_type: args.content_type.clone(),
            client_ip: args.client_ip.clone(),
            client_app: args.client_app.clone(),
            has_rule_hit: args.has_rule_hit,
            is_websocket: args.is_websocket,
            is_sse: args.is_sse,
            is_tunnel: args.is_tunnel,
            ..CommandArgs::default()
        }
    }

    pub(super) fn command_args_from_traffic_get(&self, args: &TrafficGetArgs) -> CommandArgs {
        CommandArgs {
            id: Some(args.id.clone()),
            request_body: Some(args.request_body),
            response_body: Some(args.response_body),
            ..CommandArgs::default()
        }
    }

    pub(super) async fn dispatch_with_stdout_sink<F, Fut>(
        &self,
        command: &RemoteCommand,
        on_stdout: &mut F,
    ) -> Result<String>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let body = match command.command.as_str() {
            "status" => {
                let _args = self.parse_and_validate_args(command)?;
                self.get_status().await?
            }
            "admin.http" => {
                crate::admin_http_proxy::execute_admin_http_proxy_boxed(
                    &self.http,
                    &self.admin_host,
                    self.admin_port,
                    command.args_json.as_deref().unwrap_or("{}"),
                )
                .await?
            }
            _ => {
                return Err(BifrostError::Config(format!(
                    "unhandled command: {}",
                    command.command
                )));
            }
        };
        self.emit_stdout(on_stdout, body).await
    }

    pub(super) fn base_url(&self) -> String {
        format!("http://{}:{}", self.admin_host, self.admin_port)
    }

    pub(super) async fn get_status(&self) -> Result<String> {
        let url = format!("{}/_bifrost/api/system", self.base_url());
        self.http_get(&url, "status").await
    }

    pub(super) async fn list_traffic(&self, args: &CommandArgs) -> Result<String> {
        let mut params: Vec<(String, String)> = Vec::new();

        let limit = args.limit.unwrap_or(50).min(MAX_TRAFFIC_LIST_LIMIT);
        params.push(("limit".to_string(), limit.to_string()));

        if let Some(cursor) = args.cursor {
            params.push(("cursor".to_string(), cursor.to_string()));
        }
        if let Some(ref d) = args.direction {
            params.push(("direction".to_string(), d.clone()));
        }
        if let Some(ref m) = args.method {
            params.push(("method".to_string(), m.clone()));
        }
        if let Some(v) = args.status {
            params.push(("status".to_string(), v.to_string()));
        }
        if let Some(v) = args.status_min {
            params.push(("status_min".to_string(), v.to_string()));
        }
        if let Some(v) = args.status_max {
            params.push(("status_max".to_string(), v.to_string()));
        }
        if let Some(ref p) = args.protocol {
            params.push(("protocol".to_string(), p.clone()));
        }
        if let Some(ref h) = args.host {
            params.push(("host_contains".to_string(), h.clone()));
        }
        if let Some(ref u) = args.url {
            params.push(("url_contains".to_string(), u.clone()));
        }
        if let Some(ref p) = args.path {
            params.push(("path_contains".to_string(), p.clone()));
        }
        if let Some(ref ct) = args.content_type {
            params.push(("content_type".to_string(), ct.clone()));
        }
        if let Some(ref ip) = args.client_ip {
            params.push(("client_ip".to_string(), ip.clone()));
        }
        if let Some(ref app) = args.client_app {
            params.push(("client_app".to_string(), app.clone()));
        }
        if let Some(v) = args.has_rule_hit {
            params.push(("has_rule_hit".to_string(), v.to_string()));
        }
        if let Some(v) = args.is_websocket {
            params.push(("is_websocket".to_string(), v.to_string()));
        }
        if let Some(v) = args.is_sse {
            params.push(("is_sse".to_string(), v.to_string()));
        }
        if let Some(v) = args.is_tunnel {
            params.push(("is_tunnel".to_string(), v.to_string()));
        }

        let qs = params
            .iter()
            .map(|(k, v)| format!("{}={}", k, urlencoding::encode(v)))
            .collect::<Vec<_>>()
            .join("&");

        let url = format!("{}/_bifrost/api/traffic?{}", self.base_url(), qs);
        self.http_get(&url, "traffic.list").await
    }

    pub(super) async fn get_traffic(&self, id: &str, args: &CommandArgs) -> Result<String> {
        let resolved_id = self.resolve_traffic_id(id).await?;
        let url = format!(
            "{}/_bifrost/api/traffic/{}",
            self.base_url(),
            urlencoding::encode(&resolved_id)
        );
        let detail_body = self.http_get(&url, "traffic.get").await?;

        let include_req_body = args.request_body.unwrap_or(false);
        let include_res_body = args.response_body.unwrap_or(false);

        if !include_req_body && !include_res_body {
            return Ok(detail_body);
        }

        let mut detail: serde_json::Value = serde_json::from_str(&detail_body)
            .map_err(|e| BifrostError::Config(format!("failed to parse traffic detail: {}", e)))?;

        if include_req_body {
            let req_url = format!(
                "{}/_bifrost/api/traffic/{}/request-body",
                self.base_url(),
                urlencoding::encode(&resolved_id)
            );
            if let Ok(body_text) = self.http_get(&req_url, "traffic.get/request-body").await {
                if let Ok(body_val) = serde_json::from_str::<serde_json::Value>(&body_text) {
                    detail["request_body"] = body_val;
                }
            }
        }

        if include_res_body {
            let res_url = format!(
                "{}/_bifrost/api/traffic/{}/response-body",
                self.base_url(),
                urlencoding::encode(&resolved_id)
            );
            if let Ok(body_text) = self.http_get(&res_url, "traffic.get/response-body").await {
                if let Ok(body_val) = serde_json::from_str::<serde_json::Value>(&body_text) {
                    detail["response_body"] = body_val;
                }
            }
        }

        serde_json::to_string(&detail)
            .map_err(|e| BifrostError::Config(format!("failed to serialize traffic detail: {}", e)))
    }

    pub(super) async fn http_get(&self, url: &str, label: &str) -> Result<String> {
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| BifrostError::Network(format!("{} request failed: {}", label, e)))?;
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| BifrostError::Network(format!("failed to read {} body: {}", label, e)))?;
        if !status.is_success() {
            return Err(BifrostError::Network(format!(
                "{} returned HTTP {}: {}",
                label, status, body
            )));
        }
        Ok(body)
    }

    pub(super) async fn emit_stdout<F, Fut>(
        &self,
        on_stdout: &mut F,
        body: String,
    ) -> Result<String>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        // Keep each encrypted stdout frame well below Relay's 10 MiB frame cap
        // (and under 2 MiB even after AEAD + Base64 + JSON envelope overhead)
        // while splitting strictly on UTF-8 character boundaries.
        for chunk in split_utf8_chunks(&body, MAX_STDOUT_CHUNK_BYTES) {
            on_stdout(chunk.as_bytes().to_vec()).await?;
        }
        Ok(body)
    }

    pub(super) async fn resolve_traffic_id(&self, id: &str) -> Result<String> {
        if !id.chars().all(|c| c.is_ascii_digit()) {
            return Ok(id.to_string());
        }

        let seq: u64 = id
            .parse()
            .map_err(|_| BifrostError::Parse(format!("invalid traffic sequence: {}", id)))?;

        if let Some(exact) = self.find_id_by_exact_sequence(seq).await? {
            return Ok(exact);
        }

        let server_seq = self.fetch_server_sequence().await?;
        let Some(modulus) = 10u64.checked_pow(id.len() as u32) else {
            return Err(BifrostError::NotFound(format!(
                "No traffic record with sequence suffix '{}' found",
                id
            )));
        };

        let suffix = seq % modulus;
        let mut candidate = suffix;
        let mut candidates = Vec::new();
        while candidate <= server_seq {
            candidates.push(candidate);
            match candidate.checked_add(modulus) {
                Some(next) => candidate = next,
                None => break,
            }
        }
        candidates.reverse();

        for candidate_seq in candidates {
            if let Some(found) = self.find_id_by_exact_sequence(candidate_seq).await? {
                return Ok(found);
            }
        }

        Err(BifrostError::NotFound(format!(
            "No traffic record with sequence suffix '{}' found",
            id
        )))
    }

    pub(super) async fn fetch_server_sequence(&self) -> Result<u64> {
        let url = format!("{}/_bifrost/api/traffic?limit=1", self.base_url());
        let body = self.http_get(&url, "traffic.get/server-sequence").await?;
        let parsed: TrafficQueryResult = serde_json::from_str(&body)
            .map_err(|e| BifrostError::Parse(format!("failed to parse traffic list: {}", e)))?;
        Ok(parsed.server_sequence)
    }

    pub(super) async fn find_id_by_exact_sequence(&self, seq: u64) -> Result<Option<String>> {
        let cursor = seq.saturating_add(1);
        let url = format!(
            "{}/_bifrost/api/traffic?limit=1&cursor={}&direction=backward",
            self.base_url(),
            cursor
        );
        let body = self.http_get(&url, "traffic.get/sequence-lookup").await?;
        let parsed: TrafficQueryResult = serde_json::from_str(&body)
            .map_err(|e| BifrostError::Parse(format!("failed to parse traffic lookup: {}", e)))?;
        Ok(parsed
            .records
            .into_iter()
            .next()
            .filter(|record| record.seq == seq)
            .map(|record| record.id))
    }

    pub(super) async fn search_stream_via_service<F, Fut>(
        &self,
        args: &SearchArgs,
        on_stdout: &mut F,
    ) -> Result<String>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let service = self
            .query_backend
            .as_ref()
            .ok_or_else(|| BifrostError::Config("query service not available".to_string()))?
            .clone();

        let (tx, mut rx) = tokio::sync::mpsc::channel::<RemoteSearchEvent>(64);
        let service_args = args.clone();

        let worker = tokio::spawn(async move { service.search_stream(&service_args, tx).await });

        let mut full_output = String::new();
        while let Some(event) = rx.recv().await {
            match event {
                RemoteSearchEvent::ResultJson(payload) => {
                    emit_search_chunk(&mut full_output, on_stdout, sse_event("result", &payload))
                        .await?;
                }
                RemoteSearchEvent::Progress(progress) => {
                    let payload = serde_json::json!({
                        "total_searched": progress.total_searched,
                        "total_matched": progress.total_matched,
                        "next_cursor": progress.next_cursor,
                        "has_more_hint": progress.has_more_hint,
                        "iterations": progress.iterations,
                    });
                    emit_search_chunk(
                        &mut full_output,
                        on_stdout,
                        sse_event("progress", &payload.to_string()),
                    )
                    .await?;
                }
            }
        }

        let response = worker
            .await
            .map_err(|e| BifrostError::Config(format!("search stream worker join failed: {e}")))?;

        match response {
            Ok(response) => {
                let payload = serde_json::json!({
                    "total_searched": response.total_searched,
                    "total_matched": response.total_matched,
                    "next_cursor": response.next_cursor,
                    "has_more": response.has_more,
                    "partial_reason": response.partial_reason,
                    "search_id": response.search_id,
                });
                emit_search_chunk(
                    &mut full_output,
                    on_stdout,
                    sse_event("done", &payload.to_string()),
                )
                .await?;
            }
            Err(error) => {
                let payload = serde_json::json!({ "message": error.to_string() });
                emit_search_chunk(
                    &mut full_output,
                    on_stdout,
                    sse_event("error", &payload.to_string()),
                )
                .await?;
            }
        }

        Ok(full_output)
    }

    pub(super) async fn search_stream<F, Fut>(
        &self,
        query: &str,
        legacy_limit: Option<usize>,
        max_results: Option<usize>,
        max_scan: Option<usize>,
        on_stdout: &mut F,
    ) -> Result<String>
    where
        F: FnMut(Vec<u8>) -> Fut,
        Fut: Future<Output = Result<()>>,
    {
        let url = format!("{}/_bifrost/api/search/stream", self.base_url());
        let search_limit = max_results
            .or(legacy_limit)
            .unwrap_or(50)
            .min(MAX_TRAFFIC_LIST_LIMIT);
        let payload = serde_json::json!({
            "keyword": query,
            "max_results": search_limit,
            "max_scan": max_scan,
        });
        let resp = self
            .http
            .post(&url)
            .timeout(Duration::from_secs(SEARCH_STREAM_TIMEOUT_SECS))
            .json(&payload)
            .send()
            .await
            .map_err(|e| BifrostError::Network(format!("search stream request failed: {}", e)))?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(BifrostError::Network(format!(
                "search stream returned HTTP {}: {}",
                status, body
            )));
        }

        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        if !content_type.contains("text/event-stream") {
            return Err(BifrostError::Network(format!(
                "search stream returned unexpected content-type: {}",
                content_type
            )));
        }

        let mut full_output = String::new();
        let mut stream = resp.bytes_stream();

        while let Some(chunk) = stream.next().await {
            let bytes = chunk
                .map_err(|e| BifrostError::Network(format!("search stream read failed: {}", e)))?;
            emit_search_chunk(
                &mut full_output,
                on_stdout,
                String::from_utf8_lossy(&bytes).into_owned(),
            )
            .await?;
        }

        Ok(full_output)
    }
}

async fn emit_search_chunk<F, Fut>(
    full_output: &mut String,
    on_stdout: &mut F,
    chunk: String,
) -> Result<()>
where
    F: FnMut(Vec<u8>) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    full_output.push_str(&chunk);
    on_stdout(chunk.into_bytes()).await
}

pub(super) fn validate_string_param(
    val: &Option<String>,
    name: &str,
    max_len: usize,
    char_check: fn(char) -> bool,
) -> Result<()> {
    if let Some(ref s) = val {
        if s.len() > max_len {
            return Err(BifrostError::Config(format!(
                "{} param too long: {} > {}",
                name,
                s.len(),
                max_len
            )));
        }
        if !s.chars().all(char_check) {
            return Err(BifrostError::Config(format!(
                "{} param contains invalid characters",
                name
            )));
        }
    }
    Ok(())
}

pub(super) fn append_truncated_bytes(target: &mut Vec<u8>, chunk: &[u8], max_bytes: usize) {
    if target.len() >= max_bytes {
        return;
    }
    let remaining = max_bytes.saturating_sub(target.len());
    target.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
}

/// Lexically normalize a path string by resolving `.` and `..` components
/// without touching the filesystem. The cwd of a shell.exec may not exist yet,
/// so `canonicalize` is unusable here; this pure string normalization prevents
/// `..` from escaping a cwd allowlist prefix. The leading-`/` (POSIX) or
/// drive/UNC prefix is preserved; backslashes are treated as separators so
/// Windows-style paths normalize consistently.
fn lexical_normalize(path: &str) -> String {
    let is_absolute = path.starts_with('/') || path.starts_with('\\');
    let mut stack: Vec<&str> = Vec::new();
    for component in path.split(['/', '\\']) {
        match component {
            "" | "." => {}
            ".." => {
                // Pop a real component; never pop above an absolute root, and
                // for relative paths keep leading `..` so they remain distinct.
                if matches!(stack.last(), Some(&last) if last != "..") {
                    stack.pop();
                } else if !is_absolute {
                    stack.push("..");
                }
            }
            other => stack.push(other),
        }
    }
    let joined = stack.join("/");
    if is_absolute {
        format!("/{joined}")
    } else {
        joined
    }
}

pub(super) fn path_is_within(path: &str, allowed_prefix: &str) -> bool {
    let path = lexical_normalize(path);
    let allowed_prefix = lexical_normalize(allowed_prefix);
    path == allowed_prefix
        || path
            .strip_prefix(&allowed_prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(super) fn sse_event(event: &str, json_data: &str) -> String {
    let data = json_data.replace('\n', "\\n");
    format!("event: {event}\ndata: {data}\n\n")
}

pub(super) fn is_host_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '*')
}

fn is_url_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '.' | '_'
                | '-'
                | ':'
                | '/'
                | '?'
                | '&'
                | '='
                | '%'
                | '+'
                | '~'
                | '#'
                | '@'
                | '!'
                | '$'
                | ','
                | ';'
        )
}

fn is_path_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':' | '/')
}

fn is_content_type_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '.' | '+' | ';' | '=' | ' ')
}

fn is_client_ip_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | ':')
}

fn is_client_app_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ' ' | '(' | ')' | '/')
}

pub(crate) fn sha1_hex(input: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(input.as_bytes());
    let result = hasher.finalize();
    result.iter().fold(String::with_capacity(40), |mut acc, b| {
        use std::fmt::Write;
        let _ = write!(acc, "{:02x}", b);
        acc
    })
}

#[allow(dead_code)]
pub(super) fn render_search_result(item: &SearchResultRow, query: &str) -> String {
    let record = &item.record;
    let mut out = format!(
        "{:>10}  {:>6}  {:>6}  {:7}  {:40}  {:46}  {:>10}  {:>8}\n",
        record.seq,
        format_status(record.s),
        truncate_str(&record.m, 6),
        truncate_str(&record.proto, 7),
        truncate_str(&record.h, 40),
        highlight_keyword(&truncate_str(&record.p, 46), query),
        format_size(record.res_sz),
        format_duration(record.dur),
    );

    for m in item.matches.iter().filter(|m| m.field != "url") {
        out.push_str(&format!(
            "        └─ {}: {}\n",
            m.field,
            highlight_keyword(&truncate_str(&m.preview, 80), query)
        ));
    }

    out
}

#[allow(dead_code)]
pub(super) fn render_search_summary(
    query: &str,
    limit: usize,
    total_searched: usize,
    total_matched: usize,
    has_more: bool,
) -> String {
    let mut out = String::new();
    if total_matched == 0 {
        out.push_str(&format!(
            "No results found for '{}'\n  Scanned {} records (limit: {})\n",
            query,
            format_number(total_searched),
            format_number(limit),
        ));
    } else {
        out.push_str(&format!(
            "\nFound {} matches (scanned {} records, limit: {})\n",
            total_matched,
            format_number(total_searched),
            format_number(limit),
        ));
    }

    if has_more {
        out.push_str("  Search stopped early — more data may match.\n");
    }

    out
}

pub(super) fn format_status(status: u16) -> String {
    if status == 0 {
        "...".to_string()
    } else {
        status.to_string()
    }
}

pub(super) fn format_size(bytes: usize) -> String {
    const KB: usize = 1024;
    const MB: usize = 1024 * KB;

    if bytes >= MB {
        format!("{:.1}MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1}KB", bytes as f64 / KB as f64)
    } else {
        format!("{}B", bytes)
    }
}

pub(super) fn format_duration(duration_ms: u64) -> String {
    if duration_ms >= 1000 {
        format!("{:.2}s", duration_ms as f64 / 1000.0)
    } else {
        format!("{}ms", duration_ms)
    }
}

#[allow(dead_code)]
pub(super) fn format_number(value: usize) -> String {
    let s = value.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (index, ch) in s.chars().rev().enumerate() {
        if index > 0 && index % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub(super) fn truncate_str(input: &str, max_len: usize) -> String {
    let count = input.chars().count();
    if count <= max_len {
        return input.to_string();
    }

    let keep = max_len.saturating_sub(3);
    let mut out = String::new();
    for (index, ch) in input.chars().enumerate() {
        if index >= keep {
            break;
        }
        out.push(ch);
    }
    out.push_str("...");
    out
}

pub(super) fn highlight_keyword(text: &str, keyword: &str) -> String {
    let _ = keyword;
    text.to_string()
}

pub(crate) const MAX_STDOUT_CHUNK_BYTES: usize = 1024 * 1024;

pub(super) fn split_utf8_chunks(body: &str, max_bytes: usize) -> Vec<&str> {
    if body.is_empty() || max_bytes == 0 {
        return Vec::new();
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < body.len() {
        let mut end = (start + max_bytes).min(body.len());
        while end > start && !body.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            end = body[start..]
                .chars()
                .next()
                .map(|ch| start + ch.len_utf8())
                .unwrap_or(body.len());
        }
        chunks.push(&body[start..end]);
        start = end;
    }
    chunks
}
