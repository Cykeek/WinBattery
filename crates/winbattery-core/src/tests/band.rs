use super::*;
use crate::charge::ChargeMode;

fn state(mode: ChargeMode, percent: u8, ac: bool) -> ChargeState {
    ChargeState {
        mode,
        percent,
        percent_known: true,
        ac_online: ac,
        charging: ac && mode == ChargeMode::Auto,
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
fn holds_when_percent_is_unknown() {
    let band = ChargeBand::new(80, 5).unwrap();
    let mut unknown = state(ChargeMode::Inhibit, 0, true);
    unknown.percent_known = false;
    assert_eq!(band.decide(&unknown), BandDecision::Hold);
}

#[test]
fn stops_at_stop_threshold() {
    let band = ChargeBand::new(80, 5).unwrap();
    assert_eq!(
        band.decide(&state(ChargeMode::Auto, 79, true)),
        BandDecision::Hold
    );
    assert_eq!(
        band.decide(&state(ChargeMode::Auto, 80, true)),
        BandDecision::Inhibit
    );
    assert_eq!(
        band.decide(&state(ChargeMode::Auto, 100, true)),
        BandDecision::Inhibit
    );
}

#[test]
fn resumes_only_at_resume_threshold() {
    let band = ChargeBand::new(80, 5).unwrap();
    assert_eq!(
        band.decide(&state(ChargeMode::Inhibit, 76, true)),
        BandDecision::Hold
    );
    assert_eq!(
        band.decide(&state(ChargeMode::Inhibit, 75, true)),
        BandDecision::Resume
    );
    assert_eq!(
        band.decide(&state(ChargeMode::Inhibit, 60, true)),
        BandDecision::Resume
    );
}

#[test]
fn reasserts_when_the_pack_charges_past_the_limit() {
    let band = ChargeBand::new(80, 5).unwrap();
    let mut past = state(ChargeMode::Inhibit, 82, true);
    past.charging = true;
    assert_eq!(band.decide(&past), BandDecision::Inhibit);
    let mut at = state(ChargeMode::Inhibit, 80, true);
    at.charging = true;
    assert_eq!(band.decide(&at), BandDecision::Inhibit);
    let mut quiet = state(ChargeMode::Inhibit, 82, true);
    quiet.charging = false;
    assert_eq!(
        band.decide(&quiet),
        BandDecision::Hold,
        "a held pack that is not gaining needs no write"
    );
}

#[test]
fn an_explicit_raise_releases_a_held_pack_below_the_new_stop() {
    let raised = ChargeBand::new(85, 5).unwrap();
    let held = state(ChargeMode::Inhibit, 82, true);
    assert!(raised.release_on_raise(80, &held));
    assert!(
        !raised.release_on_raise(85, &held),
        "a lower limit never releases"
    );
    assert!(
        !raised.release_on_raise(80, &state(ChargeMode::Inhibit, 85, true)),
        "at the new stop there is nothing to release"
    );
    assert!(
        !raised.release_on_raise(80, &state(ChargeMode::Auto, 82, true)),
        "an already charging pack needs no write"
    );
    assert!(
        !raised.release_on_raise(80, &state(ChargeMode::Inhibit, 82, false)),
        "no adapter, no release"
    );
}

#[test]
fn holds_when_ac_is_offline() {
    let band = ChargeBand::new(80, 5).unwrap();
    assert_eq!(
        band.decide(&state(ChargeMode::Auto, 95, false)),
        BandDecision::Hold
    );
    assert_eq!(
        band.decide(&state(ChargeMode::Inhibit, 50, false)),
        BandDecision::Hold
    );
}

#[test]
fn rejects_limits_outside_the_comfortable_range() {
    assert_eq!(ChargeBand::new(79, 5), Err(BandError::StopOutOfRange));
    assert_eq!(ChargeBand::new(96, 5), Err(BandError::StopOutOfRange));
    assert_eq!(ChargeBand::new(80, 0), Err(BandError::ResumeNotBelowStop));
    assert!(ChargeBand::new(80, 5).is_ok());
    assert!(ChargeBand::new(95, 5).is_ok());
}

#[test]
fn resumes_five_points_below_the_limit() {
    assert_eq!(ChargeBand::new(95, 5).unwrap().resume, 90);
    assert_eq!(ChargeBand::new(80, 5).unwrap().resume, 75);
}
