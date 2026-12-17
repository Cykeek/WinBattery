use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

pub const STEP_MS: u64 = 5_000;
pub const WINDOW_MS: u64 = 15 * 60 * 1000;

pub const SLOPE_SPAN_MS: u64 = 10 * 60_000;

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

    pub fn current(&self) -> Option<f32> {
        self.series()
            .points
            .last()
            .map(|point| point.percent_per_hour)
    }
}

#[cfg(test)]
#[path = "tests/rate.rs"]
mod tests;
