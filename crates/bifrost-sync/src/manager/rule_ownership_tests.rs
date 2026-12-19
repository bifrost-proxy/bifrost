use super::tests::{re, sync_manager_for_remote, test_user};
use super::*;
use tempfile::TempDir;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn mock_rule_list(server: &MockServer, envs: &[RemoteEnv]) {
    Mock::given(method("GET"))
        .and(path("/v4/env"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 0, "message": "ok", "data": { "list": envs }
        })))
        .mount(server)
        .await;
}

async fn mock_rule_create(server: &MockServer, env: &RemoteEnv) {
    Mock::given(method("POST"))
        .and(path("/v4/env"))
        .and(body_partial_json(
            serde_json::json!({"name": env.name, "rule": env.rule}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 0, "message": "ok", "data": env
        })))
        .expect(1)
        .mount(server)
        .await;
}

async fn record_aged_deletion(manager: &SyncManager, rule: &RuleFile, age: ChronoDuration) {
    manager.record_deleted_rule(rule).await.unwrap();
    let mut state = manager.state.lock();
    let intent = state.deleted_rules.get_mut(&rule.sync.rule_id).unwrap();
    intent.deleted_at = (Utc::now() - age).to_rfc3339();
}

async fn sync_test_rules(manager: &SyncManager) -> Result<()> {
    let config = manager.config_manager.config().await.sync.clone();
    let client = SyncHttpClient::new(&config).unwrap();
    manager
        .sync_rules(&client, &config, "token", &test_user("user-1"))
        .await
}

fn local_owner(remote: &RemoteEnv) -> RuleFile {
    let mut rule = RuleFile::new(&remote.name, &remote.rule);
    rule.mark_synced(
        &remote.id,
        &remote.user_id,
        &remote.create_time,
        &remote.update_time,
    );
    rule
}

fn set_manual_sync_tokens(manager: &SyncManager, alternate: &MockServer) {
    let mut state = manager.state.lock();
    state.token = Some("primary-token".into());
    state.provider_sessions.insert(
        "bytedance_internal".into(),
        SyncProviderSession {
            token: "alternate-token".into(),
            remote_base_url: alternate.uri(),
            user: None,
        },
    );
}

async fn mock_logged_in_account(server: &MockServer, user: &str) {
    Mock::given(method("GET"))
        .and(path("/v4/sso/check"))
        .respond_with(ResponseTemplate::new(200))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v4/sso/info"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 0, "message": "ok", "data": test_user(user)
        })))
        .mount(server)
        .await;
}

#[tokio::test]
async fn manual_sync_stops_provider_fallback_on_binding_conflict() {
    let primary = MockServer::start().await;
    let alternate = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&primary.uri()).await;
    set_manual_sync_tokens(&manager, &alternate);
    mock_logged_in_account(&primary, "user-1").await;
    let other = re("other-id", "other", "# Other", "2026-01-01T00:00:00Z");
    mock_rule_list(&primary, std::slice::from_ref(&other)).await;
    let storage = cm.rules_storage().await;
    storage.save(&RuleFile::new("draft", "# New rule")).unwrap();

    let wrong_name = ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "code": 0, "message": "ok", "data": other
    }));
    let rejected_create = ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "code": 1, "message": "name already exists", "data": null
    }));
    for (response, expected_conflict) in [
        (wrong_name, Some("draft")),
        (rejected_create, Some("name already exists")),
        (
            ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "code": -10002, "message": "Validation not on name failed", "data": null
            })),
            Some("Validation not on name failed"),
        ),
        (ResponseTemplate::new(404), None),
        (
            ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "code": 404, "message": "not found"
            })),
            None,
        ),
        (ResponseTemplate::new(409), Some("draft")),
        (ResponseTemplate::new(422), None),
        (ResponseTemplate::new(503), None),
    ] {
        let _create = Mock::given(method("POST"))
            .and(path("/v4/env"))
            .respond_with(response)
            .expect(1)
            .mount_as_scoped(&primary)
            .await;
        let result = manager.sync_once().await.unwrap();
        assert!(!result.success);
        let attempts = alternate.received_requests().await.unwrap();
        if let Some(message) = expected_conflict {
            assert!(attempts.is_empty(), "fell back after {message}");
            assert!(result.message.contains(message), "{}", result.message);
            assert_eq!(result.user.unwrap().user_id, "user-1");
            assert_eq!(storage.load("other").unwrap().content, "# Other");
        } else {
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].url.path(), "/v4/sso/check");
        }
        let draft = storage.load("draft").unwrap();
        assert!(draft.sync.remote_id.is_none());
        assert_eq!(draft.content, "# New rule");
        alternate.reset().await;
    }
}

#[tokio::test]
async fn manual_sync_preserves_rename_rejections_from_the_bound_account() {
    let primary = MockServer::start().await;
    let alternate = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&primary.uri()).await;
    set_manual_sync_tokens(&manager, &alternate);
    mock_logged_in_account(&primary, "user-1").await;
    mock_logged_in_account(&alternate, "other").await;
    let remote = re("R", "draft", "# A", "2026-01-01T00:00:00Z");
    mock_rule_list(&primary, std::slice::from_ref(&remote)).await;
    mock_rule_list(&alternate, &[]).await;
    let storage = cm.rules_storage().await;
    for (name, status, code, expect_fallback) in [
        ("renamed", 200, Some(1), false),
        ("renamed", 404, Some(-10002), false),
        ("renamed", 400, None, false),
        ("renamed", 409, Some(-1), false),
        ("renamed", 422, None, false),
        ("renamed", 404, None, true),
        ("renamed", 503, Some(1), true),
        ("draft", 200, Some(1), true),
        ("draft", 404, Some(-10002), true),
    ] {
        let mut local = local_owner(&remote);
        local.content = "# Edited".into();
        local.touch_local_change();
        storage.save(&local).unwrap();
        if name != "draft" {
            storage.rename("draft", name).unwrap();
        }
        let mut response = ResponseTemplate::new(status);
        if let Some(code) = code {
            response = response.set_body_json(serde_json::json!({
                "code": code, "message": "rule name rejected", "data": null
            }));
        }
        let _patch = Mock::given(method("PATCH"))
            .and(path("/v4/env/R"))
            .and(body_partial_json(serde_json::json!({"name": name})))
            .respond_with(response)
            .expect(1)
            .mount_as_scoped(&primary)
            .await;
        let prior_attempts = alternate.received_requests().await.unwrap().len();
        let result = manager.sync_once().await.unwrap();
        assert_eq!(
            result.success, expect_fallback,
            "{name} {status}: {result:?}"
        );
        let attempts = alternate.received_requests().await.unwrap().len();
        assert_eq!(attempts > prior_attempts, expect_fallback);
        let user = if expect_fallback { "other" } else { "user-1" };
        assert_eq!(result.user.unwrap().user_id, user);
        let saved = storage.load(name).unwrap();
        assert_eq!(saved.sync.status, RuleSyncStatus::Modified);
        assert_eq!(saved.sync.remote_id.as_deref(), Some("R"));
        assert_eq!(saved.content, "# Edited");
        storage.delete(name).unwrap();
    }
}

#[test]
fn push_acknowledgement_follows_the_local_id_after_rename() {
    let temp = TempDir::new().unwrap();
    let storage = RulesStorage::with_dir(temp.path().to_owned()).unwrap();
    let sent = RuleFile::new("draft", "# Sent");
    storage.save(&sent).unwrap();
    let remote = re("env-a", "draft", "# Sent", "2026-01-01T00:00:00Z");

    storage.rename("draft", "rule-a").unwrap();
    let mut edited = storage.load("rule-a").unwrap();
    edited.content = "# Edited during upload".into();
    storage.save(&edited).unwrap();
    let replacement = RuleFile::new("draft", "# New rule");
    storage.save(&replacement).unwrap();

    assert!(save_server_binding(&storage, &sent, &remote).unwrap());
    let saved = storage.load("rule-a").unwrap();
    assert_eq!(saved.sync.rule_id, sent.sync.rule_id);
    assert_eq!(saved.sync.remote_id.as_deref(), Some("env-a"));
    assert_eq!(saved.sync.status, RuleSyncStatus::Modified);
    assert_eq!(
        saved.sync.last_synced_content_hash,
        Some(content_hash("# Sent"))
    );
    assert_eq!(saved.content, edited.content);
    let untouched = storage.load("draft").unwrap();
    assert_eq!(untouched.sync.rule_id, replacement.sync.rule_id);
    assert!(untouched.sync.remote_id.is_none());
    assert_eq!(untouched.content, replacement.content);

    // An obsolete response may neither rebind nor resurrect a rule.
    assert!(!save_server_binding(&storage, &sent, &remote).unwrap());
    storage.delete("rule-a").unwrap();
    assert!(!save_server_binding(&storage, &sent, &remote).unwrap());
    assert!(!storage.exists("rule-a"));
}

#[tokio::test]
async fn sync_rules_split_a_duplicate_binding_preserving_local_ids_and_bodies() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let remote = re("env-a", "rule-a", "# A", "2026-01-01T00:00:00Z");
    let owner = local_owner(&remote);
    storage.save(&owner).unwrap();
    let mut split = local_owner(&remote);
    split.name = "rule-b".into();
    split.content = "# B".into();
    split.touch_local_change();
    storage.save(&split).unwrap();
    mock_rule_list(&server, std::slice::from_ref(&remote)).await;
    assert!(sync_test_rules(&manager).await.is_err());

    // Equivalent to retaining only rule_id and status = "local_only" in
    // the chosen file's [meta.sync] section.
    split.sync = bifrost_storage::RuleSyncMetadata {
        rule_id: split.sync.rule_id,
        ..Default::default()
    };
    storage.save(&split).unwrap();
    let created = re("env-b", "rule-b", "# B", &remote.update_time);
    Mock::given(method("POST"))
        .and(path("/v4/env"))
        .and(body_partial_json(
            serde_json::json!({"name": "rule-b", "rule": "# B"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 0, "message": "ok", "data": created
        })))
        .expect(1)
        .mount(&server)
        .await;
    sync_test_rules(&manager).await.unwrap();
    for (expected, id) in [(owner, "env-a"), (split, "env-b")] {
        let saved = storage.load(&expected.name).unwrap();
        assert_eq!(saved.sync.rule_id, expected.sync.rule_id);
        assert_eq!(saved.sync.remote_id.as_deref(), Some(id));
        assert_eq!(saved.sync.status, RuleSyncStatus::Synced);
        assert_eq!(saved.content, expected.content);
    }
}

#[tokio::test]
async fn sync_rules_rename_then_reuse_old_name_in_either_order() {
    for owner_order in [0, 2] {
        let server = MockServer::start().await;
        let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
        let storage = cm.rules_storage().await;
        let mut remote = re("env-a", "draft", "# Original", "2026-01-01T00:00:00Z");
        let owner = local_owner(&remote).with_sort_order(owner_order);
        storage.save(&owner).unwrap();
        storage.rename("draft", "rule-a").unwrap();
        let new_rule = RuleFile::new("draft", "# New rule").with_sort_order(1);
        storage.save(&new_rule).unwrap();

        // The server ignores the first rename, then acknowledges the retry.
        for accepts_rename in [false, true] {
            mock_rule_list(&server, std::slice::from_ref(&remote)).await;
            let mut response = remote.clone();
            if accepts_rename {
                response.name = "rule-a".into();
            }
            Mock::given(method("PATCH"))
                .and(path("/v4/env/env-a"))
                .and(body_partial_json(serde_json::json!({
                    "id": "env-a", "name": "rule-a", "rule": "# Original"
                })))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "code": 0, "message": "ok", "data": response
                })))
                .expect(1)
                .mount(&server)
                .await;

            let error = sync_test_rules(&manager).await.unwrap_err().to_string();
            assert!(error.contains("draft"), "{error}");
            let saved = storage.load("rule-a").unwrap();
            assert_eq!(saved.sync.rule_id, owner.sync.rule_id);
            assert_eq!(saved.sync.remote_id.as_deref(), Some("env-a"));
            assert_eq!(saved.content, "# Original");
            let expected_status = if accepts_rename {
                RuleSyncStatus::Synced
            } else {
                RuleSyncStatus::Modified
            };
            assert_eq!(saved.sync.status, expected_status);
            let pending = storage.load("draft").unwrap();
            assert_eq!(pending.sync.status, RuleSyncStatus::LocalOnly);
            assert!(pending.sync.remote_id.is_none());
            assert_eq!(pending.content, "# New rule");
            // One list and one PATCH from the owner. B never wrote to A.
            assert_eq!(server.received_requests().await.unwrap().len(), 2);
            server.verify().await;
            server.reset().await;
            remote = response;
        }

        mock_rule_list(&server, std::slice::from_ref(&remote)).await;
        let new_remote = re("env-b", "draft", "# New rule", "2026-01-01T00:00:00Z");
        Mock::given(method("POST"))
            .and(path("/v4/env"))
            .and(body_partial_json(
                serde_json::json!({"name": "draft", "rule": "# New rule"}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "code": 0, "message": "ok", "data": new_remote
            })))
            .expect(1)
            .mount(&server)
            .await;
        sync_test_rules(&manager).await.unwrap();
        let saved = storage.load("draft").unwrap();
        assert_eq!(saved.sync.rule_id, new_rule.sync.rule_id);
        assert_eq!(saved.sync.remote_id.as_deref(), Some("env-b"));
        assert_eq!(storage.load("rule-a").unwrap().content, "# Original");
    }
}

#[tokio::test]
async fn manual_sync_pulls_a_remote_rename_before_importing_the_reused_name() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    manager.state.lock().token = Some("token".into());
    let storage = cm.rules_storage().await;
    let old = re("env-a", "draft", "# Original", "2026-01-01T00:00:00Z");
    let owner = local_owner(&old).with_enabled(false).with_sort_order(7);
    storage.save(&owner).unwrap();
    let renamed = RemoteEnv {
        name: "renamed".into(),
        ..old
    };
    // Older clients could mark a local-only rename as synced with these same timestamps.
    mock_rule_list(&server, std::slice::from_ref(&renamed)).await;
    sync_test_rules(&manager).await.unwrap();
    assert_eq!(
        storage.load("draft").unwrap().sync.rule_id,
        owner.sync.rule_id
    );
    assert!(!storage.exists("renamed"));
    server.reset().await;

    // The other device's new rule now independently claims the old name.
    mock_logged_in_account(&server, "user-1").await;
    let second = re("env-b", "draft", "# New rule", &renamed.update_time);
    mock_rule_list(&server, &[second, renamed.clone()]).await;

    let result = manager.sync_once().await.unwrap();
    assert!(result.success, "{}", result.message);
    let mut saved = storage.load("renamed").unwrap();
    assert_eq!(saved.sync.rule_id, owner.sync.rule_id);
    assert_eq!(saved.sync.remote_id.as_deref(), Some("env-a"));
    assert_eq!(saved.sync.status, RuleSyncStatus::Synced);
    assert_eq!(saved.content, owner.content);
    assert!(!saved.enabled);
    assert_eq!(saved.sort_order, 7);
    let new = storage.load("draft").unwrap();
    assert_ne!(new.sync.rule_id, owner.sync.rule_id);
    assert_eq!(new.sync.remote_id.as_deref(), Some("env-b"));
    assert_eq!(new.content, "# New rule");

    saved.content = "# Edited".into();
    saved.touch_local_change();
    storage.save(&saved).unwrap();
    let updated = RemoteEnv {
        rule: saved.content.clone(),
        ..renamed
    };
    Mock::given(method("PATCH"))
        .and(path("/v4/env/env-a"))
        .and(body_partial_json(
            serde_json::json!({"name": "renamed", "rule": "# Edited"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 0, "message": "ok", "data": updated
        })))
        .expect(1)
        .mount(&server)
        .await;
    let result = manager.sync_once().await.unwrap();
    assert!(result.success, "{}", result.message);
    assert_eq!(
        storage.load("draft").unwrap().sync.rule_id,
        new.sync.rule_id
    );
}

#[tokio::test]
async fn sync_rules_retries_a_remote_rename_after_its_local_target_is_freed() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let old = re("env-a", "draft", "# Original", "2026-01-01T00:00:00Z");
    let owner = local_owner(&old);
    storage.save(&owner).unwrap();
    let occupied = local_owner(&RemoteEnv {
        id: "other-id".into(),
        user_id: "other-user".into(),
        name: "renamed".into(),
        rule: "# Keep".into(),
        ..old.clone()
    });
    storage.save(&occupied).unwrap();
    let renamed = RemoteEnv {
        name: "renamed".into(),
        rule: "# Updated".into(),
        update_time: "2026-01-02T00:00:00Z".into(),
        ..old
    };
    mock_rule_list(&server, &[renamed]).await;

    let error = sync_test_rules(&manager).await.unwrap_err();
    assert!(matches!(error, BifrostError::Rule(_)), "{error}");
    assert!(error.to_string().contains("renamed"), "{error}");
    for expected in [&owner, &occupied] {
        let saved = storage.load(&expected.name).unwrap();
        assert_eq!(saved.sync.rule_id, expected.sync.rule_id);
        assert_eq!(saved.sync.remote_id, expected.sync.remote_id);
        assert_eq!(saved.content, expected.content);
    }
    storage.rename("renamed", "keep").unwrap();
    sync_test_rules(&manager).await.unwrap();
    assert!(!storage.exists("draft"));
    let saved = storage.load("renamed").unwrap();
    assert_eq!(saved.sync.rule_id, owner.sync.rule_id);
    assert_eq!(saved.content, "# Updated");
    assert_eq!(
        storage.load("keep").unwrap().sync.rule_id,
        occupied.sync.rule_id
    );
}

#[tokio::test]
async fn queued_pull_cannot_write_to_a_reused_local_name() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let first = re("first-id", "first", "# First", "2026-01-01T00:00:00Z");
    let mut push = local_owner(&first);
    push.touch_local_change();
    storage.save(&push).unwrap();
    let mut remote = re("owner-id", "draft", "# Original", &first.update_time);
    let owner = local_owner(&remote).with_sort_order(1);
    storage.save(&owner).unwrap();
    remote.rule = "# Remote edit".into();
    mock_rule_list(&server, &[first.clone(), remote]).await;

    let replacement = RuleFile::new("draft", "# New rule");
    let expected_id = replacement.sync.rule_id.clone();
    let edits = storage.clone();
    Mock::given(method("PATCH"))
        .and(path("/v4/env/first-id"))
        .respond_with(move |_: &wiremock::Request| {
            // The manager has already planned to pull owner-id into "draft".
            edits.rename("draft", "renamed").unwrap();
            edits.save(&replacement).unwrap();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "code": 0, "message": "ok", "data": first
            }))
        })
        .expect(1)
        .mount(&server)
        .await;
    sync_test_rules(&manager).await.unwrap();
    let saved = storage.load("draft").unwrap();
    assert_eq!(saved.sync.rule_id, expected_id);
    assert!(saved.sync.remote_id.is_none());
    assert_eq!(saved.content, "# New rule");
    let renamed = storage.load("renamed").unwrap();
    assert_eq!(renamed.sync.remote_id.as_deref(), Some("owner-id"));
    assert_eq!(renamed.content, "# Original");
}

#[tokio::test]
async fn sync_rules_idempotent_create_keeps_a_different_local_body_unbound() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let local = RuleFile::new("draft", "# My rule");
    storage.save(&local).unwrap();
    mock_rule_list(&server, &[]).await;

    // Another device created this name between the list and the POST.
    let existing = re("other-id", "draft", "# Other rule", "2026-01-01T00:00:00Z");
    Mock::given(method("POST"))
        .and(path("/v4/env"))
        .and(body_partial_json(
            serde_json::json!({"name": "draft", "rule": "# My rule"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 0, "message": "ok", "data": existing
        })))
        .expect(1)
        .mount(&server)
        .await;
    let error = sync_test_rules(&manager).await.unwrap_err();
    assert!(matches!(error, BifrostError::Rule(_)), "{error}");
    let saved = storage.load("draft").unwrap();
    assert_eq!(saved.sync.rule_id, local.sync.rule_id);
    assert_eq!(saved.sync.status, RuleSyncStatus::LocalOnly);
    assert!(saved.sync.remote_id.is_none());
    assert_eq!(saved.content, local.content);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn sync_rules_rejects_create_returning_an_owned_id() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let remote = re("env-a", "rule-a", "# Original", "2026-01-01T00:00:00Z");
    storage.save(&local_owner(&remote)).unwrap();
    storage.save(&RuleFile::new("draft", "# New rule")).unwrap();
    mock_rule_list(&server, std::slice::from_ref(&remote)).await;
    let unexpected = RemoteEnv {
        name: "draft".into(),
        rule: "# New rule".into(),
        ..remote
    };
    Mock::given(method("POST"))
        .and(path("/v4/env"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 0, "message": "ok", "data": unexpected
        })))
        .expect(1)
        .mount(&server)
        .await;

    let error = sync_test_rules(&manager).await.unwrap_err().to_string();
    assert!(error.contains("draft"), "{error}");
    let saved = storage.load("draft").unwrap();
    assert_eq!(saved.sync.status, RuleSyncStatus::LocalOnly);
    assert!(saved.sync.remote_id.is_none());
    assert_eq!(saved.content, "# New rule");
    let owner = storage.load("rule-a").unwrap();
    assert_eq!(owner.sync.remote_id.as_deref(), Some("env-a"));
    assert_eq!(owner.content, "# Original");
}

#[tokio::test]
async fn sync_rules_claims_each_created_id_before_the_next_create() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    mock_rule_list(&server, &[]).await;
    for name in ["first", "second"] {
        storage.save(&RuleFile::new(name, "# New rule")).unwrap();
        let remote = re("same-id", name, "# New rule", "2026-01-01T00:00:00Z");
        Mock::given(method("POST"))
            .and(path("/v4/env"))
            .and(body_partial_json(serde_json::json!({"name": name})))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "code": 0, "message": "ok", "data": remote
            })))
            .expect(1)
            .mount(&server)
            .await;
    }
    let error = sync_test_rules(&manager).await.unwrap_err().to_string();
    assert!(error.contains("second"), "{error}");
    assert_eq!(
        storage.load("first").unwrap().sync.remote_id.as_deref(),
        Some("same-id")
    );
    let second = storage.load("second").unwrap();
    assert_eq!(second.sync.status, RuleSyncStatus::LocalOnly);
    assert!(second.sync.remote_id.is_none());
}

#[tokio::test]
async fn sync_rules_never_deletes_a_replacement_with_the_tombstoned_name() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let old = re("old-id", "draft", "# Old", "2026-01-01T00:00:00Z");
    let replacement = re("new-id", "draft", "# Replacement", &old.update_time);
    manager
        .record_deleted_rule(&local_owner(&old))
        .await
        .unwrap();
    storage.save(&local_owner(&replacement)).unwrap();
    manager.clear_deleted_rule(&replacement.name).await.unwrap();
    mock_rule_list(&server, &[old, replacement]).await;
    Mock::given(method("DELETE"))
        .and(path("/v4/env/old-id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 0, "message": "ok", "data": null
        })))
        .expect(1)
        .mount(&server)
        .await;

    sync_test_rules(&manager).await.unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    let rule = storage.load("draft").unwrap();
    assert_eq!(rule.sync.remote_id.as_deref(), Some("new-id"));
    assert_eq!(rule.content, "# Replacement");
}

#[tokio::test]
async fn sync_rules_deletes_a_renamed_owner_without_deleting_its_replacement() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let old = re("old-id", "remote-name", "# Old", "2026-01-01T00:00:00Z");
    storage.save(&local_owner(&old)).unwrap();
    storage.rename("remote-name", "draft").unwrap();
    let deleted = storage.load("draft").unwrap();
    record_aged_deletion(&manager, &deleted, ChronoDuration::minutes(5)).await;
    // Another rename wins the race with deletion of the original filename.
    storage.rename("draft", "survivor").unwrap();
    assert!(storage.delete("draft").is_err());
    let replacement = RuleFile::new("draft", "# Replacement");
    storage.save(&replacement).unwrap();
    manager.clear_deleted_rule("draft").await.unwrap();
    let new = re("new-id", "draft", "# Replacement", &old.update_time);
    mock_rule_list(&server, &[old]).await;
    Mock::given(method("DELETE"))
        .and(path("/v4/env/old-id"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 0, "message": "ok", "data": {}
        })))
        .expect(1)
        .mount(&server)
        .await;
    mock_rule_create(&server, &new).await;

    sync_test_rules(&manager).await.unwrap();
    assert!(
        !storage.exists("survivor"),
        "deleted owner survived under its new name"
    );
    server.verify().await;
    server.reset().await;
    mock_rule_list(&server, &[new]).await;
    sync_test_rules(&manager).await.unwrap();
    assert!(!storage.exists("survivor"));
    assert!(!manager
        .state
        .lock()
        .deleted_rules
        .contains_key(&deleted.sync.rule_id));
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let saved = storage.load("draft").unwrap();
    assert_eq!(saved.sync.rule_id, replacement.sync.rule_id);
    assert_eq!(saved.sync.remote_id.as_deref(), Some("new-id"));
    assert_eq!(saved.content, replacement.content);
}

#[tokio::test]
async fn sync_rules_clears_a_tombstone_after_the_same_local_rule_is_unbound_or_rebound() {
    for rebound in [false, true] {
        let server = MockServer::start().await;
        let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
        let storage = cm.rules_storage().await;
        let old = re("old-id", "draft", "# Old", "2026-01-01T00:00:00Z");
        let owner = local_owner(&old);
        record_aged_deletion(&manager, &owner, ChronoDuration::minutes(5)).await;
        let new = re("new-id", "restored", "# Restored", &old.update_time);
        let mut restored = if rebound {
            mock_rule_list(&server, std::slice::from_ref(&new)).await;
            local_owner(&new)
        } else {
            mock_rule_list(&server, &[]).await;
            mock_rule_create(&server, &new).await;
            RuleFile::new(&new.name, &new.rule)
        };
        restored.sync.rule_id = owner.sync.rule_id.clone();
        storage.save(&restored).unwrap();

        sync_test_rules(&manager).await.unwrap();
        assert!(
            !manager
                .state
                .lock()
                .deleted_rules
                .contains_key(&owner.sync.rule_id),
            "old binding still blocks cleanup (rebound={rebound})"
        );
        let saved = storage.load("restored").unwrap();
        assert_eq!(saved.sync.rule_id, owner.sync.rule_id);
        assert_eq!(saved.sync.remote_id.as_deref(), Some("new-id"));
        assert_eq!(saved.content, restored.content);
    }
}

#[tokio::test]
async fn sync_rules_keeps_a_newer_deletion_recorded_during_remote_delete() {
    let server = MockServer::start().await;
    let (_temp, _cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let manager = Arc::new(manager);
    let old = re("old-id", "draft", "# Old", "2026-01-01T00:00:00Z");
    let owner = local_owner(&old);
    record_aged_deletion(&manager, &owner, ChronoDuration::days(8)).await;
    mock_rule_list(&server, &[old]).await;
    let recording = Arc::clone(&manager);
    let id = owner.sync.rule_id;
    let recording_id = id.clone();
    Mock::given(method("DELETE"))
        .and(path("/v4/env/old-id"))
        .respond_with(move |_: &wiremock::Request| {
            // The same local rule was rebound and deleted while its old DELETE was in flight.
            let mut state = recording.state.lock();
            let intent = state.deleted_rules.get_mut(&recording_id).unwrap();
            intent.remote_id = "new-id".into();
            intent.deleted_at = Utc::now().to_rfc3339();
            ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "code": 0, "message": "ok", "data": {}
            }))
        })
        .expect(1)
        .mount(&server)
        .await;

    sync_test_rules(&manager).await.unwrap();
    let state = manager.state.lock();
    assert_eq!(
        state
            .deleted_rules
            .get(&id)
            .map(|intent| intent.remote_id.as_str()),
        Some("new-id")
    );
}

#[tokio::test]
async fn gist_fallback_keeps_rule_recreated_before_server_deletion() {
    let (_temp, cm, manager) = sync_manager_for_remote("http://localhost").await;
    let storage = cm.rules_storage().await;
    let old_remote = re("server-id", "draft", "# Deleted", "2026-01-01T00:00:00Z");
    let old = local_owner(&old_remote);
    manager.record_deleted_rule(&old).await.unwrap();
    let new = RuleFile::new("draft", "# Keep");
    storage.save(&new).unwrap();
    manager.clear_deleted_rule(&new.name).await.unwrap();
    let mut snapshot = GitHubGistSnapshot::default();
    manager
        .sync_github_gist_rules(
            &mut snapshot,
            &test_user("github:123"),
            &old_remote.update_time,
        )
        .await
        .unwrap();
    let saved = storage.load("draft").unwrap();
    assert_eq!(saved.sync.rule_id, new.sync.rule_id);
    assert_eq!(saved.content, "# Keep");
    assert_eq!(snapshot.rules[0].rule, "# Keep");
    assert!(manager
        .state
        .lock()
        .deleted_rules
        .contains_key(&old.sync.rule_id));
}

#[tokio::test]
async fn sync_rules_conflicts_on_unbound_rules_with_the_same_name() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    storage.save(&RuleFile::new("draft", "# Local")).unwrap();
    let remote = re("remote-id", "draft", "# Remote", "2026-01-01T00:00:00Z");
    mock_rule_list(&server, &[remote]).await;

    let error = sync_test_rules(&manager).await.unwrap_err().to_string();
    assert!(error.contains("draft"), "{error}");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let rule = storage.load("draft").unwrap();
    assert!(rule.sync.remote_id.is_none());
    assert_eq!(rule.content, "# Local");
}

#[tokio::test]
async fn manual_sync_keeps_a_bound_rule_when_its_id_is_listed_for_another_account() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    manager.state.lock().token = Some("token".into());
    mock_logged_in_account(&server, "user-1").await;
    let storage = cm.rules_storage().await;
    let owner = re("bound-id", "owned", "# Mine", "2026-01-01T00:00:00Z");
    let local = local_owner(&owner);
    storage.save(&local).unwrap();
    let removed = re("gone-id", "removed", "# Removed", &owner.update_time);
    storage.save(&local_owner(&removed)).unwrap();
    let foreign = RemoteEnv {
        user_id: "other-user".into(),
        name: "foreign".into(),
        rule: "# Not mine".into(),
        ..owner
    };
    let other = re("other-id", "other", "# Independent", &foreign.update_time);
    mock_rule_list(&server, &[foreign, other]).await;

    let result = manager.sync_once().await.unwrap();
    assert!(
        storage.exists("owned"),
        "foreign account row caused deletion of the synced local rule"
    );
    let saved = storage.load("owned").unwrap();
    assert_eq!(saved.sync.rule_id, local.sync.rule_id);
    assert_eq!(saved.sync.remote_id, local.sync.remote_id);
    assert_eq!(saved.sync.remote_user_id, local.sync.remote_user_id);
    assert_eq!(saved.sync.status, RuleSyncStatus::Synced);
    assert_eq!(saved.content, local.content);
    assert!(!result.success);
    assert_eq!(result.user.unwrap().user_id, "user-1");
    assert!(result.message.contains("bound-id"), "{}", result.message);
    assert!(!storage.exists("foreign"));
    assert!(!storage.exists("removed"));
    assert_eq!(storage.load("other").unwrap().content, "# Independent");
}

#[tokio::test]
async fn sync_rules_preserves_expanded_import_when_its_remote_id_is_ambiguous() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let main = re("main-id", "main", "@user-1/shared", "2026-01-01T00:00:00Z");
    let shared = re(
        "shared-id",
        "shared",
        "example.test host://127.0.0.1",
        &main.update_time,
    );
    mock_rule_list(&server, &[main.clone(), shared.clone()]).await;
    sync_test_rules(&manager).await.unwrap();
    let before = storage.load("main").unwrap();
    assert!(before.content.contains(&shared.rule));
    assert_eq!(
        before.sync.last_synced_content_hash,
        Some(content_hash(&before.content))
    );

    server.reset().await;
    let foreign = RemoteEnv {
        user_id: "other-user".into(),
        rule: "foreign.test host://127.0.0.1".into(),
        ..shared.clone()
    };
    mock_rule_list(&server, &[main, shared, foreign]).await;
    let error = sync_test_rules(&manager).await.unwrap_err().to_string();
    assert!(error.contains("shared-id"), "{error}");
    let after = storage.load("main").unwrap();
    assert_eq!(after.content, before.content);
    assert_eq!(
        after.sync.last_synced_content_hash,
        before.sync.last_synced_content_hash
    );
    assert_eq!(after.sync.rule_id, before.sync.rule_id);
    assert_eq!(after.sync.remote_id.as_deref(), Some("main-id"));
}

#[tokio::test]
async fn sync_rules_skips_pending_writes_for_ids_listed_under_both_accounts() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let owned = re("edit-id", "edit", "# Original", "2026-01-01T00:00:00Z");
    let mut edited = local_owner(&owned);
    edited.content = "# Local edit".into();
    edited.touch_local_change();
    storage.save(&edited).unwrap();
    let removed = re("delete-id", "removed", "# Deleted", &owned.update_time);
    let tombstone = local_owner(&removed);
    manager.record_deleted_rule(&tombstone).await.unwrap();
    manager
        .state
        .lock()
        .deleted_rules
        .get_mut(&tombstone.sync.rule_id)
        .unwrap()
        .deleted_at = (Utc::now() - ChronoDuration::days(8)).to_rfc3339();
    let foreign = |row: &RemoteEnv| RemoteEnv {
        user_id: "other-user".into(),
        ..row.clone()
    };
    mock_rule_list(
        &server,
        &[foreign(&owned), owned, removed.clone(), foreign(&removed)],
    )
    .await;

    let error = sync_test_rules(&manager).await.unwrap_err().to_string();
    let requests = server.received_requests().await.unwrap();
    let methods: Vec<_> = requests
        .iter()
        .map(|request| request.method.as_str())
        .collect();
    assert_eq!(methods, ["GET"]);
    assert!(error.contains("edit-id"), "{error}");
    assert!(error.contains("delete-id"), "{error}");
    let saved = storage.load("edit").unwrap();
    assert_eq!(saved.sync.rule_id, edited.sync.rule_id);
    assert_eq!(saved.sync.status, RuleSyncStatus::Modified);
    assert_eq!(saved.content, edited.content);
    assert!(manager
        .state
        .lock()
        .deleted_rules
        .contains_key(&tombstone.sync.rule_id));
}

#[tokio::test]
async fn sync_rules_ownership_and_deletions_are_account_scoped() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let current = re(
        "same-id",
        "current-rule",
        "# Current",
        "2026-01-01T00:00:00Z",
    );
    let foreign = RemoteEnv {
        user_id: "other-user".into(),
        name: "foreign-rule".into(),
        rule: "# Foreign".into(),
        ..current.clone()
    };
    let mut foreign_rule = local_owner(&foreign);
    foreign_rule.touch_local_change();
    storage.save(&foreign_rule).unwrap();
    let mut deleted = local_owner(&foreign);
    deleted.name = "deleted-foreign-rule".into();
    manager.record_deleted_rule(&deleted).await.unwrap();
    mock_rule_list(&server, &[current]).await;

    sync_test_rules(&manager).await.unwrap();
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.method.as_str() == "GET"));
    let saved = storage.load("foreign-rule").unwrap();
    assert_eq!(saved.sync.remote_user_id.as_deref(), Some("other-user"));
    assert_eq!(saved.sync.status, RuleSyncStatus::Modified);
    assert_eq!(saved.content, "# Foreign");
    let active = storage.load("current-rule").unwrap();
    assert_eq!(active.sync.remote_user_id.as_deref(), Some("user-1"));
    assert_eq!(active.content, "# Current");
    assert!(manager
        .state
        .lock()
        .deleted_rules
        .contains_key(&deleted.sync.rule_id));
}

#[tokio::test]
async fn sync_rules_quarantines_duplicate_owners_and_their_tombstones() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let remote = re("shared-id", "draft", "# Remote", "2026-01-01T00:00:00Z");
    let mut first = local_owner(&remote);
    first.name = "rule-a".into();
    first.content = "# Local A".into();
    first.touch_local_change();
    storage.save(&first).unwrap();
    let mut second = local_owner(&remote);
    second.name = "rule-b".into();
    second.content = "# Local B".into();
    second.sync.last_synced_content_hash = Some(content_hash(&second.content));
    storage.save(&second).unwrap();
    let other = re(
        "other-id",
        "other-rule",
        "# Independent",
        &remote.update_time,
    );
    mock_rule_list(&server, &[remote, other]).await;

    for delete_pending in [false, true] {
        if delete_pending {
            manager.record_deleted_rule(&second).await.unwrap();
            storage.delete("rule-b").unwrap();
        }
        let error = sync_test_rules(&manager).await.unwrap_err().to_string();
        assert!(error.contains("rule-a"), "{error}");
        assert!(error.contains("rule-b"), "{error}");
        assert_eq!(storage.load("rule-a").unwrap().content, "# Local A");
        if !delete_pending {
            assert_eq!(storage.load("rule-b").unwrap().content, "# Local B");
        }
        assert!(!storage.exists("draft"));
        assert_eq!(storage.load("other-rule").unwrap().content, "# Independent");
        assert!(server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|req| req.method.as_str() == "GET"));
    }
}

#[tokio::test]
async fn sync_rules_pulls_a_case_only_rename_and_pushes_under_the_new_spelling() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let original = re("env-a", "rules", "# Original", "2026-01-01T00:00:00Z");
    let owner = local_owner(&original)
        .with_enabled(false)
        .with_sort_order(7);
    storage.save(&owner).unwrap();
    let renamed = RemoteEnv {
        name: "Rules".into(),
        rule: "# From remote".into(),
        update_time: "2026-01-02T00:00:00Z".into(),
        ..original
    };
    mock_rule_list(&server, std::slice::from_ref(&renamed)).await;
    sync_test_rules(&manager).await.unwrap();

    // list() reads the directory entries. Both paths can resolve to one file.
    let spellings: Vec<_> = storage
        .list()
        .unwrap()
        .into_iter()
        .filter(|name| name.eq_ignore_ascii_case("rules"))
        .collect();
    assert_eq!(spellings, ["Rules"]);
    let mut saved = storage.load("Rules").unwrap();
    assert_eq!(saved.name, renamed.name);
    assert_eq!(saved.content, renamed.rule);
    assert_eq!(saved.sync.rule_id, owner.sync.rule_id);
    assert_eq!(saved.sync.remote_id.as_deref(), Some("env-a"));
    assert_eq!(saved.sync.remote_user_id, owner.sync.remote_user_id);
    assert_eq!(
        saved.sync.remote_updated_at.as_deref(),
        Some(renamed.update_time.as_str())
    );
    assert_eq!(saved.sync.status, RuleSyncStatus::Synced);
    assert_eq!(saved.created_at, owner.created_at);
    assert!(!saved.enabled);
    assert_eq!(saved.sort_order, 7);

    saved.content = "# Edited locally".into();
    saved.touch_local_change();
    storage.save(&saved).unwrap();
    let updated = RemoteEnv {
        rule: saved.content.clone(),
        ..renamed
    };
    Mock::given(method("PATCH"))
        .and(path("/v4/env/env-a"))
        .and(body_partial_json(
            serde_json::json!({"name": "Rules", "rule": "# Edited locally"}),
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 0, "message": "ok", "data": updated
        })))
        .expect(1)
        .mount(&server)
        .await;
    sync_test_rules(&manager).await.unwrap();
    assert_eq!(
        storage.load("Rules").unwrap().sync.status,
        RuleSyncStatus::Synced
    );
}

#[tokio::test]
async fn sync_rules_preserves_a_distinct_case_only_rename_target() {
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let original = re("env-a", "rules", "# Original", "2026-01-01T00:00:00Z");
    let owner = local_owner(&original);
    storage.save(&owner).unwrap();
    if storage.exists("Rules") {
        // An independently occupied destination requires a case-sensitive volume.
        return;
    }
    let occupied = local_owner(&RemoteEnv {
        id: "env-b".into(),
        user_id: "other-user".into(),
        name: "Rules".into(),
        rule: "# Independent".into(),
        ..original.clone()
    });
    storage.save(&occupied).unwrap();
    let renamed = RemoteEnv {
        name: "Rules".into(),
        rule: "# From remote".into(),
        update_time: "2026-01-02T00:00:00Z".into(),
        ..original
    };
    mock_rule_list(&server, &[renamed]).await;
    let error = sync_test_rules(&manager).await.unwrap_err();
    assert!(matches!(error, BifrostError::Rule(_)), "{error}");
    assert_eq!(storage.load("rules").unwrap(), owner);
    assert_eq!(storage.load("Rules").unwrap(), occupied);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test]
async fn legacy_share_collision_is_repaired_once_before_partial_failure_and_retry() {
    use bifrost_core::rule_share::{content_sha256, imported_rule_description};
    let server = MockServer::start().await;
    let (_temp, cm, manager) = sync_manager_for_remote(&server.uri()).await;
    let storage = cm.rules_storage().await;
    let original = re("base", "share/demo", "# Original", "2026-01-02T00:00:00Z");
    let taken = re(
        "other",
        "share/demo-2",
        "# Different",
        "2026-01-02T00:00:00Z",
    );
    let legacy = RuleFile::new("share/demo 2", "# Edited locally").with_description(Some(
        imported_rule_description("demo", &content_sha256("# Share")),
    ));
    storage.save(&local_owner(&original)).unwrap();
    storage.save(&legacy).unwrap();
    let expected = re(
        "new",
        "share/demo-3",
        &legacy.content,
        "2026-01-02T00:00:00Z",
    );
    mock_rule_list(&server, &[original.clone(), taken.clone()]).await;
    {
        let _reject = Mock::given(method("POST"))
            .and(path("/v4/env"))
            .and(body_partial_json(
                serde_json::json!({"user_id":"user-1","name":expected.name,"rule":legacy.content}),
            ))
            .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
                "code": -10002, "message":"Validation not on name failed","data":null
            })))
            .expect(1)
            .mount_as_scoped(&server)
            .await;
        let failure = sync_test_rules(&manager).await.unwrap_err();
        assert!(matches!(failure, BifrostError::Rule(_)));
        for detail in [
            "share/demo-3",
            "404",
            "-10002",
            "Validation not on name failed",
        ] {
            assert!(failure.to_string().contains(detail), "{failure}");
        }
        let pending = storage.load(&expected.name).unwrap();
        assert_eq!(pending.sync, legacy.sync);
        assert_eq!(pending.content, legacy.content);
        assert_eq!(storage.load(&taken.name).unwrap().content, taken.rule);
        assert!(!storage.exists(&legacy.name));
    }
    mock_rule_create(&server, &expected).await;
    sync_test_rules(&manager).await.unwrap();
    server.verify().await;
    server.reset().await;
    mock_rule_list(
        &server,
        &[original.clone(), taken.clone(), expected.clone()],
    )
    .await;
    sync_test_rules(&manager).await.unwrap();
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|req| req.method == "GET"));
    for env in [&original, &taken, &expected] {
        let rule = storage.load(&env.name).unwrap();
        assert_eq!(rule.sync.remote_id.as_deref(), Some(env.id.as_str()));
        assert_eq!(rule.content, env.rule);
    }
    assert_eq!(
        storage.load(&expected.name).unwrap().sync.rule_id,
        legacy.sync.rule_id
    );
}
