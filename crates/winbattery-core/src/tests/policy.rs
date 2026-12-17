use super::*;
use crate::bios::{BiosFeature, BiosFeatureKind};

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

fn unreadable_feature() -> BiosFeature {
    BiosFeature {
        current: "Custom".to_string(),
        enabled: false,
        enabled_known: false,
        ..feature(false)
    }
}

#[test]
fn automatic_enforces_even_when_a_bios_feature_is_enabled() {
    assert_eq!(
        effective_mode(BiosPolicy::Automatic, &[feature(true)]),
        EffectiveMode::Enforce
    );
    assert_eq!(
        effective_mode(BiosPolicy::Automatic, &[feature(false)]),
        EffectiveMode::Enforce
    );
    assert_eq!(
        effective_mode(BiosPolicy::Automatic, &[]),
        EffectiveMode::Enforce
    );
}

#[test]
fn an_unreadable_feature_does_not_disable_enforcement() {
    assert_eq!(
        effective_mode(BiosPolicy::Automatic, &[unreadable_feature()]),
        EffectiveMode::Enforce
    );
}

#[test]
fn monitor_only_is_the_only_policy_that_stops_writes() {
    assert_eq!(
        effective_mode(BiosPolicy::Always, &[feature(true)]),
        EffectiveMode::Enforce
    );
    assert_eq!(
        effective_mode(BiosPolicy::MonitorOnly, &[]),
        EffectiveMode::Monitor
    );
}
