use winbattery_core::band::{BandDecision, ChargeBand};
use winbattery_core::bios::BiosFeature;
use winbattery_core::charge::{ChargeMode, ChargeState};
use winbattery_core::conflict::{ConflictState, ConflictTracker, ConflictTransition};
use winbattery_core::policy::{BiosPolicy, EffectiveMode, effective_mode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineDecision {
    pub effective: EffectiveMode,
    pub write: Option<ChargeMode>,

    pub fail_open: bool,
    pub transition: Option<ConflictTransition>,
}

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
#[path = "tests/engine.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/limit_cycle.rs"]
mod limit_cycle;
