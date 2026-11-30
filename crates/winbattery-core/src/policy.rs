use serde::{Deserialize, Serialize};

use crate::bios::BiosFeature;

/// How WinBattery relates to OEM charge features.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BiosPolicy {
    /// Enforce the owner's band; OEM battery care keeps running and is reported.
    #[default]
    Automatic,
    /// Enforce the owner's band even when an OEM feature reports that it is on.
    Always,
    /// Never write; diagnostics only.
    MonitorOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveMode {
    Enforce,
    Monitor,
}

impl EffectiveMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Enforce => "enforce",
            Self::Monitor => "monitor",
        }
    }
}

/// Only an explicit "monitor only" stops the service from writing.
///
/// An enabled OEM feature is not evidence that it holds the owner's limit. On
/// the reference HP, Adaptive Battery Extender reported "Enable" with the pack
/// at 100% under an 80% limit: the feature is a battery-care heuristic, not a
/// numeric stop. Deferring to it made the window say "BIOS managed" while the
/// battery stayed full, which is the exact failure this app exists to prevent.
/// OEM features are reported in the UI, never trusted as enforcement.
pub fn effective_mode(policy: BiosPolicy, _features: &[BiosFeature]) -> EffectiveMode {
    match policy {
        BiosPolicy::MonitorOnly => EffectiveMode::Monitor,
        BiosPolicy::Automatic | BiosPolicy::Always => EffectiveMode::Enforce,
    }
}

#[cfg(test)]
mod tests {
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
}
