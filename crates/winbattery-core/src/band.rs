use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::charge::{ChargeMode, ChargeState};

pub const DEFAULT_STOP: u8 = 80;
pub const DEFAULT_DELTA: u8 = 5;
/// The comfortable range: below this the tool has no job, above it the pack
/// gains nothing.
pub const MIN_STOP: u8 = 80;
pub const MAX_STOP: u8 = 95;

/// Hysteresis band: stop charging at `stop`, resume at `resume`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChargeBand {
    pub stop: u8,
    pub resume: u8,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum BandError {
    #[error("stop must be between {MIN_STOP} and {MAX_STOP}")]
    StopOutOfRange,
    #[error("resume must be below stop")]
    ResumeNotBelowStop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BandDecision {
    /// Leave the firmware switch as it is.
    Hold,
    /// Stop charging.
    Inhibit,
    /// Allow charging.
    Resume,
}

impl ChargeBand {
    pub fn new(stop: u8, delta: u8) -> Result<Self, BandError> {
        if !(MIN_STOP..=MAX_STOP).contains(&stop) {
            return Err(BandError::StopOutOfRange);
        }
        let resume = stop.saturating_sub(delta);
        if resume >= stop {
            return Err(BandError::ResumeNotBelowStop);
        }
        Ok(Self { stop, resume })
    }

    pub fn with_resume(stop: u8, resume: u8) -> Result<Self, BandError> {
        if !(MIN_STOP..=MAX_STOP).contains(&stop) {
            return Err(BandError::StopOutOfRange);
        }
        if resume >= stop {
            return Err(BandError::ResumeNotBelowStop);
        }
        Ok(Self { stop, resume })
    }

    /// An explicit raise is the owner's intent, and it beats the hysteresis:
    /// a held pack below the new stop is released in the same request, so
    /// "raise the limit to let it charge" actually charges.
    pub fn release_on_raise(&self, previous_stop: u8, state: &ChargeState) -> bool {
        self.stop > previous_stop
            && state.mode == ChargeMode::Inhibit
            && state.ac_online
            && state.percent_known
            && state.percent < self.stop
    }

    /// Decide what to do next given the current switch and battery state.
    ///
    /// When AC is offline the switch is left alone: there is nothing to stop,
    /// and changing it would only add churn.
    pub fn decide(&self, state: &ChargeState) -> BandDecision {
        if !state.ac_online || !state.percent_known {
            return BandDecision::Hold;
        }

        match state.mode {
            ChargeMode::Auto => {
                if state.percent >= self.stop {
                    BandDecision::Inhibit
                } else {
                    BandDecision::Hold
                }
            }
            ChargeMode::Inhibit => {
                if state.percent <= self.resume {
                    BandDecision::Resume
                } else if state.percent >= self.stop && state.charging {
                    // The pack is already at or past the limit and still
                    // gaining: the switch did not take, so ask again.
                    BandDecision::Inhibit
                } else {
                    BandDecision::Hold
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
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
}
