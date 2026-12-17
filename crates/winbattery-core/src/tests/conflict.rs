use super::*;
use crate::charge::ChargeState;

const MIN: u64 = 60_000;

fn state(mode: ChargeMode, percent: u8, ac: bool, charging: bool) -> ChargeState {
    ChargeState {
        mode,
        percent,
        percent_known: true,
        ac_online: ac,
        charging,
        discharging: false,
        charge_rate_mw: None,
        remaining_seconds: None,
        remaining_mwh: None,
        full_charge_mwh: None,
        windows_code: None,
        bios: None,
        read_at_ms: 0,
    }
}

#[test]
fn two_mismatched_writes_degrade() {
    let mut tracker = ConflictTracker::new(80);
    assert_eq!(
        tracker.record_write(ChargeMode::Inhibit, ChargeMode::Auto, 0),
        None
    );
    assert_eq!(
        tracker.record_write(ChargeMode::Inhibit, ChargeMode::Auto, MIN),
        Some(ConflictTransition::EnteredDegraded(
            DegradedReason::WriteRejected
        ))
    );
    assert!(tracker.enforcement_blocked());
}

#[test]
fn a_successful_write_clears_the_mismatch_streak() {
    let mut tracker = ConflictTracker::new(80);
    tracker.record_write(ChargeMode::Inhibit, ChargeMode::Auto, 0);
    tracker.record_write(ChargeMode::Inhibit, ChargeMode::Inhibit, MIN);
    assert_eq!(
        tracker.record_write(ChargeMode::Inhibit, ChargeMode::Auto, 2 * MIN),
        None
    );
    assert!(!tracker.enforcement_blocked());
}

#[test]
fn sustained_overshoot_degrades_after_two_confirmations() {
    let mut tracker = ConflictTracker::new(80);
    let start = 0;
    assert_eq!(
        tracker.observe(&state(ChargeMode::Inhibit, 83, true, true), start),
        Some(ConflictTransition::EnteredOverrideSuspected)
    );
    assert!(tracker.enforcement_blocked());

    assert_eq!(
        tracker.observe(
            &state(ChargeMode::Inhibit, 84, true, true),
            start + OVERRIDE_CONFIRM_MS
        ),
        None
    );

    assert_eq!(
        tracker.observe(
            &state(ChargeMode::Inhibit, 85, true, true),
            start + OVERRIDE_CONFIRM_MS + MIN
        ),
        None
    );

    assert_eq!(
        tracker.observe(
            &state(ChargeMode::Inhibit, 86, true, true),
            start + OVERRIDE_CONFIRM_MS + OVERRIDE_OBSERVE_MS + OVERRIDE_CONFIRM_MS
        ),
        Some(ConflictTransition::EnteredDegraded(
            DegradedReason::BiosOverride
        ))
    );
    assert!(tracker.is_degraded());
}

#[test]
fn overshoot_that_stops_charging_clears_suspicion() {
    let mut tracker = ConflictTracker::new(80);
    tracker.observe(&state(ChargeMode::Inhibit, 83, true, true), 0);
    assert!(tracker.enforcement_blocked());
    assert_eq!(
        tracker.observe(&state(ChargeMode::Inhibit, 83, true, false), MIN),
        Some(ConflictTransition::ClearedOverrideSuspicion)
    );
    assert!(!tracker.enforcement_blocked());
}

#[test]
fn resolving_retry_clears_degraded() {
    let mut tracker = ConflictTracker::new(80);
    tracker.record_write(ChargeMode::Inhibit, ChargeMode::Auto, 0);
    tracker.record_write(ChargeMode::Inhibit, ChargeMode::Auto, MIN);
    assert!(tracker.is_degraded());
    tracker.resolve(ConflictResolution::Retry, 2 * MIN);
    assert!(!tracker.is_degraded());
    assert!(!tracker.enforcement_blocked());
}
