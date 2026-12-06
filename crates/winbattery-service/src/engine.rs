//! Enforcement decisions, independent of the firmware provider.
//!
//! The service gathers telemetry, asks the engine what to do, then performs
//! the write and feeds the read-back back into the engine.

use winbattery_core::band::{BandDecision, ChargeBand};
use winbattery_core::bios::BiosFeature;
use winbattery_core::charge::{ChargeMode, ChargeState};
use winbattery_core::conflict::{ConflictState, ConflictTracker, ConflictTransition};
use winbattery_core::policy::{BiosPolicy, EffectiveMode, effective_mode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineDecision {
    pub effective: EffectiveMode,
    pub write: Option<ChargeMode>,
    /// Set once when the tracker latches into `Degraded`; the caller should
    /// write `Auto` and stop enforcing.
    pub fail_open: bool,
    pub transition: Option<ConflictTransition>,
}

/// How often a pack that is still gaining at the limit is re-told to stop.
/// Writing inhibit again is harmless; doing it every tick would flood the
/// firmware log and the conflict tracker.
pub const REASSERT_INTERVAL_MS: u64 = 30_000;

pub struct Engine {
    band: ChargeBand,
    policy: BiosPolicy,
    conflict: ConflictTracker,
    features: Vec<BiosFeature>,
    last_reassert_ms: Option<u64>,
}

impl Engine {
    pub fn new(band: ChargeBand, policy: BiosPolicy) -> Self {
        Self {
            band,
            policy,
            conflict: ConflictTracker::new(band.stop),
            features: Vec::new(),
            last_reassert_ms: None,
        }
    }

    pub fn band(&self) -> ChargeBand {
        self.band
    }

    pub fn set_band(&mut self, band: ChargeBand) {
        self.band = band;
        self.conflict.set_stop(band.stop);
    }

    pub fn policy(&self) -> BiosPolicy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: BiosPolicy) {
        self.policy = policy;
    }

    pub fn features(&self) -> &[BiosFeature] {
        &self.features
    }

    pub fn set_features(&mut self, features: Vec<BiosFeature>) {
        let any_enabled = features
            .iter()
            .any(|f| f.kind == winbattery_core::bios::BiosFeatureKind::ChargeLimit && f.enabled);
        self.conflict.set_bios_features(any_enabled);
        self.features = features;
    }

    pub fn conflict(&self) -> &ConflictState {
        self.conflict.state()
    }

    pub fn is_degraded(&self) -> bool {
        self.conflict.is_degraded()
    }

    pub fn resolve(
        &mut self,
        resolution: winbattery_core::conflict::ConflictResolution,
        now_ms: u64,
    ) {
        self.conflict.resolve(resolution, now_ms);
    }

    pub fn evaluate(&mut self, state: &ChargeState, now_ms: u64) -> EngineDecision {
        let transition = self.conflict.observe(state, now_ms);
        let effective = effective_mode(self.policy, &self.features);

        if effective == EffectiveMode::Monitor {
            return EngineDecision {
                effective,
                write: None,
                fail_open: false,
                transition,
            };
        }

        if self.conflict.enforcement_blocked() {
            return EngineDecision {
                effective,
                write: None,
                fail_open: self.conflict.is_degraded(),
                transition,
            };
        }

        let write = match self.band.decide(state) {
            BandDecision::Inhibit if state.mode != ChargeMode::Inhibit => Some(ChargeMode::Inhibit),
            // The switch reads inhibited while the pack is still gaining.
            BandDecision::Inhibit => {
                let due = self
                    .last_reassert_ms
                    .is_none_or(|last| now_ms.saturating_sub(last) >= REASSERT_INTERVAL_MS);
                if due {
                    self.last_reassert_ms = Some(now_ms);
                    Some(ChargeMode::Inhibit)
                } else {
                    None
                }
            }
            BandDecision::Resume if state.mode != ChargeMode::Auto => Some(ChargeMode::Auto),
            _ => None,
        };

        EngineDecision {
            effective,
            write,
            fail_open: false,
            transition,
        }
    }

    pub fn record_write(
        &mut self,
        requested: ChargeMode,
        observed: ChargeMode,
        now_ms: u64,
    ) -> Option<ConflictTransition> {
        self.conflict.record_write(requested, observed, now_ms)
    }
}

#[cfg(test)]
mod tests {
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
            battery_temperature_celsius: None,
            battery_temperature_read_at_ms: None,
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
}

#[cfg(test)]
mod limit_cycle;
