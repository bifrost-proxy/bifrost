use super::*;
use bifrost_command::{CanonicalQueryCommand, SearchArgs};
use std::collections::BTreeMap;
use std::fmt::Debug;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

#[derive(Default)]
struct LogFields(BTreeMap<String, String>);

impl Visit for LogFields {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
}

#[derive(Clone, Default)]
struct LogCapture(Arc<Mutex<Vec<LogFields>>>);

impl Subscriber for LogCapture {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() == tracing::Level::INFO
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
        self.0.lock().push(fields);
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
    for (fields, id, has_query) in [
        (&entries[0].0, "test-call", "false"),
        (&entries[1].0, "test-query", "true"),
    ] {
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
