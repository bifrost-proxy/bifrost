// Compatibility with persisted traffic and log timestamps.
#![cfg(all(feature = "serde", feature = "clock"))]

use chrono::{DateTime, Local, Utc};

#[test]
fn stored_rfc3339_preserves_milliseconds_and_local_instant() {
    let value: DateTime<Utc> = serde_json::from_str(r#""2026-01-01T00:00:00.123+08:00""#).unwrap();
    assert_eq!(value.timestamp_millis(), 1767196800123);
    assert_eq!(
        serde_json::to_string(&value).unwrap(),
        r#""2025-12-31T16:00:00.123Z""#
    );
    assert_eq!(value.with_timezone(&Local).with_timezone(&Utc), value);
    assert_eq!(value.format("%Y-%m-%d").to_string(), "2025-12-31");
}
