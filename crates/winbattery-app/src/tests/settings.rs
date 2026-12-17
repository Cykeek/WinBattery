use super::*;

#[test]
fn bios_auth_button_names_every_attempt_state() {
    for (state, label) in [
        (BiosAuthState::Idle, "Authenticate"),
        (BiosAuthState::Busy, "Authenticating…"),
        (BiosAuthState::Success, "Authenticated"),
        (BiosAuthState::Rejected, "Authentication failed"),
        (BiosAuthState::Unconfirmed, "Unable to verify"),
    ] {
        assert_eq!(bios_auth_label(state), label);
    }
}

#[test]
fn bios_choices_keep_the_exact_firmware_spelling_and_order_off_first() {
    let mut control = BiosControl {
        id: "care".into(),
        name: "Care".into(),
        current: "ON".into(),
        possible: vec!["ON".into(), "Off".into()],
        blocked_reason: None,
        recommendation: None,
    };
    assert_eq!(binary_choices(&control), Some(["Off", "ON"]));
    control.possible.push("Auto".into());
    assert_eq!(binary_choices(&control), None);
    control.possible.remove(0);
    assert_eq!(binary_choices(&control), None);
}

#[test]
fn adapter_presence_does_not_prove_windows_charging_state() {
    assert_eq!(windows_word(None), "No reading");
    assert_eq!(windows_word(Some(2)), "AC connected");
}

#[test]
fn zero_trend_needs_a_real_unbroken_window() {
    let mut report = ChargingReport {
        trend_percent_per_hour: Some(0.0),
        ..Default::default()
    };
    assert_eq!(trend_reading(&report), None);
    report.window_ms = 180_000;
    assert_eq!(trend_reading(&report), Some((0.0, 180)));
    report.trend_gap = true;
    assert_eq!(trend_reading(&report), None);
}
