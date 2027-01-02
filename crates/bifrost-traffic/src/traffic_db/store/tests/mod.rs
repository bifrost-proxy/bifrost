use super::*;
use crate::body_store::BodyRef;
use std::env;
use std::sync::atomic::{AtomicU64, Ordering};

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn create_test_dir() -> PathBuf {
    let counter = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = env::temp_dir().join(format!(
        "bifrost_traffic_db_test_{}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        counter
    ));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn cleanup_test_dir(dir: &PathBuf) {
    let _ = fs::remove_dir_all(dir);
}

fn epoch_test_record(id: &str) -> TrafficRecord {
    TrafficRecord::new(
        id.to_string(),
        "GET".to_string(),
        "https://example.test/epoch".to_string(),
    )
}

fn create_legacy_v10_traffic_db(db_path: &PathBuf) {
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE traffic_records (
            sequence INTEGER PRIMARY KEY,
            id TEXT NOT NULL UNIQUE,
            timestamp INTEGER NOT NULL,
            host TEXT NOT NULL,
            method TEXT NOT NULL,
            status INTEGER NOT NULL DEFAULT 0,
            protocol TEXT NOT NULL,
            url TEXT NOT NULL,
            path TEXT NOT NULL,
            content_type TEXT,
            request_content_type TEXT,
            request_size INTEGER NOT NULL DEFAULT 0,
            response_size INTEGER NOT NULL DEFAULT 0,
            duration_ms INTEGER NOT NULL DEFAULT 0,
            client_ip TEXT NOT NULL DEFAULT '',
            client_app TEXT,
            client_pid INTEGER,
            client_path TEXT,
            flags INTEGER NOT NULL DEFAULT 0,
            frame_count INTEGER NOT NULL DEFAULT 0,
            last_frame_id INTEGER NOT NULL DEFAULT 0,
            socket_is_open INTEGER NOT NULL DEFAULT 0,
            socket_send_count INTEGER NOT NULL DEFAULT 0,
            socket_receive_count INTEGER NOT NULL DEFAULT 0,
            socket_send_bytes INTEGER NOT NULL DEFAULT 0,
            socket_receive_bytes INTEGER NOT NULL DEFAULT 0,
            socket_frame_count INTEGER NOT NULL DEFAULT 0,
            rule_count INTEGER NOT NULL DEFAULT 0,
            rule_protocols TEXT NOT NULL DEFAULT '[]'
        );
        CREATE TABLE metadata (
            key TEXT PRIMARY KEY NOT NULL,
            value TEXT NOT NULL
        );
        INSERT INTO metadata (key, value) VALUES ('schema_version', '10');
        INSERT INTO traffic_records (
            sequence, id, timestamp, host, method, status, protocol, url, path, client_ip
        ) VALUES (
            1, 'legacy-record', 123, 'example.test', 'GET', 200, 'http',
            'http://example.test/path', '/path', '127.0.0.1'
        );
        "#,
    )
    .unwrap();
}

fn create_current_version_broken_traffic_db(db_path: &PathBuf) {
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE traffic_records (
            sequence INTEGER PRIMARY KEY,
            id TEXT NOT NULL UNIQUE,
            timestamp INTEGER NOT NULL,
            host TEXT NOT NULL,
            method TEXT NOT NULL,
            status INTEGER NOT NULL DEFAULT 0,
            protocol TEXT NOT NULL,
            url TEXT NOT NULL,
            path TEXT NOT NULL
        );
        CREATE TABLE metadata (
            key TEXT PRIMARY KEY NOT NULL,
            value TEXT NOT NULL
        );
        INSERT INTO metadata (key, value) VALUES ('schema_version', '14');
        INSERT INTO traffic_records (
            sequence, id, timestamp, host, method, status, protocol, url, path
        ) VALUES (
            1, 'broken-record', 123, 'example.test', 'GET', 200, 'http',
            'http://example.test/path', '/path'
        );
        "#,
    )
    .unwrap();
}

fn sqlite_object_exists(db_path: &PathBuf, object_type: &str, name: &str) -> bool {
    let conn = Connection::open(db_path).unwrap();
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = ?1 AND name = ?2)",
        [object_type, name],
        |row| row.get::<_, i64>(0),
    )
    .unwrap()
        != 0
}

fn sqlite_column_exists(db_path: &PathBuf, table: &str, column: &str) -> bool {
    let conn = Connection::open(db_path).unwrap();
    let mut stmt = conn
        .prepare(&format!("PRAGMA table_info({})", table))
        .unwrap();
    let rows = stmt.query_map([], |row| row.get::<_, String>(1)).unwrap();
    for row in rows {
        if row.unwrap() == column {
            return true;
        }
    }
    false
}

mod database;
mod read_pool;
mod reads;
mod retention;
mod schema;
mod statistics;

#[test]
fn super_performance_metadata_merges_pages_filters_search_and_push_without_disk_writes() {
    let dir = create_test_dir();
    let store = TrafficDbStore::new(dir.clone(), 1000, 0, None).unwrap();
    let mut events = store.subscribe();
    let make = |id: &str, ts| {
        let mut r =
            TrafficRecord::new(id.into(), "GET".into(), format!("https://sample.test/{id}"));
        r.timestamp = ts;
        r.client_ip = "192.0.2.1".into();
        r.status = 200;
        r.account_name = Some("alice".into());
        r.request_headers = Some(vec![("test".into(), "value".into())]);
        r.original_response_headers = Some(vec![("test".into(), "ok".into())]);
        r.content_type = Some("text/html".into());
        r.listener_port = 9443;
        r.has_rule_hit = true;
        r
    };
    store.record(make("disk1", 100));
    let _ = events.try_recv().unwrap();
    let mut m = make("memory1", 200);
    m.devtools_client_req_id = Some("linked".into());
    m.request_body_ref = Some(BodyRef::Inline {
        data: "private".into(),
    });
    store.record_metadata(m);
    assert!(
        matches!(events.try_recv().unwrap(),TrafficStoreEvent::Inserted(r) if r.request_body_ref.is_none())
    );
    assert!(store.update_metadata("memory1", |r| {
        r.download_bytes = 51;
        r.raw_response_body_ref = Some(BodyRef::Inline {
            data: "private".into(),
        });
    }));
    assert!(
        matches!(events.try_recv().unwrap(),TrafficStoreEvent::Updated(r) if r.raw_response_body_ref.is_none())
    );
    assert_eq!(
        store.get_id_by_devtools_client_req_id("linked").as_deref(),
        Some("memory1")
    );
    store.record(make("disk2", 400));
    store.record_metadata(make("memory2", 300));
    assert_eq!(store.count(), 4);
    assert_eq!(store.stats().oldest_timestamp, Some(100));
    assert_eq!(store.stats().newest_timestamp, Some(400));
    assert_eq!(store.traffic_statistics().domains["sample.test"], 4);
    assert_eq!(store.aggregate_host_metrics()[0].bytes_received, 51);
    assert_eq!(
        store
            .get_by_ids(&["memory2", "disk1", "memory1", "memory2"])
            .len(),
        3
    );
    let fields = store.get_search_fields_by_ids(&["memory1"], true, true, true, true, true);
    assert_eq!(
        fields["memory1"].request_headers.as_ref().unwrap()[0].1,
        "value"
    );
    assert!(
        fields["memory1"].response_headers.is_some()
            && fields["memory1"].response_body_ref.is_none()
    );
    let mut p = QueryParams {
        limit: Some(2),
        order_by_time: true,
        ..Default::default()
    };
    let latest = store.query(&p);
    assert_eq!(
        latest
            .records
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["disk2", "memory2"]
    );
    assert!(latest.has_more);
    p.cursor = latest.next_cursor;
    let second = store.query(&p);
    assert_eq!(second.records[0].id, "memory1");
    assert_eq!(second.records[1].id, "disk1");
    p.direction = Direction::Forward;
    p.cursor = second.next_cursor;
    assert_eq!(store.query(&p).records[0].id, "memory1");
    p.cursor = None;
    p.method = Some("get".into());
    p.status = Some(200);
    p.status_min = Some(200);
    p.status_max = Some(299);
    p.protocol = Some("HTTPS".into());
    p.client_ip = Some("192.".into());
    p.listener_port = Some(9443);
    p.account_name = Some("alice".into());
    p.account_name_match = crate::traffic_db::TextMatchMode::Equals;
    p.client_app_empty = Some(true);
    p.has_rule_hit = Some(true);
    p.host_contains = Some("SAMPLE".into());
    p.path_contains = Some("/memory".into());
    p.url_contains = Some(".test".into());
    p.content_type = Some("HTML".into());
    p.since_ms = Some(190);
    p.until_ms = Some(280);
    p.is_sse = Some(false);
    p.is_websocket = Some(false);
    p.is_h3 = Some(false);
    p.is_tunnel = Some(false);
    p.record_ids = Some(vec!["memory1".into(), "disk1".into()]);
    assert_eq!(store.query_with_exact_total(&p).total, 1);
    p.has_rule_hit = Some(false);
    assert_eq!(store.query_with_exact_total(&p).total, 0);
    assert_eq!(
        store
            .delete_by_ids(&["disk2".into(), "memory1".into()])
            .unwrap(),
        2
    );
    store.clear_with_active_ids(&["memory2".into()]).unwrap();
    assert_eq!(store.count(), 1);
    assert_eq!(store.traffic_statistics().total_requests, 1);
    assert_eq!(
        store.oldest_sequence(),
        Some(store.get_by_id("memory2").unwrap().sequence)
    );
    store.clear().unwrap();
    assert_eq!(store.count(), 0);
    assert_eq!(store.traffic_statistics().total_requests, 0);
    cleanup_test_dir(&dir);
}

#[test]
fn super_performance_metadata_eviction_does_not_change_disk_history() {
    let dir = create_test_dir();
    let store = TrafficDbStore::new(dir.clone(), 1000, 0, None).unwrap();
    store.record(epoch_test_record("disk"));
    for n in 0..=1000 {
        store.record_metadata(epoch_test_record(&format!("m{n}")));
    }
    assert!(!store.has_metadata("m0"));
    assert!(!store.update_metadata("m0", |_| panic!("evicted")));
    assert!(store.has_metadata("m1"));
    assert_eq!(store.traffic_statistics().total_requests, 1001);
    assert_eq!(store.query_latest_window(3).records.len(), 3);
    store.record_metadata(epoch_test_record("m1"));
    assert_eq!(store.query_latest_window(1).records[0].id, "m1000");
    store.update_metadata("m1", |r| r.timestamp = 1);
    assert_eq!(store.expire_memory(2), 1);
    assert!(!store.has_metadata("m1"));
    assert_eq!(store.traffic_statistics().total_requests, 1000);
    store.trim_memory(1);
    assert!(store.has_metadata("m1000"));
    assert_eq!(store.count(), 2);
    drop(store);
    let store = TrafficDbStore::new(dir.clone(), 1000, 0, None).unwrap();
    assert_eq!(store.count(), 1);
    assert!(store.get_by_id("disk").is_some());
    cleanup_test_dir(&dir);
}
