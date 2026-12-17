use super::*;

#[test]
fn iso8601_utc_formats_epoch_and_known_instants() {
    assert_eq!(iso8601_utc(0), "1970-01-01T00:00:00Z");
    assert_eq!(iso8601_utc(1_735_689_600_000), "2025-01-01T00:00:00Z");
    assert_eq!(iso8601_utc(951_782_400_000), "2000-02-29T00:00:00Z");
    assert_eq!(
        iso8601_utc(1_735_689_600_000 + 3_661_000),
        "2025-01-01T01:01:01Z"
    );
}

#[test]
fn event_serializes_with_iso_and_context_fields() {
    let mut event = LogEvent::new(Level::Warn, "sensor.read", "read failed");
    event.source = "app".into();
    event.ts_ms = 1_735_689_600_000;
    event.pid = 4242;
    event.op = Some("op-7".into());
    event.dur_ms = Some(12);
    event.outcome = Some("error".into());
    event.code = Some("0x201".into());
    event.fields = json!({"percent": 80, "ac_online": true});
    let line = event.to_json_line();
    let value: Value = serde_json::from_str(&line).expect("valid json");
    assert_eq!(value["source"], "app");
    assert_eq!(value["level"], "warn");
    assert_eq!(value["event"], "sensor.read");
    assert_eq!(value["pid"], 4242);
    assert_eq!(value["op"], "op-7");
    assert_eq!(value["dur_ms"], 12);
    assert_eq!(value["code"], "0x201");
    assert_eq!(value["fields"]["percent"], 80);
    assert!(value["ts"].as_str().is_some_and(|ts| ts.ends_with('Z')));
}
