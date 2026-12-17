use super::*;
use winbattery_core::provider::{ChargeSupport, SupportState};

#[test]
fn unsupported_text_preserves_reference_kerning_and_geometry() {
    assert_eq!(
        design_font().features.tag_value_list(),
        &[("kern".into(), 1)]
    );
    assert_eq!(t::FIXED_HEIGHT + 2.0 * t::BODY_HEIGHT, 256.0);
    assert_eq!(t::CLOSE_WIDTH + tokens::SPACING_17 + t::REPORT_WIDTH, 265.0);
    assert_eq!(
        t::BUTTON_HEIGHT - 2.0 * (tokens::SPACING_13 + t::BORDER_WIDTH),
        t::BODY_HEIGHT
    );
}

fn status(state: SupportState, reported_at_ms: u64) -> StatusSnapshot {
    let mut status: StatusSnapshot = serde_json::from_str(
        r#"{
            "protocol_version":8,"service_version":"test","provider":null,"state":null,
            "band_stop":80,"band_resume":75,"policy":"monitor_only","effective":"monitor",
            "conflict":{"state":"clear"},"bios_features":[],"last_error":null,"updated_at_ms":0
        }"#,
    )
    .unwrap();
    status.charge_support = ChargeSupport {
        state,
        reported_at_ms,
    };
    status
}

#[test]
fn only_explicit_fresh_compatible_unsupported_evidence_blocks() {
    let mut gate = Gate::default();
    gate.sync(Some(&status(SupportState::Unsupported, 100)), 100);
    assert!(gate.blocked());
    for state in [SupportState::Supported, SupportState::Unknown] {
        gate.sync(Some(&status(state, 100)), 100);
        assert!(!gate.blocked());
    }
    for stamp in [0, 101] {
        gate.sync(Some(&status(SupportState::Unsupported, stamp)), 100);
        assert!(!gate.blocked());
    }
    gate.sync(Some(&status(SupportState::Unsupported, 100)), 15_101);
    assert!(!gate.blocked());
    let mut incompatible = status(SupportState::Unsupported, 100);
    incompatible.protocol_version = 0;
    gate.sync(Some(&incompatible), 100);
    assert!(!gate.blocked());
    let legacy = serde_json::from_str::<StatusSnapshot>(
        r#"{
            "protocol_version":7,"service_version":"test","provider":null,"state":null,
            "band_stop":80,"band_resume":75,"policy":"monitor_only","effective":"monitor",
            "conflict":{"state":"clear"},"bios_features":[],"last_error":null,"updated_at_ms":0
        }"#,
    )
    .unwrap()
    .charge_support;
    assert_eq!(legacy.state, SupportState::Unknown);
    let mut contradictory = status(SupportState::Unsupported, 100);
    contradictory.provider = Some("test".into());
    gate.sync(Some(&contradictory), 100);
    assert!(!gate.blocked());
}

#[test]
fn five_seconds_from_first_display_not_reply_or_repeat_polls() {
    let mut gate = Gate::default();
    let now = Instant::now();
    let status = status(SupportState::Unsupported, 100);
    gate.sync(Some(&status), 100);
    assert!(!gate.expired(now + Duration::from_secs(50)));
    gate.shown(now);
    assert_eq!(gate.seconds(now), 5);
    gate.sync(Some(&status), 200);
    gate.shown(now + Duration::from_secs(2));
    assert_eq!(gate.seconds(now + Duration::from_millis(1001)), 4);
    assert_eq!(gate.seconds(now + Duration::from_millis(4999)), 1);
    assert!(!gate.expired(now + Duration::from_millis(4999)));
    assert!(gate.expired(now + Duration::from_secs(5)));
    gate.sync(None, 200);
    assert!(!gate.blocked());
    assert!(!gate.expired(now + Duration::from_secs(10)));
    gate.sync(Some(&status), 200);
    gate.shown(now + Duration::from_secs(10));
    assert!(!gate.expired(now + Duration::from_secs(14)));
    for state in [SupportState::Unknown, SupportState::Supported] {
        gate.sync(Some(&super::tests::status(state, 100)), 200);
        assert!(!gate.blocked());
        assert!(!gate.expired(now + Duration::from_secs(50)));
    }
}

#[test]
fn explicit_exit_bypasses_close_guard_without_changing_deadline() {
    let now = Instant::now();
    let mut gate = Gate::default();
    gate.sync(Some(&status(SupportState::Unsupported, 100)), 100);
    gate.shown(now);
    assert!(gate.refuses_close(now));
    gate.request_exit();
    assert!(!gate.refuses_close(now));
    assert!(!gate.expired(now));
    assert_eq!(gate.seconds(now), 5);
    gate.sync(None, 100);
    gate.sync(Some(&status(SupportState::Unsupported, 100)), 100);
    gate.shown(now);
    assert!(gate.refuses_close(now));
}

#[test]
fn tracking_changes_word_wrap_without_changing_copy() {
    let measure = |text: &str| text.len() as f32 * 7.2 + text.len().saturating_sub(1) as f32 * 0.26;
    assert_eq!(
        wrap_words("one two three", 51.0, measure),
        ["one", "two", "three"]
    );
    assert_eq!(
        wrap_words("one two three", 51.0, |s| s.len() as f32 * 7.2),
        ["one two", "three"]
    );
    let lines = wrap_words(REASON, 500.0, measure);
    assert_eq!(lines.join(" "), REASON);
    assert!(lines.iter().all(|line| measure(line) <= 500.0));
    let narrow = wrap_words(REASON, 450.0, measure);
    assert_eq!(narrow.join(" "), REASON);
    assert!(narrow.iter().all(|line| measure(line) <= 450.0));
}
