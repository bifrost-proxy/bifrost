use std::collections::HashMap;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use bifrost_core::{
    rule_share::{
        append_rule_share_query, new_rule_share_payload, share_payload_name_from_rule,
        verify_rule_share_url,
    },
    RuleSyntaxReport, ValueStore,
};
use bifrost_storage::{
    build_rule_reference_catalog, ConfigManager, RuleFile, RulesStorage, ValuesStorage,
};
use bifrost_sync::{SyncAction, SyncManager};

use crate::cli::RuleCommands;

pub fn handle_rule_command(action: RuleCommands) -> bifrost_core::Result<()> {
    let port = if super::client::is_active() {
        9900
    } else {
        crate::process::read_runtime_port().unwrap_or(9900)
    };
    handle_rule_command_with_port(action, port)
}

pub fn handle_rule_command_with_port(action: RuleCommands, port: u16) -> bifrost_core::Result<()> {
    // Verify must be read-only, including in Client mode: do not initialize storage.
    if let RuleCommands::Verify { share_url, json } = &action {
        return handle_rule_share_verify(share_url, *json);
    }
    match action {
        RuleCommands::Validate {
            content,
            file,
            name,
            json,
        } => {
            let code = super::traffic_frames::handle_rule_validate(
                port,
                content,
                file.as_deref(),
                name,
                json,
            );
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        RuleCommands::Test {
            target_url,
            method,
            json,
        } => {
            let code = super::traffic_frames::handle_rule_test(port, &target_url, &method, json);
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        RuleCommands::ShareEnv { action } => {
            let code = super::traffic_frames::handle_rule_share_env(port, action);
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        other => {
            if super::client::is_active() {
                return handle_client_rule_command(
                    other,
                    &super::config::client::ConfigApiClient::new("127.0.0.1", port),
                    port,
                );
            }
            match other {
                RuleCommands::Sync => handle_rule_sync(),
                RuleCommands::Rename { name, new_name } => {
                    handle_rule_rename(&name, &new_name, port)
                }
                RuleCommands::Reorder { names } => handle_rule_reorder(&names, port),
                RuleCommands::Active { json } => handle_rule_active(port, json),
                rest => handle_rule_local(rest),
            }
        }
    }
}

fn handle_rule_share_verify(share_url: &str, json: bool) -> bifrost_core::Result<()> {
    match verify_rule_share_url(share_url) {
        Ok(parts) => {
            let payload = parts.payload.expect("verify requires a payload");
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "valid": true, "name": payload.name, "content_hash": payload.content_hash,
                        "target_url": parts.clean_url,
                        "message": "Payload, content hash and rule syntax are valid. Target reachability and receiver-local references are not checked."
                    })
                );
            } else {
                println!("Valid rule share link: {}\nContent hash: {}\nTarget: {}\nTarget reachability and receiver-local references are not checked.",
                    payload.name, payload.content_hash, parts.clean_url);
            }
            Ok(())
        }
        Err(error) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"valid": false, "error": error.to_string(),
                    "next_action": "Fix the reported error, regenerate with bifrost rule share, then verify the final URL again."})
                );
            }
            Err(error)
        }
    }
}

fn handle_client_rule_command(
    action: RuleCommands,
    client: &super::config::client::ConfigApiClient,
    port: u16,
) -> bifrost_core::Result<()> {
    match action {
        RuleCommands::List { json } => {
            let rules: Vec<serde_json::Value> = client
                .get("/rules")
                .map_err(bifrost_core::BifrostError::Config)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&rules)?);
                return Ok(());
            }
            if rules.is_empty() {
                println!("No rules found.");
            } else {
                println!("Rules ({}):", rules.len());
                for rule in rules {
                    let name = rule
                        .get("name")
                        .and_then(|value| value.as_str())
                        .unwrap_or("");
                    let enabled = rule
                        .get("enabled")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false);
                    let global = rule
                        .get("is_global_default")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false);
                    if global {
                        println!(
                            "  {} [{}, global, protected]",
                            name,
                            if enabled { "enabled" } else { "disabled" }
                        );
                    } else {
                        println!(
                            "  {} [{}]",
                            name,
                            if enabled { "enabled" } else { "disabled" }
                        );
                    }
                }
            }
            Ok(())
        }
        RuleCommands::Active { json } => handle_rule_active(port, json),
        RuleCommands::Add {
            name,
            content,
            file,
            allow_invalid,
            json,
        } => {
            let content = load_rule_content(content, file)?;
            let response: serde_json::Value = client.post(
                "/rules",
                &serde_json::json!({"name": name, "content": content, "allow_invalid": allow_invalid}),
            ).map_err(bifrost_core::BifrostError::Config)?;
            if json {
                println!("{}", response);
            } else {
                println!("Rule '{}' added successfully.", name);
            }
            Ok(())
        }
        RuleCommands::Update {
            name,
            content,
            file,
            allow_invalid,
            json,
        } => {
            let content = load_rule_content(content, file)?;
            let response: serde_json::Value = client
                .put(
                    &format!("/rules/{}", urlencoding::encode(&name)),
                    &serde_json::json!({"content": content, "allow_invalid": allow_invalid}),
                )
                .map_err(bifrost_core::BifrostError::Config)?;
            if json {
                println!("{}", response);
            } else {
                println!("Rule '{}' updated successfully.", name);
            }
            Ok(())
        }
        RuleCommands::Delete { name } => {
            let _: serde_json::Value = client
                .delete(&format!("/rules/{}", urlencoding::encode(&name)))
                .map_err(bifrost_core::BifrostError::Config)?;
            println!("Rule '{}' deleted successfully.", name);
            Ok(())
        }
        RuleCommands::Enable { name } => {
            let verb = "enable";
            let _: serde_json::Value = client
                .put(
                    &format!("/rules/{}/{}", urlencoding::encode(&name), verb),
                    &serde_json::json!({}),
                )
                .map_err(bifrost_core::BifrostError::Config)?;
            println!("Rule '{}' {}d.", name, verb);
            Ok(())
        }
        RuleCommands::Disable { name } => {
            let _: serde_json::Value = client
                .put(
                    &format!("/rules/{}/disable", urlencoding::encode(&name)),
                    &serde_json::json!({}),
                )
                .map_err(bifrost_core::BifrostError::Config)?;
            println!("Rule '{}' disabled.", name);
            Ok(())
        }
        RuleCommands::Show { name, json } => {
            let rule: serde_json::Value = client
                .get(&format!("/rules/{}", urlencoding::encode(&name)))
                .map_err(bifrost_core::BifrostError::Config)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&rule)?);
                return Ok(());
            }
            println!(
                "Rule: {}",
                rule.get("name")
                    .and_then(|value| value.as_str())
                    .unwrap_or(&name)
            );
            println!(
                "Status: {}",
                if rule
                    .get("enabled")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false)
                {
                    "enabled"
                } else {
                    "disabled"
                }
            );
            println!("Content:");
            println!(
                "{}",
                rule.get("content")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
            );
            Ok(())
        }
        RuleCommands::Rename { name, new_name } => handle_rule_rename(&name, &new_name, port),
        RuleCommands::Reorder { names } => handle_rule_reorder(&names, port),
        RuleCommands::Share {
            name,
            target_url,
            content,
            file,
            exclusive_scope: _,
        } => {
            let content = match (content, file) {
                (Some(content), file) => load_rule_content(Some(content), file)?,
                (None, Some(file)) => load_rule_content(None, Some(file))?,
                (None, None) => {
                    let rule: serde_json::Value = client
                        .get(&format!("/rules/{}", urlencoding::encode(&name)))
                        .map_err(bifrost_core::BifrostError::Config)?;
                    rule.get("content")
                        .and_then(|value| value.as_str())
                        .unwrap_or("")
                        .to_string()
                }
            };
            let payload =
                new_rule_share_payload(share_payload_name_from_rule(&name, None), content)?;
            println!("{}", append_rule_share_query(&target_url, &payload)?);
            Ok(())
        }
        RuleCommands::Verify { share_url, json } => handle_rule_share_verify(&share_url, json),
        RuleCommands::Sync => Err(bifrost_core::BifrostError::Config(
            "rule sync is not supported in Client mode; the command was not executed locally"
                .to_string(),
        )),
        RuleCommands::Validate { .. }
        | RuleCommands::Test { .. }
        | RuleCommands::ShareEnv { .. } => unreachable!(),
    }
}

fn handle_rule_local(action: RuleCommands) -> bifrost_core::Result<()> {
    let storage = RulesStorage::new()?;
    storage.ensure_default_rule()?;

    match action {
        RuleCommands::List { json } => {
            let rules = storage.list_summaries()?;
            if json {
                let items: Vec<serde_json::Value> = rules
                    .iter()
                    .map(|rule| {
                        serde_json::json!({
                            "name": rule.name,
                            "enabled": rule.enabled,
                            "is_global_default": RulesStorage::is_default_rule_name(&rule.name),
                            "rule_count": rule.rule_count,
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&items)?);
                return Ok(());
            }
            if rules.is_empty() {
                println!("No rules found.");
            } else {
                println!("Rules ({}):", rules.len());
                for rule in rules {
                    let status = if rule.enabled { "enabled" } else { "disabled" };
                    if RulesStorage::is_default_rule_name(&rule.name) {
                        println!("  {} [{}, global, protected]", rule.name, status);
                    } else {
                        println!("  {} [{}]", rule.name, status);
                    }
                }
            }
        }
        RuleCommands::Add {
            name,
            content,
            file,
            allow_invalid,
            json,
        } => {
            if RulesStorage::is_default_rule_name(&name) {
                return Err(bifrost_core::BifrostError::Config(
                    "Rule name 'Default' is reserved for the global default rule".to_string(),
                ));
            }
            let rule_content = load_rule_content(content, file)?;
            let syntax = validate_local_rule_syntax(&storage, &name, &rule_content)?;
            if !syntax.valid && !allow_invalid {
                print_rule_syntax_rejection(&name, &syntax, json)?;
                std::process::exit(2);
            }

            let rule = RuleFile::new(&name, rule_content);
            storage.save(&rule)?;
            print_rule_mutation_success(&name, "added", &syntax, json)?;
        }
        RuleCommands::Update {
            name,
            content,
            file,
            allow_invalid,
            json,
        } => {
            let rule_content = load_rule_content(content, file)?;
            let syntax = validate_local_rule_syntax(&storage, &name, &rule_content)?;
            if !syntax.valid && !allow_invalid {
                print_rule_syntax_rejection(&name, &syntax, json)?;
                std::process::exit(2);
            }
            storage.update_content(&name, rule_content)?;
            print_rule_mutation_success(&name, "updated", &syntax, json)?;
        }
        RuleCommands::Delete { name } => {
            storage.delete(&name)?;
            println!("Rule '{}' deleted successfully.", name);
        }
        RuleCommands::Enable { name } => {
            storage.set_enabled(&name, true)?;
            println!("Rule '{}' enabled.", name);
        }
        RuleCommands::Disable { name } => {
            storage.set_enabled(&name, false)?;
            println!("Rule '{}' disabled.", name);
        }
        RuleCommands::Show { name, json } => {
            let rule = storage.load(&name)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "name": rule.name,
                        "enabled": rule.enabled,
                        "is_global_default": RulesStorage::is_default_rule_name(&rule.name),
                        "content": rule.content,
                    }))?
                );
                return Ok(());
            }
            println!("Rule: {}", rule.name);
            println!(
                "Status: {}",
                if rule.enabled { "enabled" } else { "disabled" }
            );
            if RulesStorage::is_default_rule_name(&rule.name) {
                println!("Scope: global default");
                println!("Protection: cannot be disabled, deleted, renamed, or reordered");
            }
            println!("Content:");
            println!("{}", rule.content);
        }
        RuleCommands::Share {
            name,
            target_url,
            content,
            file,
            exclusive_scope: _,
        } => {
            let rule_content = match (content, file) {
                (Some(content), file) => load_rule_content(Some(content), file)?,
                (None, Some(file)) => load_rule_content(None, Some(file))?,
                (None, None) => storage.load(&name)?.content,
            };
            let source_name = storage
                .load(&name)
                .map(|rule| share_payload_name_from_rule(&rule.name, rule.description.as_deref()))
                .unwrap_or_else(|_| share_payload_name_from_rule(&name, None));
            let payload = new_rule_share_payload(source_name, rule_content)?;
            let share_url = append_rule_share_query(&target_url, &payload)?;
            println!("{}", share_url);
        }
        RuleCommands::Verify { .. }
        | RuleCommands::Sync
        | RuleCommands::Rename { .. }
        | RuleCommands::Reorder { .. }
        | RuleCommands::Active { .. }
        | RuleCommands::Validate { .. }
        | RuleCommands::Test { .. }
        | RuleCommands::ShareEnv { .. } => {
            unreachable!()
        }
    }

    Ok(())
}

#[derive(Debug, Serialize)]
struct RuleMutationCliResponse<'a> {
    success: bool,
    message: String,
    saved: bool,
    syntax: &'a RuleSyntaxReport,
}

fn validate_local_rule_syntax(
    storage: &RulesStorage,
    name: &str,
    content: &str,
) -> bifrost_core::Result<RuleSyntaxReport> {
    let global_values = ValuesStorage::new()
        .ok()
        .map(|storage| storage.as_hashmap())
        .unwrap_or_default();
    Ok(validate_local_rule_syntax_with_values(
        storage,
        name,
        content,
        &global_values,
    ))
}

fn validate_local_rule_syntax_with_values(
    storage: &RulesStorage,
    name: &str,
    content: &str,
    global_values: &HashMap<String, String>,
) -> RuleSyntaxReport {
    let rule_files = storage.load_all_with_subdirs().unwrap_or_default();
    let mut reference_catalog = build_rule_reference_catalog(&rule_files);
    reference_catalog.insert(name.to_string(), content.to_string());
    bifrost_core::validate_rule_syntax_report(name, content, &reference_catalog, global_values)
}

fn print_rule_syntax_rejection(
    name: &str,
    syntax: &RuleSyntaxReport,
    json: bool,
) -> bifrost_core::Result<()> {
    let message = format!("Rule '{name}' was not saved because syntax validation failed");
    if json {
        print_rule_mutation_json(false, message, false, syntax)?;
        return Ok(());
    }

    eprintln!("Rule '{name}' was not saved: {}", syntax.guidance.summary);
    for error in &syntax.errors {
        let code = error.code.as_deref().unwrap_or("syntax");
        eprintln!(
            "{code} line {}:{}-{}: {}",
            error.line, error.start_column, error.end_column, error.message
        );
        if let Some(suggestion) = &error.suggestion {
            eprintln!("Suggestion: {suggestion}");
        }
    }
    for action in &syntax.guidance.next_actions {
        eprintln!("Next: {action}");
    }
    Ok(())
}

fn print_rule_mutation_success(
    name: &str,
    action: &str,
    syntax: &RuleSyntaxReport,
    json: bool,
) -> bifrost_core::Result<()> {
    let message = format!("Rule '{name}' {action} successfully.");
    if json {
        print_rule_mutation_json(true, message, true, syntax)?;
    } else {
        println!("{message}");
        for warning in &syntax.warnings {
            let code = warning.code.as_deref().unwrap_or("warning");
            println!("{code} line {}: {}", warning.line, warning.message);
            if let Some(suggestion) = &warning.suggestion {
                println!("Suggestion: {suggestion}");
            }
        }
    }
    Ok(())
}

fn print_rule_mutation_json(
    success: bool,
    message: String,
    saved: bool,
    syntax: &RuleSyntaxReport,
) -> bifrost_core::Result<()> {
    let response = RuleMutationCliResponse {
        success,
        message,
        saved,
        syntax,
    };
    println!("{}", serde_json::to_string_pretty(&response)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_active_summary_deserialization_full() {
        let json = r#"{
            "total": 3,
            "rules": [
                {"name": "dev-proxy", "rule_count": 5, "group_id": null, "group_name": null},
                {"name": "shared-mock", "rule_count": 2, "group_id": "g1", "group_name": "Team A"},
                {"name": "team-headers", "rule_count": 1, "group_id": "g1", "group_name": "Team A"}
            ],
            "variable_conflicts": [
                {
                    "variable_name": "API_HOST",
                    "definitions": [
                        {"rule_name": "dev-proxy", "value_preview": "localhost:3000"},
                        {"rule_name": "shared-mock", "value_preview": "mock.example.com"}
                    ]
                }
            ],
            "merged_content": "example.com 127.0.0.1:3000\napi.example.com proxy://proxy:8080"
        }"#;
        let resp: ActiveSummaryResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.total, 3);
        assert_eq!(resp.rules.len(), 3);
        assert!(resp.rules[0].group_id.is_none());
        assert_eq!(resp.rules[1].group_id.as_deref(), Some("g1"));
        assert_eq!(resp.rules[1].group_name.as_deref(), Some("Team A"));
        assert_eq!(resp.variable_conflicts.len(), 1);
        assert_eq!(resp.variable_conflicts[0].variable_name, "API_HOST");
        assert_eq!(resp.variable_conflicts[0].definitions.len(), 2);
        assert!(resp.merged_content.contains("example.com"));
        assert!(resp.merged_content.contains("proxy://proxy:8080"));
    }

    #[test]
    fn test_active_summary_deserialization_empty() {
        let json = r#"{"total": 0, "rules": [], "variable_conflicts": [], "merged_content": ""}"#;
        let resp: ActiveSummaryResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.total, 0);
        assert!(resp.rules.is_empty());
        assert!(resp.variable_conflicts.is_empty());
        assert!(resp.merged_content.is_empty());
    }

    #[test]
    fn test_active_summary_deserialization_missing_optional_fields() {
        let json = r#"{"total": 1, "rules": [{"name": "test", "rule_count": 3}]}"#;
        let resp: ActiveSummaryResponse = serde_json::from_str(json).unwrap();
        assert_eq!(resp.total, 1);
        assert!(resp.rules[0].group_id.is_none());
        assert!(resp.rules[0].group_name.is_none());
        assert!(resp.variable_conflicts.is_empty());
        assert!(resp.merged_content.is_empty());
    }

    #[test]
    fn validate_local_rule_syntax_reports_valid_rules() {
        let dir = tempfile::tempdir().unwrap();
        let storage = RulesStorage::with_dir(dir.path().join("rules")).unwrap();

        let report = validate_local_rule_syntax_with_values(
            &storage,
            "valid",
            "example.com host://127.0.0.1:3000",
            &HashMap::new(),
        );

        assert!(report.valid);
        assert_eq!(report.rule_count, 1);
        assert!(report.errors.is_empty());
        assert_eq!(report.guidance.summary, "Rule syntax is valid.");
    }

    #[test]
    fn validate_local_rule_syntax_reports_missing_reference() {
        let dir = tempfile::tempdir().unwrap();
        let storage = RulesStorage::with_dir(dir.path().join("rules")).unwrap();

        let report = validate_local_rule_syntax_with_values(
            &storage,
            "entry",
            "@missing-shared",
            &HashMap::new(),
        );

        assert!(!report.valid);
        assert_eq!(report.errors.len(), 1);
        assert_eq!(report.errors[0].code.as_deref(), Some("E020"));
        assert!(!report.guidance.next_actions.is_empty());
    }

    #[test]
    fn validate_local_rule_syntax_rejects_invalid_port() {
        // Exercises the CLI add/update validation path against the host:port
        // validator. A non-numeric / zero / out-of-range port must be rejected
        // so the CLI exits non-zero instead of saving a broken rule.
        let dir = tempfile::tempdir().unwrap();
        let storage = RulesStorage::with_dir(dir.path().join("rules")).unwrap();

        let report = validate_local_rule_syntax_with_values(
            &storage,
            "bad-port",
            "example.com host://example.com:0",
            &HashMap::new(),
        );

        assert!(!report.valid, "port 0 must be rejected by CLI validation");
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.code.as_deref() == Some("E017")),
            "expected E017 port error, got {:?}",
            report.errors
        );
    }

    #[test]
    fn validate_local_rule_syntax_rejects_invalid_status_code() {
        let dir = tempfile::tempdir().unwrap();
        let storage = RulesStorage::with_dir(dir.path().join("rules")).unwrap();

        let report = validate_local_rule_syntax_with_values(
            &storage,
            "bad-status",
            "example.com statusCode://999",
            &HashMap::new(),
        );

        assert!(
            !report.valid,
            "status 999 must be rejected by CLI validation"
        );
        assert!(
            report
                .errors
                .iter()
                .any(|e| e.code.as_deref() == Some("E010")),
            "expected E010 status error, got {:?}",
            report.errors
        );
    }

    #[test]
    fn validate_local_rule_syntax_allows_warning_only_rules() {
        // A warning (unknown HTTP method, E015) must not block the save: the
        // report stays valid while still surfacing the warning for the user.
        let dir = tempfile::tempdir().unwrap();
        let storage = RulesStorage::with_dir(dir.path().join("rules")).unwrap();

        let report = validate_local_rule_syntax_with_values(
            &storage,
            "warn-only",
            "example.com method://FOOBAR",
            &HashMap::new(),
        );

        assert!(report.valid, "warning-only rule should remain savable");
        assert!(
            report
                .warnings
                .iter()
                .any(|w| w.code.as_deref() == Some("E015")),
            "expected E015 method warning, got {:?}",
            report.warnings
        );
    }

    #[test]
    fn rule_mutation_cli_response_serializes_syntax_report() {
        // The JSON feedback emitted by `rule add --json` / `rule update --json`
        // must carry the saved flag and the full syntax report.
        let dir = tempfile::tempdir().unwrap();
        let storage = RulesStorage::with_dir(dir.path().join("rules")).unwrap();
        let syntax = validate_local_rule_syntax_with_values(
            &storage,
            "json-rule",
            "example.com host://127.0.0.1:3000",
            &HashMap::new(),
        );

        let response = RuleMutationCliResponse {
            success: true,
            message: "Rule 'json-rule' added successfully.".to_string(),
            saved: true,
            syntax: &syntax,
        };
        let json = serde_json::to_string(&response).unwrap();
        assert!(json.contains("\"saved\":true"));
        assert!(json.contains("\"success\":true"));
        assert!(json.contains("json-rule"));
    }

    #[test]
    fn validate_local_rule_syntax_expands_existing_references() {
        let dir = tempfile::tempdir().unwrap();
        let storage = RulesStorage::with_dir(dir.path().join("rules")).unwrap();
        storage
            .save(&RuleFile::new(
                "shared",
                "api.example.com reqHeaders://X-Shared=ok",
            ))
            .unwrap();

        let report = validate_local_rule_syntax_with_values(
            &storage,
            "entry",
            "@shared\nexample.com host://127.0.0.1:3000",
            &HashMap::new(),
        );

        assert!(report.valid);
        assert_eq!(report.rule_count, 2);
    }

    #[test]
    fn format_active_summary_lines_groups_rules_and_variables() {
        let resp = ActiveSummaryResponse {
            total: 3,
            rules: vec![
                ActiveRuleItem {
                    name: "own".to_string(),
                    rule_count: 1,
                    group_id: None,
                    group_name: None,
                },
                ActiveRuleItem {
                    name: "team-a".to_string(),
                    rule_count: 2,
                    group_id: Some("g1".to_string()),
                    group_name: Some("Team A".to_string()),
                },
            ],
            variable_conflicts: vec![VariableConflict {
                variable_name: "API_HOST".to_string(),
                definitions: vec![VariableDefinition {
                    rule_name: "own".to_string(),
                    value_preview: "localhost".to_string(),
                }],
            }],
            merged_content: "example.com host://127.0.0.1:3000".to_string(),
        };

        let lines = format_active_summary_lines(&resp);
        assert!(lines.iter().any(|l| l.contains("My Rules")));
        assert!(lines.iter().any(|l| l.contains("Group: Team A (g1)")));
        assert!(lines.iter().any(|l| l.contains("Variable Conflicts (1)")));
        assert!(lines.iter().any(|l| l.contains("example.com")));
    }

    #[test]
    fn format_active_summary_lines_handles_empty_summary() {
        let resp = ActiveSummaryResponse {
            total: 0,
            rules: Vec::new(),
            variable_conflicts: Vec::new(),
            merged_content: String::new(),
        };
        let lines = format_active_summary_lines(&resp);
        assert!(lines.iter().any(|l| l.contains("No active rules.")));
    }
}

fn load_rule_content(
    content: Option<String>,
    file: Option<std::path::PathBuf>,
) -> bifrost_core::Result<String> {
    if let Some(c) = content {
        Ok(c)
    } else if let Some(path) = file {
        Ok(std::fs::read_to_string(&path)?)
    } else {
        Err(bifrost_core::BifrostError::Config(
            "Either --content or --file must be provided".to_string(),
        ))
    }
}

fn handle_rule_sync() -> bifrost_core::Result<()> {
    println!("🔄 Starting rules sync...");

    let data_dir = bifrost_storage::data_dir();
    let config_manager = Arc::new(ConfigManager::new(data_dir)?);
    let config = futures::executor::block_on(config_manager.config());

    println!("   Remote: {}", config.sync.remote_base_url);
    println!("   Enabled: {}", config.sync.enabled);

    let sync_manager = SyncManager::new(config_manager, 0)?;

    let rt = tokio::runtime::Runtime::new().map_err(|e| {
        bifrost_core::BifrostError::Config(format!("failed to create tokio runtime: {e}"))
    })?;

    let result = rt.block_on(sync_manager.sync_once())?;

    if result.success {
        println!("✅ {}", result.message);
        if let Some(user) = &result.user {
            println!("   User: {} ({})", user.nickname, user.user_id);
        }
        println!("   Local rules: {}", result.local_rules);
        println!("   Remote rules: {}", result.remote_rules);
        if let Some(action) = &result.action {
            let action_str = match action {
                SyncAction::LocalPushed => "Local → Remote (pushed local changes)",
                SyncAction::RemotePulled => "Remote → Local (pulled remote changes)",
                SyncAction::Bidirectional => "Bidirectional (both pushed and pulled)",
                SyncAction::NoChange => "No changes needed",
            };
            println!("   Action: {}", action_str);
        }
    } else {
        println!("❌ {}", result.message);
        if let Some(user) = &result.user {
            println!("   User: {} ({})", user.nickname, user.user_id);
        }
    }

    Ok(())
}

fn handle_rule_rename(name: &str, new_name: &str, port: u16) -> bifrost_core::Result<()> {
    let client = super::config::client::ConfigApiClient::new("127.0.0.1", port);

    client
        .rename_rule(name, new_name)
        .map_err(bifrost_core::BifrostError::Config)?;

    println!("Rule '{}' renamed to '{}'.", name, new_name);
    Ok(())
}

fn handle_rule_reorder(names: &[String], port: u16) -> bifrost_core::Result<()> {
    let client = super::config::client::ConfigApiClient::new("127.0.0.1", port);

    client
        .reorder_rules(names)
        .map_err(bifrost_core::BifrostError::Config)?;

    println!("Rules reordered successfully:");
    for (i, name) in names.iter().enumerate() {
        println!("  {}. {}", i + 1, name);
    }
    Ok(())
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ActiveRuleItem {
    pub(crate) name: String,
    pub(crate) rule_count: usize,
    pub(crate) group_id: Option<String>,
    pub(crate) group_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct VariableDefinition {
    pub(crate) rule_name: String,
    pub(crate) value_preview: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct VariableConflict {
    pub(crate) variable_name: String,
    pub(crate) definitions: Vec<VariableDefinition>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct ActiveSummaryResponse {
    pub(crate) total: usize,
    pub(crate) rules: Vec<ActiveRuleItem>,
    #[serde(default)]
    pub(crate) variable_conflicts: Vec<VariableConflict>,
    #[serde(default)]
    pub(crate) merged_content: String,
}

pub(crate) fn fetch_active_summary_from_api(
    port: u16,
) -> bifrost_core::Result<ActiveSummaryResponse> {
    let url = super::client::api_url(port, "/rules/active-summary");
    let agent = bifrost_core::direct_ureq_agent_builder()
        .redirects(0)
        .timeout(std::time::Duration::from_secs(3))
        .build();
    let response = super::client::authenticated_request(&agent, "GET", &url).call();

    let resp: ActiveSummaryResponse = match response {
        Ok(r) => r.into_json::<ActiveSummaryResponse>().map_err(|e| {
            bifrost_core::BifrostError::Config(format!("Failed to parse response: {e}"))
        })?,
        Err(e) => {
            return Err(bifrost_core::BifrostError::Config(format!(
                "Failed to connect to server on port {port}: {e}\nIs bifrost running? Try 'bifrost status' to check."
            )));
        }
    };

    Ok(resp)
}

pub(crate) fn format_active_summary_lines(resp: &ActiveSummaryResponse) -> Vec<String> {
    let mut lines = vec![
        "Active Rules Summary".to_string(),
        "====================".to_string(),
        String::new(),
    ];

    if resp.total == 0 {
        lines.push("No active rules.".to_string());
        return lines;
    }

    lines.push(format!("Total active: {} rule file(s)", resp.total));
    lines.push(String::new());

    let own_rules: Vec<_> = resp.rules.iter().filter(|r| r.group_id.is_none()).collect();
    let mut group_map: std::collections::BTreeMap<String, (String, Vec<&ActiveRuleItem>)> =
        std::collections::BTreeMap::new();
    for r in resp.rules.iter().filter(|r| r.group_id.is_some()) {
        let gid = r.group_id.as_deref().unwrap_or_default();
        let entry = group_map.entry(gid.to_string()).or_insert_with(|| {
            let display = r.group_name.as_deref().unwrap_or(gid);
            (display.to_string(), Vec::new())
        });
        entry.1.push(r);
    }

    if !own_rules.is_empty() {
        lines.push(format!("My Rules ({}):", own_rules.len()));
        for rule in &own_rules {
            lines.push(format!("  ⚡ {} ({} rules)", rule.name, rule.rule_count));
        }
        lines.push(String::new());
    }

    for (gid, (group_name, rules)) in &group_map {
        let label = if group_name != gid {
            format!("{group_name} ({gid})")
        } else {
            gid.clone()
        };
        lines.push(format!("Group: {} ({} file(s)):", label, rules.len()));
        for rule in rules {
            lines.push(format!("  ⚡ {} ({} rules)", rule.name, rule.rule_count));
        }
        lines.push(String::new());
    }

    if !resp.variable_conflicts.is_empty() {
        lines.push(format!(
            "⚠  Variable Conflicts ({}):",
            resp.variable_conflicts.len()
        ));
        for conflict in &resp.variable_conflicts {
            lines.push(format!("  {{{}}}", conflict.variable_name));
            for def in &conflict.definitions {
                lines.push(format!("    - {}: {}", def.rule_name, def.value_preview));
            }
        }
        lines.push(String::new());
    }

    lines.push("Merged Rules (in parsing order)".to_string());
    lines.push("-------------------------------".to_string());
    let content = resp.merged_content.trim();
    if content.is_empty() {
        lines.push("(empty)".to_string());
    } else {
        lines.push(content.to_string());
    }
    lines.push(String::new());

    lines
}

fn handle_rule_active(port: u16, json: bool) -> bifrost_core::Result<()> {
    let resp = fetch_active_summary_from_api(port)?;

    if json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
        return Ok(());
    }

    for line in format_active_summary_lines(&resp) {
        println!("{}", line);
    }

    Ok(())
}

#[cfg(test)]
mod share_verify_tests {
    use super::*;

    #[test]
    fn verify_command_reports_success_and_failure_in_both_formats() {
        let payload = new_rule_share_payload("verify-test", "example.test status://200").unwrap();
        let url = append_rule_share_query("https://example.com/path", &payload).unwrap();
        for json in [true, false] {
            handle_rule_command(RuleCommands::Verify {
                share_url: url.clone(),
                json,
            })
            .unwrap();
            assert!(
                handle_rule_share_verify("https://example.com/?__bifrost_rule=!", json).is_err()
            );
        }
    }
}
