use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::charge::{ChargeMode, ChargeState};

pub const DEFAULT_STOP: u8 = 80;
pub const DEFAULT_DELTA: u8 = 5;

pub const MIN_STOP: u8 = 80;
pub const MAX_STOP: u8 = 95;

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
    Hold,

    Inhibit,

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

    pub fn release_on_raise(&self, previous_stop: u8, state: &ChargeState) -> bool {
        self.stop > previous_stop
            && state.mode == ChargeMode::Inhibit
            && state.ac_online
            && state.percent_known
            && state.percent < self.stop
    }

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
                    BandDecision::Inhibit
                } else {
                    BandDecision::Hold
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "tests/band.rs"]
mod tests;
