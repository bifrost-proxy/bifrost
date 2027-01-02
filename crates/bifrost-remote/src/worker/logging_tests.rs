use super::*;
use crate::audit_log::{log_executor, ExecutorEvent};
use bifrost_command::{CanonicalQueryCommand, SearchArgs};
use std::collections::BTreeMap;
use std::fmt::Debug;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

#[derive(Default)]
struct LogFields(BTreeMap<String, String>);

impl Visit for LogFields {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

struct CapturedLog {
    fields: LogFields,
    target: String,
    level: Level,
}

#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<CapturedLog>>>);

impl Subscriber for LogCapture {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata
            .target()
            .starts_with("bifrost_admin::remote_invoke::")
    }

    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        let mut fields = LogFields::default();
        event.record(&mut fields);
        self.0.lock().push(CapturedLog {
            fields,
            target: event.metadata().target().to_owned(),
            level: *event.metadata().level(),
        });
    }
}

#[test]
fn call_open_info_log_records_metadata_only() {
    let command = RemoteCommand {
        kind: CommandKind::QueryReadonly,
        command: "synthetic-command-label".to_owned(),
        args_json: Some(r#"{"name":"synthetic-argument"}"#.to_owned()),
        ..Default::default()
    };
    let query = RemoteCommand {
        query: Some(CanonicalQueryCommand::Search(SearchArgs {
            keyword: "synthetic-search-input".to_owned(),
            ..Default::default()
        })),
        ..command.clone()
    };

    let capture = LogCapture::default();
    tracing::subscriber::with_default(capture.clone(), || {
        log_call_open_execution("test-call", "test-grant", &command);
        log_call_open_execution("test-query", "test-grant", &query);
    });

    let entries = capture.0.lock();
    assert_eq!(entries.len(), 2);
    for (entry, id, has_query) in [
        (&entries[0], "test-call", "false"),
        (&entries[1], "test-query", "true"),
    ] {
        assert_eq!(entry.target, "bifrost_admin::remote_invoke::worker");
        assert_eq!(entry.level, Level::INFO);
        let fields = &entry.fields.0;
        assert_eq!(fields.len(), 6);
        assert_eq!(fields["call_id"], id);
        assert_eq!(fields["grant_id"], "test-grant");
        assert_eq!(fields["command_kind"], "\"query.readonly\"");
        assert_eq!(fields["has_query"], has_query);
        assert_eq!(
            fields["args_json_bytes"],
            command.args_json.as_deref().unwrap().len().to_string()
        );
        assert_eq!(fields["message"], "executing remote command via call_open");
    }
}

#[test]
fn every_audit_stage_has_an_exact_metadata_field_schema() {
    let capture = LogCapture::default();
    tracing::subscriber::with_default(capture.clone(), || {
        let kind = CommandKind::QueryReadonly;
        log_executor(kind, ExecutorEvent::NotAllowlisted);
        log_executor(
            kind,
            ExecutorEvent::Completed {
                duration_ms: 15,
                body_len: 12,
            },
        );
        log_executor(
            kind,
            ExecutorEvent::Failed {
                duration_ms: 16,
                error_bytes: 5,
            },
        );
        worker_undecodable("test-call", "test-grant", kind);
        worker_policy_denied("test-call", "test-grant", kind);
        worker_failed("test-call", kind, 20);
    });

    let entries = capture.0.lock();
    let expected = [
        ["command_kind", "message"].as_slice(),
        &["body_len", "command_kind", "duration_ms", "message"],
        &["command_kind", "duration_ms", "error_bytes", "message"],
        &["call_id", "command_kind", "grant_id", "message"],
        &["call_id", "command_kind", "grant_id", "message"],
        &["call_id", "command_kind", "duration_ms", "message"],
    ];
    let levels = [
        Level::WARN,
        Level::DEBUG,
        Level::WARN,
        Level::WARN,
        Level::WARN,
        Level::ERROR,
    ];
    assert_eq!(entries.len(), expected.len());
    for (index, ((entry, keys), level)) in entries.iter().zip(expected).zip(levels).enumerate() {
        let target = if index < 3 {
            "bifrost_admin::remote_invoke::executor"
        } else {
            "bifrost_admin::remote_invoke::worker"
        };
        assert_eq!(entry.target, target);
        assert_eq!(entry.level, level);
        let fields = &entry.fields.0;
        assert_eq!(fields.keys().map(String::as_str).collect::<Vec<_>>(), keys);
        assert_eq!(fields["command_kind"], "\"query.readonly\"");
        if index >= 3 {
            assert_eq!(fields["call_id"], "test-call");
        }
        if matches!(index, 3 | 4) {
            assert_eq!(fields["grant_id"], "test-grant");
        }
    }
    assert_eq!(entries[1].fields.0["duration_ms"], "15");
    assert_eq!(entries[1].fields.0["body_len"], "12");
    assert_eq!(entries[2].fields.0["duration_ms"], "16");
    assert_eq!(entries[2].fields.0["error_bytes"], "5");
    assert_eq!(entries[5].fields.0["duration_ms"], "20");
}

#[test]
fn worker_correlation_fields_accept_only_bounded_identifier_tokens() {
    let capture = LogCapture::default();
    tracing::subscriber::with_default(capture.clone(), || {
        let kind = CommandKind::QueryReadonly;
        worker_policy_denied("runner:call-1", "grant_56.example", kind);
        worker_policy_denied("display label", &"x".repeat(129), kind);
        worker_undecodable("", "fixture-grant", kind);
    });
    let entries = capture.0.lock();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].fields.0["call_id"], "runner:call-1");
    assert_eq!(entries[0].fields.0["grant_id"], "grant_56.example");
    assert_eq!(entries[1].fields.0["call_id"], "<redacted>");
    assert_eq!(entries[1].fields.0["grant_id"], "<redacted>");
    assert_eq!(entries[2].fields.0["call_id"], "<redacted>");
    assert_eq!(entries[2].fields.0["grant_id"], "fixture-grant");
}

#[tokio::test]
async fn read_only_executor_records_actual_completion_and_unavailable_query() {
    use async_trait::async_trait;
    use bifrost_command::{SearchArgs, TrafficGetArgs, TrafficListArgs};
    use bifrost_core::Result;
    use std::sync::Arc;
    use tokio::sync::mpsc;
    use tracing::instrument::WithSubscriber;

    struct StubQueryBackend;

    #[async_trait]
    impl crate::host::RemoteQueryBackend for StubQueryBackend {
        async fn list_traffic_json(&self, _args: &TrafficListArgs) -> Result<String> {
            Ok(r#"{"records":[],"total":0}"#.to_string())
        }

        async fn get_traffic_json(&self, _args: &TrafficGetArgs) -> Result<String> {
            Ok(r#"{}"#.to_string())
        }

        async fn search_stream(
            &self,
            _args: &SearchArgs,
            _event_tx: mpsc::Sender<crate::host::RemoteSearchEvent>,
        ) -> Result<crate::host::RemoteSearchDone> {
            Ok(crate::host::RemoteSearchDone {
                total_searched: 0,
                total_matched: 0,
                next_cursor: None,
                has_more: false,
                partial_reason: None,
                search_id: "stub".to_string(),
            })
        }
    }

    let host =
        crate::host::RemoteHostContext::default().with_query_backend(Arc::new(StubQueryBackend));
    let executor = crate::RemoteInvokeExecutor::new_with_host("127.0.0.1", 1, host);
    let capture = LogCapture::default();
    async {
        let available = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            query: Some(CanonicalQueryCommand::TrafficList(Default::default())),
            ..Default::default()
        };
        let response = executor.execute(&available).await.unwrap();
        assert_eq!(response.exit_code, 0);

        let unavailable = RemoteCommand {
            kind: CommandKind::QueryReadonly,
            command: "fixture.unavailable-readonly-option".into(),
            ..Default::default()
        };
        let response = executor.execute(&unavailable).await.unwrap();
        assert_ne!(response.exit_code, 0);
    }
    .with_subscriber(capture.clone())
    .await;

    let entries = capture.0.lock();
    for (message, level, keys) in [
        (
            "remote invoke completed",
            Level::DEBUG,
            ["body_len", "command_kind", "duration_ms", "message"].as_slice(),
        ),
        (
            "remote invoke failed",
            Level::WARN,
            &["command_kind", "duration_ms", "error_bytes", "message"],
        ),
    ] {
        let entry = entries
            .iter()
            .find(|entry| entry.fields.0.get("message").map(String::as_str) == Some(message))
            .expect("expected production executor audit event");
        assert_eq!(entry.level, level);
        assert_eq!(
            entry
                .fields
                .0
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            keys
        );
    }
}
