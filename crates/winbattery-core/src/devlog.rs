use serde::Serialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Debug => "debug",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LogContext {
    pub code: Option<String>,
    pub op: Option<String>,
    pub dur_ms: Option<u64>,
    pub outcome: Option<String>,
    pub fields: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct LogEvent {
    pub ts_ms: u64,
    pub source: String,
    pub level: &'static str,
    pub event: String,
    pub message: String,
    pub pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub op: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dur_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub fields: Value,
}

impl LogEvent {
    pub fn new(level: Level, event: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            ts_ms: crate::now_ms(),
            source: String::new(),
            level: level.as_str(),
            event: event.into(),
            message: message.into(),
            pid: 0,
            op: None,
            dur_ms: None,
            outcome: None,
            code: None,
            fields: Value::Null,
        }
    }

    pub fn to_json_line(&self) -> String {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(object) = value.as_object_mut() {
            object.insert("ts".into(), json!(iso8601_utc(self.ts_ms)));
        }
        serde_json::to_string(&value).unwrap_or_default()
    }
}

pub fn iso8601_utc(ts_ms: u64) -> String {
    let total_seconds = (ts_ms / 1_000) as i64;
    let days = total_seconds.div_euclid(86_400);
    let tod = total_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        tod / 3_600,
        (tod % 3_600) / 60,
        tod % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

#[cfg(test)]
mod tests {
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
}
