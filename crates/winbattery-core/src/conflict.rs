use serde::{Deserialize, Serialize};

use crate::charge::{ChargeMode, ChargeState};

pub const OVERRIDE_CONFIRM_MS: u64 = 10 * 60 * 1000;
pub const OVERRIDE_OBSERVE_MS: u64 = 10 * 60 * 1000;

pub const OVERSHOOT_PERCENT: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConflictState {
    Clear,

    BiosFeatureEnabled,

    OverrideSuspected {
        since_ms: u64,
        percent: u8,
    },

    Degraded {
        since_ms: u64,
        reason: DegradedReason,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DegradedReason {
    WriteRejected,
    BiosOverride,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConflictTransition {
    EnteredOverrideSuspected,
    ClearedOverrideSuspicion,
    EnteredDegraded(DegradedReason),
    Recovered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolution {
    UseBios,

    Retry,
}

#[derive(Debug)]
pub struct ConflictTracker {
    stop: u8,
    state: ConflictState,
    mismatch_streak: u32,
    override_since_ms: Option<u64>,
    override_confirmations: u32,
    cooldown_until_ms: Option<u64>,
}

impl ConflictTracker {
    pub fn new(stop: u8) -> Self {
        Self {
            stop,
            state: ConflictState::Clear,
            mismatch_streak: 0,
            override_since_ms: None,
            override_confirmations: 0,
            cooldown_until_ms: None,
        }
    }

    pub fn set_stop(&mut self, stop: u8) {
        self.stop = stop;
    }

    pub fn state(&self) -> &ConflictState {
        &self.state
    }

    pub fn enforcement_blocked(&self) -> bool {
        matches!(
            self.state,
            ConflictState::OverrideSuspected { .. } | ConflictState::Degraded { .. }
        )
    }

    pub fn is_degraded(&self) -> bool {
        matches!(self.state, ConflictState::Degraded { .. })
    }

    pub fn record_write(
        &mut self,
        requested: ChargeMode,
        observed: ChargeMode,
        now_ms: u64,
    ) -> Option<ConflictTransition> {
        if requested == observed {
            self.mismatch_streak = 0;
            if matches!(self.state, ConflictState::Degraded { .. }) {
                return None;
            }
            return None;
        }

        self.mismatch_streak = self.mismatch_streak.saturating_add(1);
        if self.mismatch_streak >= 2 && !self.is_degraded() {
            self.state = ConflictState::Degraded {
                since_ms: now_ms,
                reason: DegradedReason::WriteRejected,
            };
            return Some(ConflictTransition::EnteredDegraded(
                DegradedReason::WriteRejected,
            ));
        }
        None
    }

    pub fn observe(&mut self, state: &ChargeState, now_ms: u64) -> Option<ConflictTransition> {
        if self.is_degraded() {
            return None;
        }
        if let Some(until) = self.cooldown_until_ms {
            if now_ms < until {
                return None;
            }
        }

        let overshoot = state.ac_online
            && state.charging
            && state.mode == ChargeMode::Inhibit
            && state.percent >= self.stop.saturating_add(OVERSHOOT_PERCENT);

        if !overshoot {
            self.override_since_ms = None;

            self.cooldown_until_ms = None;
            if matches!(self.state, ConflictState::OverrideSuspected { .. }) {
                self.state = ConflictState::BiosFeatureEnabled;
                return Some(ConflictTransition::ClearedOverrideSuspicion);
            }
            return None;
        }

        match self.override_since_ms {
            None => {
                self.override_since_ms = Some(now_ms);
                if !matches!(self.state, ConflictState::OverrideSuspected { .. }) {
                    self.state = ConflictState::OverrideSuspected {
                        since_ms: now_ms,
                        percent: state.percent,
                    };
                    return Some(ConflictTransition::EnteredOverrideSuspected);
                }
                None
            }
            Some(since) if now_ms.saturating_sub(since) >= OVERRIDE_CONFIRM_MS => {
                self.override_confirmations = self.override_confirmations.saturating_add(1);
                if self.override_confirmations >= 2 {
                    self.state = ConflictState::Degraded {
                        since_ms: now_ms,
                        reason: DegradedReason::BiosOverride,
                    };
                    return Some(ConflictTransition::EnteredDegraded(
                        DegradedReason::BiosOverride,
                    ));
                }
                self.override_since_ms = Some(now_ms);
                self.cooldown_until_ms = Some(now_ms + OVERRIDE_OBSERVE_MS);
                None
            }
            Some(_) => None,
        }
    }

    pub fn set_bios_features(&mut self, any_enabled: bool) {
        if self.is_degraded() {
            return;
        }
        match (any_enabled, &self.state) {
            (true, ConflictState::Clear) => self.state = ConflictState::BiosFeatureEnabled,
            (false, ConflictState::BiosFeatureEnabled) => self.state = ConflictState::Clear,
            _ => {}
        }
    }

    pub fn resolve(&mut self, resolution: ConflictResolution, now_ms: u64) {
        match resolution {
            ConflictResolution::UseBios => {
                self.state = ConflictState::BiosFeatureEnabled;
                self.override_since_ms = None;
                self.override_confirmations = 0;
                self.cooldown_until_ms = None;
            }
            ConflictResolution::Retry => {
                self.state = ConflictState::Clear;
                self.override_since_ms = None;
                self.override_confirmations = 0;
                self.cooldown_until_ms = Some(now_ms);
            }
        }
        self.mismatch_streak = 0;
    }
}

#[cfg(test)]
#[path = "tests/conflict.rs"]
mod tests;
