//! The measured charge rate over the last quarter of an hour.
//!
//! Percent is quantised, so a single sample cannot show a rate: the value here
//! is a slope over a window of readings, and a window shorter than the minimum
//! span produces no point at all. A gap in the line is honest; a flat line
//! drawn through a gap would claim the pack was quiet while nobody was
//! looking.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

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

#[cfg(test)]
mod tests {
    use super::*;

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
