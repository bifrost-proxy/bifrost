use std::time::Duration;

use serde_json::{json, Value};

use crate::cli::{
    AgentSkillsCommands, CaMobileDevicesCommands, CaTrustProbeCommands, DevtoolsFormat,
    DiagnosticsCommands, DiagnosticsInvocation, NotifyCommands, NotifyInvocation,
    WorkerJobsCommands, WorkersCommands, WorkersInvocation,
};

use super::agent_cli_http::{
    effective_format, parse_duration_ms, print_cli_error, print_json_value, AdminJsonClient,
    AgentCliError, AgentCliResult, EXIT_OK,
};

pub fn handle_workers_command(port: u16, invocation: WorkersInvocation) -> i32 {
    let format = effective_format(invocation.common.format, invocation.common.json);
    let timeout_ms = match parse_duration_ms(&invocation.common.timeout, 300_000) {
        Ok(ms) => ms,
        Err(err) => {
            print_cli_error(&err, format);
            return err.exit_code;
        }
    };
    let client = AdminJsonClient::new(port, Duration::from_millis(timeout_ms));
    execute_workers(&client, invocation.action, format)
}

pub fn execute_workers(
    client: &AdminJsonClient,
    action: WorkersCommands,
    format: DevtoolsFormat,
) -> i32 {
    match run_workers(client, action, format) {
        Ok(code) => code,
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

fn run_workers(
    client: &AdminJsonClient,
    action: WorkersCommands,
    format: DevtoolsFormat,
) -> AgentCliResult<i32> {
    match action {
        WorkersCommands::List => {
            let res = client.get_json("/workers")?;
            let items = res.as_array().cloned().unwrap_or_default();
            let payload = json!({ "ok": true, "total": items.len(), "workers": items });
            match format {
                DevtoolsFormat::Text => {
                    if items.is_empty() {
                        println!("No managed worker processes running.");
                    } else {
                        for w in &items {
                            println!(
                                "{}  kind={}  state={}  pid={}",
                                w["key"].as_str().unwrap_or("-"),
                                w["worker_kind"]
                                    .as_str()
                                    .or_else(|| w["workerKind"].as_str())
                                    .unwrap_or("-"),
                                w["state"].as_str().unwrap_or("-"),
                                w["pid"]
                                    .as_u64()
                                    .map(|n| n.to_string())
                                    .unwrap_or_else(|| "-".to_string()),
                            );
                        }
                    }
                }
                _ => print_json_value(&payload, format),
            }
        }
        WorkersCommands::Modes => {
            let res = client.get_json("/workers/modes")?;
            let items = res.as_array().cloned().unwrap_or_default();
            let payload = json!({ "ok": true, "modes": items });
            match format {
                DevtoolsFormat::Text => {
                    for m in &items {
                        println!(
                            "{}  mode={}  env={}",
                            m["workerKind"].as_str().unwrap_or("-"),
                            m["executionMode"].as_str().unwrap_or("-"),
                            m["environmentVariable"].as_str().unwrap_or("-"),
                        );
                    }
                }
                _ => print_json_value(&payload, format),
            }
        }
        WorkersCommands::Status { kind } => {
            let enc = urlencoding::encode(&kind);
            let res = client.get_json(&format!("/workers/{enc}"))?;
            let payload = json!({ "ok": true, "kind": kind, "workers": res });
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string())
                    );
                }
                _ => print_json_value(&payload, format),
            }
        }
        WorkersCommands::Start { kind } => worker_lifecycle(client, &kind, "start", format)?,
        WorkersCommands::Stop { kind } => worker_lifecycle(client, &kind, "stop", format)?,
        WorkersCommands::Restart { kind } => worker_lifecycle(client, &kind, "restart", format)?,
        WorkersCommands::Jobs { action } => run_worker_jobs(client, action, format)?,
    }
    Ok(EXIT_OK)
}

fn worker_lifecycle(
    client: &AdminJsonClient,
    kind: &str,
    verb: &str,
    format: DevtoolsFormat,
) -> AgentCliResult<()> {
    let enc = urlencoding::encode(kind);
    let res = client.post_empty(&format!("/workers/{enc}/{verb}"))?;
    let payload = json!({ "ok": true, "result": res });
    match format {
        DevtoolsFormat::Text => {
            println!(
                "Worker '{}' {} completed (affected={})",
                kind,
                verb,
                res["affected"].as_u64().unwrap_or(0)
            );
        }
        _ => print_json_value(&payload, format),
    }
    Ok(())
}

fn run_worker_jobs(
    client: &AdminJsonClient,
    action: WorkerJobsCommands,
    format: DevtoolsFormat,
) -> AgentCliResult<()> {
    match action {
        WorkerJobsCommands::List {
            kind,
            status,
            limit,
        } => {
            let mut path = format!("/worker-jobs?limit={limit}");
            if let Some(k) = kind {
                path.push_str(&format!("&kind={}", urlencoding::encode(&k)));
            }
            if let Some(st) = status {
                path.push_str(&format!("&status={}", urlencoding::encode(&st)));
            }
            let res = client.get_json(&path)?;
            let items = res.as_array().cloned().unwrap_or_default();
            let payload = json!({ "ok": true, "total": items.len(), "jobs": items });
            match format {
                DevtoolsFormat::Text => {
                    if items.is_empty() {
                        println!("No worker jobs found.");
                    } else {
                        for j in &items {
                            println!(
                                "{}  kind={}  status={}",
                                j["job_id"]
                                    .as_str()
                                    .or_else(|| j["id"].as_str())
                                    .unwrap_or("-"),
                                j["worker_kind"].as_str().unwrap_or("-"),
                                j["status"].as_str().unwrap_or("-"),
                            );
                        }
                    }
                }
                _ => print_json_value(&payload, format),
            }
        }
        WorkerJobsCommands::Get { job_id } => {
            let enc = urlencoding::encode(&job_id);
            let res = client.get_json(&format!("/worker-jobs/{enc}"))?;
            match format {
                DevtoolsFormat::Text => println!(
                    "{}",
                    serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string())
                ),
                _ => print_json_value(&json!({ "ok": true, "job": res }), format),
            }
        }
        WorkerJobsCommands::Cancel { job_id } => {
            let enc = urlencoding::encode(&job_id);
            let res = client.post_empty(&format!("/worker-jobs/{enc}/cancel"))?;
            match format {
                DevtoolsFormat::Text => println!("Cancelled worker job '{job_id}': {res}"),
                _ => print_json_value(&json!({ "ok": true, "result": res }), format),
            }
        }
        WorkerJobsCommands::Events { job_id } => {
            let enc = urlencoding::encode(&job_id);
            let res = client.get_json(&format!("/worker-jobs/{enc}/events"))?;
            match format {
                DevtoolsFormat::Text => println!(
                    "{}",
                    serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string())
                ),
                _ => print_json_value(&json!({ "ok": true, "events": res }), format),
            }
        }
        WorkerJobsCommands::Artifacts { job_id } => {
            let enc = urlencoding::encode(&job_id);
            let res = client.get_json(&format!("/worker-jobs/{enc}/artifacts"))?;
            match format {
                DevtoolsFormat::Text => println!(
                    "{}",
                    serde_json::to_string_pretty(&res).unwrap_or_else(|_| res.to_string())
                ),
                _ => print_json_value(&json!({ "ok": true, "artifacts": res }), format),
            }
        }
        WorkerJobsCommands::Artifact {
            job_id,
            artifact_id,
            offset,
            limit,
            tail,
        } => {
            let mut path = format!(
                "/worker-jobs/{}/artifacts/{}",
                urlencoding::encode(&job_id),
                urlencoding::encode(&artifact_id)
            );
            let mut qs = Vec::new();
            if let Some(o) = offset {
                qs.push(format!("offset={o}"));
            }
            if let Some(l) = limit {
                qs.push(format!("limit={l}"));
            }
            if let Some(t) = tail {
                qs.push(format!("tail={t}"));
            }
            if !qs.is_empty() {
                path.push('?');
                path.push_str(&qs.join("&"));
            }
            let content = client.get_text(&path)?;
            match format {
                DevtoolsFormat::Text => println!("{content}"),
                _ => print_json_value(
                    &json!({ "ok": true, "job_id": job_id, "artifact_id": artifact_id, "content": content }),
                    format,
                ),
            }
        }
    }
    Ok(())
}

pub fn handle_notify_command(port: u16, invocation: NotifyInvocation) -> i32 {
    let format = effective_format(invocation.common.format, invocation.common.json);
    let timeout_ms = match parse_duration_ms(&invocation.common.timeout, 300_000) {
        Ok(ms) => ms,
        Err(err) => {
            print_cli_error(&err, format);
            return err.exit_code;
        }
    };
    let client = AdminJsonClient::new(port, Duration::from_millis(timeout_ms));
    execute_notify(&client, invocation.action, format)
}

pub fn execute_notify(
    client: &AdminJsonClient,
    action: NotifyCommands,
    format: DevtoolsFormat,
) -> i32 {
    match run_notify(client, action, format) {
        Ok(code) => code,
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

fn run_notify(
    client: &AdminJsonClient,
    action: NotifyCommands,
    format: DevtoolsFormat,
) -> AgentCliResult<i32> {
    match action {
        NotifyCommands::List {
            notification_type,
            status,
            limit,
            offset,
        } => {
            let mut path = format!("/notifications?limit={limit}&offset={offset}");
            if let Some(t) = notification_type {
                path.push_str(&format!("&type={}", urlencoding::encode(&t)));
            }
            if let Some(st) = status {
                path.push_str(&format!("&status={}", urlencoding::encode(&st)));
            }
            let res = client.get_json(&path)?;
            let items = res["items"].as_array().cloned().unwrap_or_default();
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "Notifications: {} total ({} unread)",
                        res["total"].as_i64().unwrap_or(0),
                        res["unread_count"].as_i64().unwrap_or(0)
                    );
                    for item in &items {
                        println!(
                            "  #{} [{}] ({}) {} - {}",
                            item["id"].as_i64().unwrap_or(0),
                            item["status"].as_str().unwrap_or("-"),
                            item["notification_type"].as_str().unwrap_or("-"),
                            item["title"].as_str().unwrap_or("-"),
                            item["message"].as_str().unwrap_or(""),
                        );
                    }
                }
                DevtoolsFormat::Ndjson => {
                    for item in items {
                        print_json_value(&item, DevtoolsFormat::Ndjson);
                    }
                }
                _ => print_json_value(&json!({ "ok": true, "notifications": res }), format),
            }
        }
        NotifyCommands::Unread => {
            let res = client.get_json("/notifications/unread-count")?;
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "Unread notifications: {}",
                        res["unread_count"].as_i64().unwrap_or(0)
                    );
                }
                _ => print_json_value(
                    &json!({ "ok": true, "unread_count": res["unread_count"] }),
                    format,
                ),
            }
        }
        NotifyCommands::ClientTrust => {
            let res = client.get_json("/notifications/client-trust")?;
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "Untrusted TLS clients: {}",
                        res["untrusted_count"].as_u64().unwrap_or(0)
                    );
                    for item in res["items"].as_array().into_iter().flatten() {
                        println!("  {}", item);
                    }
                }
                _ => print_json_value(&json!({ "ok": true, "client_trust": res }), format),
            }
        }
        NotifyCommands::Read {
            id,
            status,
            action_taken,
        } => {
            let res = client.put_json(
                &format!("/notifications/status/{id}"),
                &json!({ "status": status, "action_taken": action_taken }),
            )?;
            match format {
                DevtoolsFormat::Text => println!("Updated notification #{id} -> {status}"),
                _ => print_json_value(&json!({ "ok": true, "result": res }), format),
            }
        }
        NotifyCommands::ReadAll { notification_type } => {
            let path = match notification_type {
                Some(t) => format!(
                    "/notifications/mark-all-read?type={}",
                    urlencoding::encode(&t)
                ),
                None => "/notifications/mark-all-read".to_string(),
            };
            let res = client.post_empty(&path)?;
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "Marked {} notification(s) as read",
                        res["updated"].as_u64().unwrap_or(0)
                    );
                }
                _ => print_json_value(&json!({ "ok": true, "result": res }), format),
            }
        }
    }
    Ok(EXIT_OK)
}

pub fn handle_diagnostics_command(port: u16, invocation: DiagnosticsInvocation) -> i32 {
    let format = effective_format(invocation.common.format, invocation.common.json);
    let timeout_ms = match parse_duration_ms(&invocation.common.timeout, 300_000) {
        Ok(ms) => ms,
        Err(err) => {
            print_cli_error(&err, format);
            return err.exit_code;
        }
    };
    let client = AdminJsonClient::new(port, Duration::from_millis(timeout_ms));
    execute_diagnostics(
        &client,
        invocation.action.unwrap_or(DiagnosticsCommands::All),
        format,
    )
}

pub fn execute_diagnostics(
    client: &AdminJsonClient,
    action: DiagnosticsCommands,
    format: DevtoolsFormat,
) -> i32 {
    match run_diagnostics(client, action, format) {
        Ok(code) => code,
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

fn run_diagnostics(
    client: &AdminJsonClient,
    action: DiagnosticsCommands,
    format: DevtoolsFormat,
) -> AgentCliResult<i32> {
    let payload = match action {
        DiagnosticsCommands::ProcessResolver => {
            let pr = client.get_json("/diagnostics/process-resolver")?;
            json!({ "ok": true, "process_resolver": pr })
        }
        DiagnosticsCommands::Workers => {
            let workers = client.get_json("/diagnostics/workers")?;
            json!({ "ok": true, "workers": workers })
        }
        DiagnosticsCommands::All => {
            let pr = client.get_json("/diagnostics/process-resolver").ok();
            let workers = client.get_json("/diagnostics/workers")?;
            json!({
                "ok": true,
                "process_resolver": pr,
                "workers": workers,
            })
        }
    };
    match format {
        DevtoolsFormat::Text => {
            println!(
                "{}",
                serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
            );
        }
        _ => print_json_value(&payload, format),
    }
    Ok(EXIT_OK)
}

pub fn handle_ca_trust_probe(port: u16, action: CaTrustProbeCommands) -> i32 {
    let client = AdminJsonClient::new(port, Duration::from_secs(15));
    execute_ca_trust_probe(&client, action)
}

pub fn execute_ca_trust_probe(client: &AdminJsonClient, action: CaTrustProbeCommands) -> i32 {
    let json_flag = matches!(
        action,
        CaTrustProbeCommands::List { json: true }
            | CaTrustProbeCommands::Create { json: true, .. }
            | CaTrustProbeCommands::Get { json: true, .. }
    );
    let format = effective_format(DevtoolsFormat::Text, json_flag);
    let res = match action {
        CaTrustProbeCommands::List { .. } => client.get_json("/trust-probe/sessions"),
        CaTrustProbeCommands::Create { ttl_seconds, .. } => {
            let body = match ttl_seconds {
                Some(ttl) => json!({ "ttl_seconds": ttl }),
                None => json!({}),
            };
            client.post_json("/trust-probe/sessions", &body)
        }
        CaTrustProbeCommands::Get { session_id, .. } => client.get_json(&format!(
            "/trust-probe/sessions/{}",
            urlencoding::encode(&session_id)
        )),
    };
    match res {
        Ok(val) => {
            match format {
                DevtoolsFormat::Text => println!(
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                ),
                _ => print_json_value(&json!({ "ok": true, "data": val }), format),
            }
            EXIT_OK
        }
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

pub fn handle_ca_mobile_devices(port: u16, action: CaMobileDevicesCommands) -> i32 {
    let client = AdminJsonClient::new(port, Duration::from_secs(15));
    execute_ca_mobile_devices(&client, action)
}

pub fn execute_ca_mobile_devices(client: &AdminJsonClient, action: CaMobileDevicesCommands) -> i32 {
    let json_flag = matches!(
        action,
        CaMobileDevicesCommands::List { json: true, .. }
            | CaMobileDevicesCommands::Session { json: true, .. }
    );
    let format = effective_format(DevtoolsFormat::Text, json_flag);
    let res = match action {
        CaMobileDevicesCommands::List { refresh, .. } => {
            if refresh {
                client.post_empty("/mobile-devices/refresh")
            } else {
                client.get_json("/mobile-devices")
            }
        }
        CaMobileDevicesCommands::Session { session_id, .. } => client.get_json(&format!(
            "/mobile-devices/install-sessions/{}",
            urlencoding::encode(&session_id)
        )),
    };
    match res {
        Ok(val) => {
            match format {
                DevtoolsFormat::Text => println!(
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                ),
                _ => print_json_value(&json!({ "ok": true, "data": val }), format),
            }
            EXIT_OK
        }
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

pub fn handle_agent_skills(port: u16, action: AgentSkillsCommands) -> i32 {
    let client = AdminJsonClient::new(port, Duration::from_secs(30));
    execute_agent_skills(&client, action)
}

pub fn execute_agent_skills(client: &AdminJsonClient, action: AgentSkillsCommands) -> i32 {
    let json_flag = matches!(
        action,
        AgentSkillsCommands::List { json: true }
            | AgentSkillsCommands::Get { json: true, .. }
            | AgentSkillsCommands::Add { json: true, .. }
            | AgentSkillsCommands::Update { json: true, .. }
            | AgentSkillsCommands::Delete { json: true, .. }
            | AgentSkillsCommands::Validate { json: true, .. }
            | AgentSkillsCommands::Test { json: true, .. }
    );
    let format = effective_format(DevtoolsFormat::Text, json_flag);
    let res: AgentCliResult<Value> = match action {
        AgentSkillsCommands::List { .. } => client.get_json("/im-gateway/agent/skills"),
        AgentSkillsCommands::Get { name, .. } => client.get_json(&format!(
            "/im-gateway/agent/skills/{}",
            urlencoding::encode(&name)
        )),
        AgentSkillsCommands::Add { payload_file, .. } => read_json_file(&payload_file)
            .and_then(|v| client.post_json("/im-gateway/agent/skills", &v)),
        AgentSkillsCommands::Update {
            name,
            enabled,
            skill_md_file,
            ..
        } => (|| {
            let skill_md = match skill_md_file {
                Some(p) => Some(std::fs::read_to_string(&p).map_err(|e| {
                    AgentCliError::new("IO_ERROR", format!("failed reading '{}': {e}", p.display()))
                })?),
                None => None,
            };
            let mut body = serde_json::Map::new();
            if let Some(en) = enabled {
                body.insert("enabled".to_string(), json!(en));
            }
            if let Some(md) = skill_md {
                body.insert("skill_md".to_string(), json!(md));
            }
            client.patch_json(
                &format!("/im-gateway/agent/skills/{}", urlencoding::encode(&name)),
                &Value::Object(body),
            )
        })(),
        AgentSkillsCommands::Delete { name, .. } => client.delete_json(&format!(
            "/im-gateway/agent/skills/{}",
            urlencoding::encode(&name)
        )),
        AgentSkillsCommands::Validate { payload_file, .. } => read_json_file(&payload_file)
            .and_then(|v| client.post_json("/im-gateway/agent/skills/validate", &v)),
        AgentSkillsCommands::Test { name, input, .. } => serde_json::from_str::<Value>(&input)
            .map_err(|e| AgentCliError::usage(format!("invalid --input JSON: {e}")))
            .and_then(|v| {
                let payload = build_agent_skill_test_payload(v);
                client.post_json(
                    &format!(
                        "/im-gateway/agent/skills/{}/test",
                        urlencoding::encode(&name)
                    ),
                    &payload,
                )
            }),
    };
    match res {
        Ok(val) => {
            match format {
                DevtoolsFormat::Text => println!(
                    "{}",
                    serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string())
                ),
                _ => print_json_value(&json!({ "ok": true, "data": val }), format),
            }
            EXIT_OK
        }
        Err(err) => {
            print_cli_error(&err, format);
            err.exit_code
        }
    }
}

fn build_agent_skill_test_payload(input: Value) -> Value {
    if let Some(obj) = input.as_object() {
        if obj.contains_key("inputs") && obj.keys().all(|k| k == "inputs" || k == "timeout_ms") {
            return input;
        }
    }
    json!({ "inputs": input })
}

fn read_json_file(path: &std::path::Path) -> AgentCliResult<Value> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        AgentCliError::new(
            "IO_ERROR",
            format!("failed reading '{}': {e}", path.display()),
        )
    })?;
    serde_json::from_str(&text)
        .map_err(|e| AgentCliError::usage(format!("invalid JSON in '{}': {e}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::agent_cli_http::EXIT_USAGE;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn ops_workers_notify_diagnostics_trust_mobile_and_agent_skills_wiremock() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(async {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/workers"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                    {"key": "im-1", "worker_kind": "im_gateway", "state": "running", "pid": 1234}
                ])))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/workers/modes"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                    {"workerKind": "im_gateway", "executionMode": "isolated", "environmentVariable": "BIFROST_IM_GATEWAY_MODE"}
                ])))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/workers/im_gateway"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
                .mount(&server)
                .await;
            for verb in ["start", "stop", "restart"] {
                Mock::given(method("POST"))
                    .and(path(format!("/_bifrost/api/workers/im_gateway/{verb}")))
                    .respond_with(ResponseTemplate::new(200).set_body_json(json!({"affected": 1})))
                    .mount(&server)
                    .await;
            }
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/worker-jobs"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                    {"job_id": "j1", "worker_kind": "remote_execution", "status": "completed"}
                ])))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/worker-jobs/j1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"job_id": "j1"})))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/worker-jobs/j1/cancel"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"cancelled": true})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/worker-jobs/j1/events"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/worker-jobs/j1/artifacts"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/worker-jobs/j1/artifacts/a1"))
                .respond_with(ResponseTemplate::new(200).set_body_string("artifact-body"))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/notifications"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "total": 1, "unread_count": 1,
                    "items": [{"id": 7, "status": "unread", "notification_type": "tls_trust", "title": "Cert", "message": "Untrusted"}]
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/notifications/unread-count"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"unread_count": 1})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/notifications/client-trust"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"untrusted_count": 0, "items": []})))
                .mount(&server)
                .await;
            Mock::given(method("PUT"))
                .and(path("/_bifrost/api/notifications/status/7"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"success": true})))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/notifications/mark-all-read"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"success": true, "updated": 1})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/diagnostics/process-resolver"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"lookup_requests_total": 5})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/diagnostics/workers"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/trust-probe/sessions"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/trust-probe/sessions"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"session_id": "tp-1"})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/trust-probe/sessions/tp-1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"session_id": "tp-1"})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/mobile-devices"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"android": {"devices": []}})))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/mobile-devices/refresh"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"android": {"devices": []}})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/mobile-devices/install-sessions/is-1"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "is-1"})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/im-gateway/agent/skills"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"skills": []})))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/agent/skills"))
                .respond_with(ResponseTemplate::new(201).set_body_json(json!({"ok": true})))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/agent/skills/validate"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"valid": true})))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/_bifrost/api/im-gateway/agent/skills/demo"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"name": "demo"})))
                .mount(&server)
                .await;
            Mock::given(method("PATCH"))
                .and(path("/_bifrost/api/im-gateway/agent/skills/demo"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"enabled": true})))
                .mount(&server)
                .await;
            Mock::given(method("DELETE"))
                .and(path("/_bifrost/api/im-gateway/agent/skills/demo"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"deleted": true})))
                .mount(&server)
                .await;
            Mock::given(method("POST"))
                .and(path("/_bifrost/api/im-gateway/agent/skills/demo/test"))
                .and(body_json(json!({"inputs": {"query": "hi"}})))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"output": "ok"})))
                .mount(&server)
                .await;
            server
        });

        let client = AdminJsonClient::with_base_url(server.uri(), Duration::from_secs(2));
        for fmt in [DevtoolsFormat::Text, DevtoolsFormat::Json] {
            assert_eq!(
                execute_workers(&client, WorkersCommands::List, fmt),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(&client, WorkersCommands::Modes, fmt),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(
                    &client,
                    WorkersCommands::Status {
                        kind: "im_gateway".into()
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(
                    &client,
                    WorkersCommands::Start {
                        kind: "im_gateway".into()
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(
                    &client,
                    WorkersCommands::Stop {
                        kind: "im_gateway".into()
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(
                    &client,
                    WorkersCommands::Restart {
                        kind: "im_gateway".into()
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(
                    &client,
                    WorkersCommands::Jobs {
                        action: WorkerJobsCommands::List {
                            kind: Some("remote_execution".into()),
                            status: Some("completed".into()),
                            limit: 10
                        }
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(
                    &client,
                    WorkersCommands::Jobs {
                        action: WorkerJobsCommands::Get {
                            job_id: "j1".into()
                        }
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(
                    &client,
                    WorkersCommands::Jobs {
                        action: WorkerJobsCommands::Cancel {
                            job_id: "j1".into()
                        }
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(
                    &client,
                    WorkersCommands::Jobs {
                        action: WorkerJobsCommands::Events {
                            job_id: "j1".into()
                        }
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(
                    &client,
                    WorkersCommands::Jobs {
                        action: WorkerJobsCommands::Artifacts {
                            job_id: "j1".into()
                        }
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_workers(
                    &client,
                    WorkersCommands::Jobs {
                        action: WorkerJobsCommands::Artifact {
                            job_id: "j1".into(),
                            artifact_id: "a1".into(),
                            offset: Some(0),
                            limit: Some(100),
                            tail: None
                        }
                    },
                    fmt
                ),
                EXIT_OK
            );

            assert_eq!(
                execute_notify(
                    &client,
                    NotifyCommands::List {
                        notification_type: Some("tls_trust".into()),
                        status: Some("unread".into()),
                        limit: 10,
                        offset: 0
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_notify(&client, NotifyCommands::Unread, fmt),
                EXIT_OK
            );
            assert_eq!(
                execute_notify(&client, NotifyCommands::ClientTrust, fmt),
                EXIT_OK
            );
            assert_eq!(
                execute_notify(
                    &client,
                    NotifyCommands::Read {
                        id: 7,
                        status: "read".into(),
                        action_taken: Some("checked".into())
                    },
                    fmt
                ),
                EXIT_OK
            );
            assert_eq!(
                execute_notify(
                    &client,
                    NotifyCommands::ReadAll {
                        notification_type: Some("tls_trust".into())
                    },
                    fmt
                ),
                EXIT_OK
            );

            assert_eq!(
                execute_diagnostics(&client, DiagnosticsCommands::All, fmt),
                EXIT_OK
            );
            assert_eq!(
                execute_diagnostics(&client, DiagnosticsCommands::ProcessResolver, fmt),
                EXIT_OK
            );
            assert_eq!(
                execute_diagnostics(&client, DiagnosticsCommands::Workers, fmt),
                EXIT_OK
            );
        }

        assert_eq!(
            execute_ca_trust_probe(&client, CaTrustProbeCommands::List { json: true }),
            EXIT_OK
        );
        assert_eq!(
            execute_ca_trust_probe(
                &client,
                CaTrustProbeCommands::Create {
                    ttl_seconds: Some(300),
                    json: false
                }
            ),
            EXIT_OK
        );
        assert_eq!(
            execute_ca_trust_probe(
                &client,
                CaTrustProbeCommands::Get {
                    session_id: "tp-1".into(),
                    json: true
                }
            ),
            EXIT_OK
        );
        assert_eq!(
            execute_ca_mobile_devices(
                &client,
                CaMobileDevicesCommands::List {
                    refresh: false,
                    json: true
                }
            ),
            EXIT_OK
        );
        assert_eq!(
            execute_ca_mobile_devices(
                &client,
                CaMobileDevicesCommands::List {
                    refresh: true,
                    json: false
                }
            ),
            EXIT_OK
        );
        assert_eq!(
            execute_ca_mobile_devices(
                &client,
                CaMobileDevicesCommands::Session {
                    session_id: "is-1".into(),
                    json: true
                }
            ),
            EXIT_OK
        );

        let tmp = tempfile::tempdir().unwrap();
        let payload_path = tmp.path().join("skill.json");
        let md_path = tmp.path().join("SKILL.md");
        std::fs::write(
            &payload_path,
            r##"{"manifest":{"name":"demo"},"skill_md":"# Demo"}"##,
        )
        .unwrap();
        std::fs::write(&md_path, "# Demo updated").unwrap();

        assert_eq!(
            execute_agent_skills(&client, AgentSkillsCommands::List { json: true }),
            EXIT_OK
        );
        assert_eq!(
            execute_agent_skills(
                &client,
                AgentSkillsCommands::Get {
                    name: "demo".into(),
                    json: false
                }
            ),
            EXIT_OK
        );
        assert_eq!(
            execute_agent_skills(
                &client,
                AgentSkillsCommands::Add {
                    payload_file: payload_path.clone(),
                    json: true
                }
            ),
            EXIT_OK
        );
        assert_eq!(
            execute_agent_skills(
                &client,
                AgentSkillsCommands::Validate {
                    payload_file: payload_path,
                    json: false
                }
            ),
            EXIT_OK
        );
        assert_eq!(
            execute_agent_skills(
                &client,
                AgentSkillsCommands::Update {
                    name: "demo".into(),
                    enabled: Some(true),
                    skill_md_file: Some(md_path),
                    json: true
                }
            ),
            EXIT_OK
        );
        assert_eq!(
            execute_agent_skills(
                &client,
                AgentSkillsCommands::Test {
                    name: "demo".into(),
                    input: r#"{"query":"hi"}"#.into(),
                    json: true
                }
            ),
            EXIT_OK
        );
        assert_eq!(
            execute_agent_skills(
                &client,
                AgentSkillsCommands::Test {
                    name: "demo".into(),
                    input: "{bad".into(),
                    json: true
                }
            ),
            EXIT_USAGE
        );
        assert_eq!(
            execute_agent_skills(
                &client,
                AgentSkillsCommands::Delete {
                    name: "demo".into(),
                    json: true
                }
            ),
            EXIT_OK
        );
    }

    #[test]
    fn build_agent_skill_test_payload_wraps_raw_inputs_and_preserves_envelope() {
        assert_eq!(
            build_agent_skill_test_payload(json!({"city": "Beijing"})),
            json!({"inputs": {"city": "Beijing"}})
        );
        assert_eq!(
            build_agent_skill_test_payload(json!({})),
            json!({"inputs": {}})
        );
        assert_eq!(
            build_agent_skill_test_payload(
                json!({"inputs": {"city": "Beijing"}, "timeout_ms": 5000})
            ),
            json!({"inputs": {"city": "Beijing"}, "timeout_ms": 5000})
        );
        assert_eq!(
            build_agent_skill_test_payload(json!({"inputs": "raw", "other": 1})),
            json!({"inputs": {"inputs": "raw", "other": 1}})
        );
    }
}
