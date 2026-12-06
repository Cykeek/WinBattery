//! Firmware conflict detection.
//!
//! Two failure modes matter:
//!  1. The firmware acknowledges a write but keeps its old mode.
//!  2. The firmware charges past the stop threshold while an inhibit is active.
//!
//! Both are observed rather than assumed. A conflict latches into `Degraded`,
//! where the service stops writing and fails open.

use serde::{Deserialize, Serialize};

use crate::charge::{ChargeMode, ChargeState};

/// How long the battery must keep charging above the stop threshold before a
/// single override confirmation is recorded.
pub const OVERRIDE_CONFIRM_MS: u64 = 10 * 60 * 1000;
pub const OVERRIDE_OBSERVE_MS: u64 = 10 * 60 * 1000;
/// How far above `stop` counts as an overshoot.
pub const OVERSHOOT_PERCENT: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ConflictState {
    Clear,
    /// A charge feature is enabled, but no interference has been observed.
    BiosFeatureEnabled,
    /// Charging is rising above the stop threshold while inhibit is active.
    OverrideSuspected {
        since_ms: u64,
        percent: u8,
    },
    /// Firmware appears to be in control. Enforcement is stopped.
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
    /// Stop enforcing and leave the firmware in control.
    UseBios,
    /// Clear the degraded state and try enforcement again.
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

    /// True when the engine should not write to firmware.
    pub fn enforcement_blocked(&self) -> bool {
        matches!(
            self.state,
            ConflictState::OverrideSuspected { .. } | ConflictState::Degraded { .. }
        )
    }

    pub fn is_degraded(&self) -> bool {
        matches!(self.state, ConflictState::Degraded { .. })
    }

    /// Feed back the result of a write. `requested` is what we asked for,
    /// `observed` is what a fresh read returned.
    pub fn record_write(
        &mut self,
        requested: ChargeMode,
        observed: ChargeMode,
        now_ms: u64,
    ) -> Option<ConflictTransition> {
        if requested == observed {
            self.mismatch_streak = 0;
            if matches!(self.state, ConflictState::Degraded { .. }) {
                // A degraded state is latched until the user resolves it.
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

    /// Update the tracker from periodic telemetry.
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
            // A cleared suspicion ends the cooldown too; otherwise a recovered
            // machine stays blind to a fresh overshoot for the whole window.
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

    /// Reflect the current set of BIOS features. Informational only; it never
    /// clears a degraded state.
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
mod tests {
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
            battery_temperature_celsius: None,
            battery_temperature_read_at_ms: None,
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

        // First confirmation after ten minutes.
        assert_eq!(
            tracker.observe(
                &state(ChargeMode::Inhibit, 84, true, true),
                start + OVERRIDE_CONFIRM_MS
            ),
            None
        );
        // Cooldown is still active.
        assert_eq!(
            tracker.observe(
                &state(ChargeMode::Inhibit, 85, true, true),
                start + OVERRIDE_CONFIRM_MS + MIN
            ),
            None
        );
        // Second confirmation, after the cooldown and another observation window.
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
}
