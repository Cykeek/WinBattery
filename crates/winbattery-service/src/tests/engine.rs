use super::*;
use winbattery_core::bios::BiosFeatureKind;

fn feature(enabled: bool) -> BiosFeature {
    BiosFeature {
        id: "adaptive-battery-extender".to_string(),
        name: "Adaptive Battery Extender".to_string(),
        kind: BiosFeatureKind::ChargeLimit,
        current: if enabled { "Enable" } else { "Disable" }.to_string(),
        possible: vec!["Disable".into(), "Enable".into()],
        enabled,
        enabled_known: true,
        status: None,
        read_only: false,
    }
}

fn state(mode: ChargeMode, percent: u8, ac: bool) -> ChargeState {
    ChargeState {
        mode,
        percent,
        percent_known: true,
        ac_online: ac,
        charging: ac && mode == ChargeMode::Auto && percent < 100,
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

fn engine(policy: BiosPolicy, enabled: bool) -> Engine {
    let band = ChargeBand::new(80, 5).unwrap();
    let mut engine = Engine::new(band, policy);
    engine.set_features(vec![feature(enabled)]);
    engine
}

#[test]
fn automatic_writes_inhibit_even_when_the_bios_feature_is_enabled() {
    let mut engine = engine(BiosPolicy::Automatic, true);
    let decision = engine.evaluate(&state(ChargeMode::Auto, 85, true), 0);
    assert_eq!(decision.effective, EffectiveMode::Enforce);
    assert_eq!(decision.write, Some(ChargeMode::Inhibit));
}

#[test]
fn a_full_battery_at_an_eighty_limit_asks_for_inhibit() {
    let mut engine = engine(BiosPolicy::Automatic, true);
    let decision = engine.evaluate(&state(ChargeMode::Auto, 100, true), 0);
    assert_eq!(decision.write, Some(ChargeMode::Inhibit));
}

#[test]
fn automatic_inhibits_when_bios_feature_is_disabled() {
    let mut engine = engine(BiosPolicy::Automatic, false);
    let decision = engine.evaluate(&state(ChargeMode::Auto, 85, true), 0);
    assert_eq!(decision.effective, EffectiveMode::Enforce);
    assert_eq!(decision.write, Some(ChargeMode::Inhibit));
}

#[test]
fn always_enforces_despite_bios_feature() {
    let mut engine = engine(BiosPolicy::Always, true);
    let decision = engine.evaluate(&state(ChargeMode::Auto, 85, true), 0);
    assert_eq!(decision.effective, EffectiveMode::Enforce);
    assert_eq!(decision.write, Some(ChargeMode::Inhibit));
}

#[test]
fn resumes_at_the_lower_threshold() {
    let mut engine = engine(BiosPolicy::Always, false);
    assert_eq!(
        engine
            .evaluate(&state(ChargeMode::Inhibit, 76, true), 0)
            .write,
        None
    );
    assert_eq!(
        engine
            .evaluate(&state(ChargeMode::Inhibit, 75, true), 0)
            .write,
        Some(ChargeMode::Auto)
    );
}

#[test]
fn does_nothing_when_ac_is_offline() {
    let mut engine = engine(BiosPolicy::Always, false);
    assert_eq!(
        engine
            .evaluate(&state(ChargeMode::Auto, 95, false), 0)
            .write,
        None
    );
}
