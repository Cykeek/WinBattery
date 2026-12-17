use super::*;
use std::io::Write as _;

#[test]
fn format_line_renders_event_with_context_and_fields() {
    let raw = r#"{"ts":"2026-12-06T10:00:00Z","source":"service","level":"warn","event":"sensor.health_read_failed","message":"battery health unavailable","pid":12,"dur_ms":4,"outcome":"error","code":"unsupported","fields":{"reason":"no_active_reading","readings":0}}"#;
    let line = format_line("SVC", raw, false);
    assert!(line.starts_with("[SVC] 2026-12-06T10:00:00Z WARN"));
    assert!(line.contains("sensor.health_read_failed"));
    assert!(line.contains("battery health unavailable"));
    assert!(line.contains("dur=4ms"));
    assert!(line.contains("code=unsupported"));
    assert!(line.contains("reason=no_active_reading"));
    assert!(line.contains("readings=0"));
}

#[test]
fn format_line_falls_back_to_raw_text() {
    assert_eq!(
        format_line("APP", "plain legacy line", false),
        "[APP] plain legacy line"
    );
}

#[test]
fn format_line_colors_by_severity() {
    let event = |level: &str| {
        format!(r#"{{"ts":"2026-12-06T10:00:00Z","level":"{level}","event":"probe"}}"#)
    };
    assert_eq!(
        format_line("APP", &event("error"), true),
        "\x1b[91m[APP] 2026-12-06T10:00:00Z ERROR probe\x1b[0m"
    );
    assert!(format_line("APP", &event("warn"), true).starts_with("\x1b[33m"));
    assert!(format_line("APP", &event("info"), true).starts_with("\x1b[36m"));
    assert!(format_line("APP", &event("debug"), true).starts_with("\x1b[90m"));
    assert_eq!(
        format_line("APP", &event("info"), true),
        format_line("APP", &event("info"), true)
            .trim_end_matches("\x1b[0m")
            .to_string()
            + "\x1b[0m"
    );
    assert!(!format_line("APP", &event("error"), false).contains('\x1b'));
    assert_eq!(
        format_line("APP", "plain legacy line", true),
        "[APP] plain legacy line"
    );
}

#[test]
fn next_offset_resumes_from_start_after_truncation() {
    assert_eq!(next_offset(500, 200), 0);
    assert_eq!(next_offset(200, 500), 200);
    assert_eq!(next_offset(200, 200), 200);
}

#[test]
fn initial_offset_skips_the_partial_first_line() {
    assert_eq!(initial_offset(100, b"abc\ndef\n"), 96);
    assert_eq!(initial_offset(100, b"no-newline"), 100);
    assert_eq!(initial_offset(8, b"abc\ndef\n"), 4);
}

#[test]
fn first_poll_shows_only_recent_tail() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "winbattery-devlog-tailwindow-{}-{stamp}.log",
        std::process::id()
    ));
    let mut contents = String::new();
    for index in 0..20_000 {
        contents.push_str(&format!("line-{index:05}\n"));
    }
    std::fs::write(&path, contents).expect("seed");
    let mut tail = Tail::new("APP", path.clone());
    let lines = tail.poll(false);
    assert!(lines.len() < 20_000, "history replayed: {}", lines.len());
    assert!(
        !lines.iter().any(|line| line.contains("line-00000")),
        "oldest line replayed"
    );
    assert!(lines.iter().any(|line| line.contains("line-19999")));
    let _ = std::fs::remove_file(&path);
}

#[test]
fn poll_consumes_only_complete_lines() {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!(
        "winbattery-devlog-tail-{}-{stamp}.log",
        std::process::id()
    ));
    std::fs::write(&path, "part").expect("seed partial");
    let mut tail = Tail::new("APP", path.clone());
    assert!(tail.poll(false).is_empty(), "partial line held back");
    assert_eq!(tail.offset, 0);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open");
    write!(file, "ial line\nsecond plain\n").expect("append");
    drop(file);
    let lines = tail.poll(false);
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("partial line"));
    assert!(tail.offset > 0);
    let _ = std::fs::remove_file(&path);
}
