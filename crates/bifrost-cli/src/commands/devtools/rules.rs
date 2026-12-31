use bifrost_core::{parse_rules_tolerant, Protocol, RequestContext, RulesResolver};
use serde_json::{json, Value};

use crate::cli::{DevtoolsFormat, DevtoolsRulesCommands};

use super::client_api::{DevtoolsApiClient, DevtoolsCliError, DevtoolsResult};
use super::format::print_json;

pub fn build_devtools_rule_line(
    pattern: &str,
    mode: Option<&str>,
    allowlist: &[String],
) -> DevtoolsResult<String> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err(DevtoolsCliError::usage("pattern cannot be empty"));
    }
    let mut parts = Vec::new();
    if let Some(m) = mode {
        let lower = m.trim().to_ascii_lowercase();
        if !matches!(lower.as_str(), "read" | "control") {
            return Err(DevtoolsCliError::usage(format!(
                "invalid --mode '{m}', expected read or control"
            )));
        }
        parts.push(format!("mode={lower}"));
    }
    if !allowlist.is_empty() {
        let joined = allowlist
            .iter()
            .map(|item| item.trim())
            .filter(|item| !item.is_empty())
            .collect::<Vec<_>>()
            .join("|");
        if !joined.is_empty() {
            parts.push(format!("evaluate_allowlist=[{joined}]"));
        }
    }
    if parts.is_empty() {
        Ok(format!("{trimmed} devtools://"))
    } else {
        Ok(format!("{trimmed} devtools://{}", parts.join(",")))
    }
}

pub fn upsert_devtools_rule_content(existing: &str, pattern: &str, new_line: &str) -> String {
    let trimmed_pattern = pattern.trim();
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();
    let mut replaced = false;
    for line in &mut lines {
        let mut tokens = line.split_whitespace();
        if let (Some(p), Some(proto)) = (tokens.next(), tokens.next()) {
            if p == trimmed_pattern && proto.starts_with("devtools://") {
                *line = new_line.to_string();
                replaced = true;
                break;
            }
        }
    }
    if !replaced {
        if lines.last().map(|l| l.is_empty()).unwrap_or(false) {
            if let Some(last) = lines.last_mut() {
                *last = new_line.to_string();
            }
        } else {
            lines.push(new_line.to_string());
        }
    }
    let mut out = lines.join("\n");
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

pub fn remove_devtools_rule_content(existing: &str, pattern: &str) -> (String, usize) {
    let trimmed_pattern = pattern.trim();
    let mut removed = 0usize;
    let kept: Vec<&str> = existing
        .lines()
        .filter(|line| {
            let mut tokens = line.split_whitespace();
            let is_match = matches!(
                (tokens.next(), tokens.next()),
                (Some(p), Some(proto)) if p == trimmed_pattern && proto.starts_with("devtools://")
            );
            if is_match {
                removed += 1;
                false
            } else {
                true
            }
        })
        .collect();
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    (out, removed)
}

#[derive(Debug, Clone)]
pub struct DevtoolsRuleSummary {
    pub rule_name: String,
    pub enabled: bool,
    pub lines: Vec<String>,
    pub content: String,
}

pub fn fetch_devtools_rules(
    client: &DevtoolsApiClient,
) -> DevtoolsResult<Vec<DevtoolsRuleSummary>> {
    let list_val = client.get_json("/rules")?;
    let items = list_val
        .as_array()
        .or_else(|| list_val.get("rules").and_then(|v| v.as_array()))
        .cloned()
        .unwrap_or_default();

    let mut out = Vec::new();
    for item in items {
        let Some(name) = item.get("name").and_then(|v| v.as_str()) else {
            continue;
        };
        let enabled = item
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let encoded = urlencoding::encode(name);
        let Ok(detail) = client.try_get_json(&format!("/rules/{encoded}")) else {
            continue;
        };
        let content = detail
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let devtools_lines: Vec<String> = content
            .lines()
            .map(str::trim)
            .filter(|line| {
                !line.is_empty() && !line.starts_with('#') && line.contains("devtools://")
            })
            .map(str::to_string)
            .collect();
        if !devtools_lines.is_empty() {
            out.push(DevtoolsRuleSummary {
                rule_name: name.to_string(),
                enabled,
                lines: devtools_lines,
                content,
            });
        }
    }
    Ok(out)
}

pub fn check_url_matches_devtools(rules: &[DevtoolsRuleSummary], target_url: &str) -> Value {
    let mut parsed_rules = Vec::new();
    let mut enabled_rule_names = Vec::new();
    for item in rules.iter().filter(|r| r.enabled) {
        enabled_rule_names.push(item.rule_name.clone());
        let parsed = parse_rules_tolerant(&item.content);
        parsed_rules.extend(parsed.rules);
    }
    let resolver = RulesResolver::new(parsed_rules);
    let ctx = RequestContext::from_url(target_url);
    let resolved = resolver.resolve(&ctx);
    let matched: Vec<Value> = resolved
        .rules
        .iter()
        .filter(|r| r.rule.protocol == Protocol::DevTools)
        .map(|r| {
            json!({
                "pattern": r.rule.pattern,
                "value": r.rule.value,
                "raw": r.rule.raw,
                "line": r.rule.line,
            })
        })
        .collect();
    let denied = resolved.rules.iter().any(|r| {
        if r.rule.protocol != Protocol::DevTools {
            return false;
        }
        r.rule
            .value
            .split([',', '&'])
            .filter_map(|part| part.split_once('='))
            .any(|(k, v)| {
                let key = k.trim().to_ascii_lowercase();
                let val = v.trim().to_ascii_lowercase();
                (key == "deny" && matches!(val.as_str(), "true" | "1" | "yes" | "on"))
                    || (key == "inject" && val == "off")
            })
    });
    let will_inject = !matched.is_empty() && !denied;
    json!({
        "url": target_url,
        "matched": !matched.is_empty(),
        "denied": denied,
        "will_inject": will_inject,
        "enabled_devtools_rule_files": enabled_rule_names,
        "matched_rules": matched,
    })
}

pub fn handle_rules(
    client: &DevtoolsApiClient,
    action: DevtoolsRulesCommands,
    format: DevtoolsFormat,
) -> DevtoolsResult<()> {
    match action {
        DevtoolsRulesCommands::List => {
            let rules = fetch_devtools_rules(client)?;
            let items: Vec<Value> = rules
                .iter()
                .map(|r| {
                    json!({
                        "name": r.rule_name,
                        "enabled": r.enabled,
                        "lines": r.lines,
                    })
                })
                .collect();
            let payload = json!({
                "ok": true,
                "total": items.len(),
                "enabled_count": rules.iter().filter(|r| r.enabled).count(),
                "rules": items,
            });
            match format {
                DevtoolsFormat::Text => {
                    if rules.is_empty() {
                        println!("No devtools:// rules configured.");
                        println!("hint: run `bifrost devtools rules enable <pattern>` (e.g. `*.example.com`)");
                    } else {
                        for r in &rules {
                            let st = if r.enabled { "enabled" } else { "disabled" };
                            println!("{} [{}]", r.rule_name, st);
                            for line in &r.lines {
                                println!("  {line}");
                            }
                        }
                    }
                }
                _ => print_json(&payload, format),
            }
            Ok(())
        }
        DevtoolsRulesCommands::Check { target_url } => {
            let rules = fetch_devtools_rules(client)?;
            let mut result = check_url_matches_devtools(&rules, &target_url);
            if let Some(obj) = result.as_object_mut() {
                obj.insert("ok".to_string(), json!(true));
            }
            match format {
                DevtoolsFormat::Text => {
                    println!("URL: {}", target_url);
                    println!(
                        "Will inject page_bridge: {}",
                        result["will_inject"].as_bool().unwrap_or(false)
                    );
                    if let Some(arr) = result["matched_rules"].as_array() {
                        if arr.is_empty() {
                            println!("Matched rules: none");
                        } else {
                            println!("Matched rules:");
                            for m in arr {
                                println!(
                                    "  {} -> devtools://{}",
                                    m["pattern"].as_str().unwrap_or("-"),
                                    m["value"].as_str().unwrap_or("")
                                );
                            }
                        }
                    }
                }
                _ => print_json(&result, format),
            }
            Ok(())
        }
        DevtoolsRulesCommands::Enable {
            pattern,
            rule,
            mode,
            allowlist,
        } => {
            let line = build_devtools_rule_line(&pattern, mode.as_deref(), &allowlist)?;
            let encoded = urlencoding::encode(&rule);
            let existing = client.try_get_json(&format!("/rules/{encoded}"));
            let (created, updated_content) = match existing {
                Ok(detail) => {
                    let prev = detail
                        .get("content")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    let next = upsert_devtools_rule_content(prev, &pattern, &line);
                    let _ = client.put_json(
                        &format!("/rules/{encoded}"),
                        &json!({ "content": next, "enabled": true }),
                    )?;
                    (false, next)
                }
                Err((404, _)) => {
                    let next = format!("{line}\n");
                    let _ = client.post_json(
                        "/rules",
                        &json!({ "name": rule, "content": next, "enabled": true }),
                    )?;
                    (true, next)
                }
                Err((status, msg)) => {
                    return Err(DevtoolsCliError::new(
                        "API_ERROR",
                        format!("failed reading rule '{rule}' (HTTP {status}): {msg}"),
                    ));
                }
            };
            let payload = json!({
                "ok": true,
                "rule": rule,
                "created": created,
                "enabled": true,
                "line": line,
                "content": updated_content,
            });
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "{} rule '{}' with: {}",
                        if created { "Created" } else { "Updated" },
                        payload["rule"].as_str().unwrap_or(""),
                        payload["line"].as_str().unwrap_or("")
                    );
                }
                _ => print_json(&payload, format),
            }
            Ok(())
        }
        DevtoolsRulesCommands::Disable { pattern, rule } => {
            let encoded = urlencoding::encode(&rule);
            let detail = client.get_json(&format!("/rules/{encoded}"))?;
            let prev = detail
                .get("content")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let (next, removed) = remove_devtools_rule_content(prev, &pattern);
            let keep_enabled = !next.trim().is_empty()
                && detail
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
            let _ = client.put_json(
                &format!("/rules/{encoded}"),
                &json!({ "content": next, "enabled": keep_enabled }),
            )?;
            let payload = json!({
                "ok": true,
                "rule": rule,
                "pattern": pattern,
                "removed_lines": removed,
                "enabled": keep_enabled,
            });
            match format {
                DevtoolsFormat::Text => {
                    println!(
                        "Removed {} matching devtools:// line(s) for '{}' from rule '{}'",
                        removed, pattern, rule
                    );
                }
                _ => print_json(&payload, format),
            }
            Ok(())
        }
    }
}

pub fn handle_doctor(
    client: &DevtoolsApiClient,
    target_url: Option<&str>,
    format: DevtoolsFormat,
) -> DevtoolsResult<()> {
    let status_val = client.get_json("/devtools/status")?;
    let rules = fetch_devtools_rules(client)?;
    let enabled_devtools_rules = rules.iter().filter(|r| r.enabled).count();
    let tls_val = client.try_get_json("/config/tls").ok();
    let tls_enabled = tls_val
        .as_ref()
        .and_then(|v| v.get("enable_tls_interception").and_then(|b| b.as_bool()));

    let url_check = target_url.map(|u| check_url_matches_devtools(&rules, u));
    let online_pages = status_val["online_pages"].as_u64().unwrap_or(0);
    let candidate_pages = status_val["candidate_pages"].as_u64().unwrap_or(0);

    let mut recommendations = Vec::new();
    if enabled_devtools_rules == 0 {
        recommendations.push(
            "No enabled devtools:// rule found. Run `bifrost devtools rules enable <host-pattern>`."
                .to_string(),
        );
    }
    if let Some(u) = target_url {
        if u.starts_with("https://") && tls_enabled == Some(false) {
            recommendations.push(
                "Target URL is HTTPS but TLS interception is disabled; enable TLS interception so Bifrost can inject page_bridge."
                    .to_string(),
            );
        }
        if let Some(check) = &url_check {
            if !check["will_inject"].as_bool().unwrap_or(false) {
                recommendations.push(format!(
                    "Target URL '{u}' does not currently match an active devtools:// rule."
                ));
            }
        }
    }
    if online_pages == 0 && candidate_pages > 0 {
        recommendations.push(
            "Candidate pages were injected but have not completed bridge WebSocket handshake yet. Check browser console/CSP or refresh the target page."
                .to_string(),
        );
    } else if online_pages == 0 && enabled_devtools_rules > 0 {
        recommendations.push(
            "No online DevTools pages yet. Reload the target page through the Bifrost proxy to trigger page_bridge injection."
                .to_string(),
        );
    }

    let ready = enabled_devtools_rules > 0
        && url_check
            .as_ref()
            .and_then(|c| c["will_inject"].as_bool())
            .unwrap_or(true);

    let payload = json!({
        "ok": true,
        "ready": ready,
        "status": status_val,
        "tls_interception_enabled": tls_enabled,
        "devtools_rules_total": rules.len(),
        "devtools_rules_enabled": enabled_devtools_rules,
        "url_check": url_check,
        "recommendations": recommendations,
    });

    match format {
        DevtoolsFormat::Text => {
            println!("DevTools Doctor");
            println!("  Ready: {}", ready);
            println!(
                "  Online pages: {} (attached: {}, candidates: {}, stale: {})",
                online_pages,
                status_val["attached_pages"].as_u64().unwrap_or(0),
                candidate_pages,
                status_val["stale_pages"].as_u64().unwrap_or(0)
            );
            println!(
                "  devtools:// rule files: {} enabled / {} total",
                enabled_devtools_rules,
                rules.len()
            );
            if let Some(tls) = tls_enabled {
                println!(
                    "  TLS interception: {}",
                    if tls { "enabled" } else { "disabled" }
                );
            }
            if let Some(check) = &payload["url_check"].as_object() {
                println!(
                    "  Target URL check: will_inject={}",
                    check
                        .get("will_inject")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                );
            }
            if let Some(recs) = payload["recommendations"].as_array() {
                if !recs.is_empty() {
                    println!("Recommendations:");
                    for rec in recs {
                        if let Some(s) = rec.as_str() {
                            println!("  - {s}");
                        }
                    }
                }
            }
        }
        _ => print_json(&payload, format),
    }
    Ok(())
}
