//! The measured charge rate over the last quarter of an hour.
//!
//! Percent is quantised, so a single sample cannot show a rate: the value here
//! is a slope over a window of readings, and a window shorter than the minimum
//! span produces no point at all. A gap in the line is honest; a flat line
//! drawn through a gap would claim the pack was quiet while nobody was
//! looking.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::charge::ChargeState;
use crate::charging::{ChargeFlow, GAP_MS};

/// One reading every five seconds. The worker ticks faster than this; the ring
/// keeps one reading per step so the window is independent of tick tempo.
pub const STEP_MS: u64 = 5_000;
pub const WINDOW_MS: u64 = 15 * 60 * 1000;
/// A slope is measured against the oldest reading within this span. Percent is
/// quantised, so a one-minute window would turn every 1-point step into a
/// 60 %/h spike; ten minutes averages that away without lagging visibly.
pub const SLOPE_SPAN_MS: u64 = 10 * 60_000;
/// Below this span the slope would still be rounding noise.
pub const MIN_SPAN_MS: u64 = 3 * 60_000;
pub const MAX_POINTS: usize = (WINDOW_MS / STEP_MS) as usize + 2;
pub const MAX_PERCENT_PER_HOUR: f32 = 150.0;
pub const DRAIN_WINDOWS_MINUTES: [u8; 4] = [3, 5, 10, 15];

pub fn default_drain_window_minutes() -> u8 {
    10
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RatePoint {
    pub at_ms: u64,
    pub percent_per_hour: f32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RateSeries {
    pub step_ms: u64,
    pub window_ms: u64,
    pub points: Vec<RatePoint>,
}

#[derive(Debug, Clone, Copy)]
struct Reading {
    at_ms: u64,
    percent: u8,
}

#[derive(Debug, Default)]
pub struct RateRing {
    readings: VecDeque<Reading>,
}

impl RateRing {
    pub fn new() -> Self {
        Self::default()
    }

    /// One reading, at most one per step. The percent is stored as reported;
    /// `percent_known == false` readings are dropped rather than read as zero.
    pub fn push(&mut self, at_ms: u64, percent: u8, percent_known: bool) {
        if !percent_known {
            return;
        }
        if let Some(last) = self.readings.back() {
            if at_ms <= last.at_ms || at_ms - last.at_ms < STEP_MS {
                return;
            }
        }
        self.readings.push_back(Reading { at_ms, percent });
        let cutoff = at_ms.saturating_sub(WINDOW_MS);
        while self
            .readings
            .front()
            .map(|reading| reading.at_ms < cutoff)
            .unwrap_or(false)
        {
            self.readings.pop_front();
        }
    }

    pub fn len(&self) -> usize {
        self.readings.len()
    }

    pub fn is_empty(&self) -> bool {
        self.readings.is_empty()
    }

    /// The rate at each reading, measured against the oldest reading inside
    /// the slope span. Readings whose window is too short produce nothing.
    pub fn series(&self) -> RateSeries {
        let mut points = Vec::with_capacity(self.readings.len());
        for (index, current) in self.readings.iter().enumerate() {
            let mut start = index;
            while start > 0
                && current.at_ms.saturating_sub(self.readings[start - 1].at_ms) <= SLOPE_SPAN_MS
            {
                start -= 1;
            }
            let base = self.readings[start];
            let span = current.at_ms.saturating_sub(base.at_ms);
            if span < MIN_SPAN_MS {
                continue;
            }
            let hours = span as f32 / 3_600_000.0;
            let delta = current.percent as f32 - base.percent as f32;
            let per_hour = (delta / hours).clamp(-MAX_PERCENT_PER_HOUR, MAX_PERCENT_PER_HOUR);
            points.push(RatePoint {
                at_ms: current.at_ms,
                percent_per_hour: per_hour,
            });
        }
        RateSeries {
            step_ms: STEP_MS,
            window_ms: WINDOW_MS,
            points,
        }
    }

    /// The newest measured rate, if the window is long enough to have one.
    pub fn current(&self) -> Option<f32> {
        self.series()
            .points
            .last()
            .map(|point| point.percent_per_hour)
    }
}

#[derive(Debug, Default)]
pub struct DrainRing {
    readings: VecDeque<Reading>,
}

impl DrainRing {
    pub fn reset(&mut self) {
        self.readings.clear();
    }

    pub fn push(&mut self, state: &ChargeState, flow: ChargeFlow) {
        if state.ac_online
            || state.charging
            || matches!(state.windows_code, Some(6..=9))
            || !state.percent_known
            || state.percent > 100
            || flow != ChargeFlow::Discharging
        {
            self.reset();
            return;
        }
        let at_ms = state.read_at_ms;
        if let Some(last) = self.readings.back() {
            if at_ms <= last.at_ms || at_ms - last.at_ms > GAP_MS {
                self.reset();
            } else if at_ms - last.at_ms < STEP_MS {
                return;
            }
        }
        self.readings.push_back(Reading {
            at_ms,
            percent: state.percent,
        });
        let cutoff = at_ms.saturating_sub(WINDOW_MS);
        while self
            .readings
            .get(1)
            .is_some_and(|reading| reading.at_ms <= cutoff)
        {
            self.readings.pop_front();
        }
    }

    /// When the window currently collecting started, so the app can say how
    /// far into it the service is instead of showing an unexplained blank.
    pub fn collecting_since_ms(&self) -> Option<u64> {
        self.readings.front().map(|reading| reading.at_ms)
    }

    pub fn current(&self, now_ms: u64, minutes: u8) -> Option<f32> {
        if !DRAIN_WINDOWS_MINUTES.contains(&minutes) {
            return None;
        }
        let last = self.readings.back()?;
        if now_ms < last.at_ms || now_ms - last.at_ms > GAP_MS {
            return None;
        }
        let span_ms = u64::from(minutes) * 60_000;
        let cutoff = last.at_ms.checked_sub(span_ms)?;
        let before = self
            .readings
            .iter()
            .rev()
            .find(|reading| reading.at_ms <= cutoff)?;
        let after = self
            .readings
            .iter()
            .find(|reading| reading.at_ms >= cutoff)?;
        let base = if before.at_ms == after.at_ms {
            f64::from(before.percent)
        } else {
            let fraction = (cutoff - before.at_ms) as f64 / (after.at_ms - before.at_ms) as f64;
            f64::from(before.percent)
                + (f64::from(after.percent) - f64::from(before.percent)) * fraction
        };
        Some(((f64::from(last.percent) - base) * 3_600_000.0 / span_ms as f64) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::charge::ChargeState;
    use crate::charging::ChargeFlow;

    fn drain_sample(at_ms: u64, percent: u8) -> ChargeState {
        let mut state = ChargeState::unknown(at_ms);
        state.percent = percent;
        state.percent_known = true;
        state.discharging = true;
        state
    }

    fn fill_drain(ring: &mut DrainRing, base: u64, span: u64) {
        for elapsed in (0..=span).step_by(STEP_MS as usize) {
            ring.push(
                &drain_sample(base + elapsed, 90 - (elapsed / 60_000) as u8),
                ChargeFlow::Discharging,
            );
        }
    }

    #[test]
    fn drain_requires_the_full_selected_window_and_keeps_its_sign() {
        for minutes in [3, 5, 10, 15] {
            let mut ring = DrainRing::default();
            let span = u64::from(minutes) * 60_000;
            fill_drain(&mut ring, 1_000, span - STEP_MS);
            assert_eq!(ring.current(1_000 + span - STEP_MS, minutes), None);
            ring.push(
                &drain_sample(1_000 + span, 90 - minutes),
                ChargeFlow::Discharging,
            );
            assert_eq!(ring.current(1_000 + span, minutes), Some(-60.0));
            assert_eq!(
                ring.current(1_000 + span + crate::charging::GAP_MS + 1, minutes),
                None
            );
            assert_eq!(ring.current(999 + span, minutes), None);
        }
        let mut ring = DrainRing::default();
        for elapsed in (0..=180_000).step_by(STEP_MS as usize) {
            ring.push(
                &drain_sample(1_000 + elapsed, 50 + (elapsed / 60_000) as u8),
                ChargeFlow::Discharging,
            );
        }
        assert_eq!(ring.current(181_000, 3), Some(60.0));
    }

    #[test]
    fn drain_reports_the_oldest_reading_as_the_collecting_start() {
        let mut ring = DrainRing::default();
        assert_eq!(ring.collecting_since_ms(), None);
        fill_drain(&mut ring, 1_000, 120_000);
        assert_eq!(ring.collecting_since_ms(), Some(1_000));
        ring.reset();
        assert_eq!(ring.collecting_since_ms(), None);
        eprintln!("drain collecting-since 1000ms after two minutes, None when reset");
    }

    #[test]
    fn drain_resets_on_ac_charging_unknown_invalid_and_clock_gaps() {
        for transition in 0..9 {
            let mut ring = DrainRing::default();
            fill_drain(&mut ring, 1_000, 180_000);
            assert!(ring.current(181_000, 3).is_some());
            let mut state = drain_sample(186_000, 87);
            let mut flow = ChargeFlow::Discharging;
            match transition {
                0 => state.ac_online = true,
                1 => state.charging = true,
                2 => state.percent_known = false,
                3 => state.percent = 101,
                4 => flow = ChargeFlow::Unknown,
                5 => flow = ChargeFlow::Charging,
                6 => state.read_at_ms += crate::charging::GAP_MS,
                7 => state.read_at_ms = 1_000,
                8 => state.windows_code = Some(6),
                _ => unreachable!(),
            }
            ring.push(&state, flow);
            assert_eq!(
                ring.current(state.read_at_ms, 3),
                None,
                "transition {transition}"
            );
        }
    }

    #[test]
    fn drain_interpolates_a_contiguous_full_window_and_bounds_retention() {
        let mut ring = DrainRing::default();
        for step in 0..=200 {
            ring.push(
                &drain_sample(1_000 + step * 7_000, 90 - (step / 10) as u8),
                ChargeFlow::Discharging,
            );
        }
        assert!(ring.current(1_401_000, 15).is_some());
        assert!(ring.readings.len() <= MAX_POINTS);
        assert_eq!(ring.current(1_401_000, 4), None);
        ring.reset();
        assert_eq!(ring.current(1_401_000, 3), None);
    }

    fn fill(ring: &mut RateRing, from: u8, to: u8, step_percent: i16, step_ms: u64) {
        let mut percent = from as i16;
        let mut at = 1_700_000_000_000u64;
        while percent != to as i16 + 1 {
            ring.push(at, percent.clamp(0, 100) as u8, true);
            percent += step_percent;
            at += step_ms;
        }
        let _ = from;
    }

    #[test]
    fn one_point_per_step_and_never_from_a_future_stamp() {
        let mut ring = RateRing::new();
        ring.push(10_000, 50, true);
        ring.push(12_000, 50, true); // inside the step: dropped
        ring.push(10_500, 50, true); // older than the last: dropped
        ring.push(15_000, 51, true);
        assert_eq!(ring.len(), 2);
    }

    #[test]
    fn unknown_percent_is_not_a_reading() {
        let mut ring = RateRing::new();
        ring.push(1_000, 0, false);
        assert!(ring.is_empty());
    }

    #[test]
    fn one_percent_every_five_minutes_reads_twelve_percent_an_hour() {
        let mut ring = RateRing::new();
        let base = 1_700_000_000_000u64;
        for step in 0..=120u64 {
            let minutes = step as f32 * 0.5;
            let percent = 50 + (minutes / 5.0) as u8;
            ring.push(base + step * 30_000, percent, true);
        }
        let series = ring.series();
        assert!(!series.points.is_empty());
        let last = series.points.last().unwrap().percent_per_hour;
        assert!((last - 12.0).abs() < 0.001, "last slope was {last}");
    }

    #[test]
    fn a_falling_pack_reads_negative() {
        let mut ring = RateRing::new();
        let base = 1_700_000_000_000u64;
        for step in 0..=120u64 {
            let minutes = step as f32 * 0.5;
            let percent = 90 - (minutes / 5.0) as u8;
            ring.push(base + step * 30_000, percent, true);
        }
        let current = ring.current().expect("a slope over a minute");
        assert!(current < 0.0, "current was {current}");
    }

    #[test]
    fn too_short_a_span_produces_no_point() {
        let mut ring = RateRing::new();
        ring.push(1_000, 50, true);
        ring.push(6_000, 51, true);
        ring.push(11_000, 52, true);
        assert!(ring.series().points.is_empty());
        assert!(ring.current().is_none());
    }

    #[test]
    fn the_window_drops_readings_older_than_fifteen_minutes() {
        let mut ring = RateRing::new();
        let base = 1_700_000_000_000u64;
        for step in 0..=400u64 {
            ring.push(base + step * 5_000, 50, true);
        }
        let oldest = ring.readings.front().unwrap().at_ms;
        assert!(base + 400 * 5_000 - oldest <= WINDOW_MS);
        assert!(ring.len() <= MAX_POINTS);
    }

    #[test]
    fn a_suspend_gap_does_not_become_a_rate() {
        let mut ring = RateRing::new();
        ring.push(0, 50, true);
        ring.push(30 * 60_000, 80, true);
        // The span across the gap is outside the slope window, so the second
        // reading measures against itself and yields nothing.
        assert!(ring.series().points.is_empty());
        let _ = fill;
    }
}
