use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

pub const GAP_MS: u64 = 15_000;

pub const WINDOW_MS: u64 = 5 * 60 * 1000;
pub const MIN_SPAN_MS: u64 = 3 * 60 * 1000;
pub const MIN_POINTS: usize = 6;
pub const MAX_POINTS: usize = 96;

pub const RISE_PERCENT_PER_HOUR: f32 = 0.8;
pub const FLAT_PERCENT_PER_HOUR: f32 = 0.5;

pub const HYSTERESIS: u8 = 2;

pub const FULL_PERCENT: u8 = 99;
pub const FULL_FLAT_SAMPLES: u8 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChargeFlow {
    Charging,
    Held,
    Discharging,
    Idle,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Signal {
    FirmwareCharging,
    WindowsCharging { code: u16 },
    CapacityRising { percent_per_hour: f32 },
    FirmwareDischarging,
    WindowsDischarging { code: u16 },
    CapacityFalling { percent_per_hour: f32 },
    CapacityFlat,
    AdapterPresent,

    WindowsDisagrees { code: u16 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChargingReport {
    pub flow: ChargeFlow,

    pub confidence: Confidence,
    pub evidence: Vec<Signal>,
    pub trend_percent_per_hour: Option<f32>,
    pub window_ms: u64,

    pub contradicted: bool,

    pub trend_gap: bool,
    pub windows_code: Option<u16>,
    pub at_ms: u64,
}

impl Default for ChargingReport {
    fn default() -> Self {
        Self {
            flow: ChargeFlow::Unknown,
            confidence: Confidence::Low,
            evidence: Vec::new(),
            trend_percent_per_hour: None,
            window_ms: 0,
            contradicted: false,
            trend_gap: false,
            windows_code: None,
            at_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub at_ms: u64,
    pub percent: u8,
    pub percent_known: bool,
    pub ac_online: bool,
    pub charging: bool,
    pub discharging: bool,

    pub remaining_mwh: Option<u32>,
    pub full_mwh: Option<u32>,
    pub windows_code: Option<u16>,

    pub inhibit_confirmed: bool,
}

#[derive(Debug, Clone, Copy)]
struct Point {
    at_ms: u64,
    value: u32,
}

#[derive(Debug, Default)]
struct Trend {
    points: VecDeque<Point>,
    gap: bool,
}

#[derive(Debug, Clone, Copy)]
struct TrendReading {
    percent_per_hour: f32,
    span_ms: u64,
}

impl Trend {
    fn observe(&mut self, at_ms: u64, value: u32, full: Option<u32>) -> Option<TrendReading> {
        if let Some(last) = self.points.back() {
            if at_ms <= last.at_ms || at_ms - last.at_ms > GAP_MS {
                self.points.clear();
                self.gap = true;
            }
        }
        self.points.push_back(Point { at_ms, value });
        while self.points.len() > MAX_POINTS {
            self.points.pop_front();
        }
        while let Some(front) = self.points.front() {
            if at_ms.saturating_sub(front.at_ms) > WINDOW_MS {
                self.points.pop_front();
            } else {
                break;
            }
        }

        let full = full.filter(|value| *value > 1_000)?;
        if self.points.len() < MIN_POINTS {
            return None;
        }
        let first = self.points.front()?;
        let span = at_ms.saturating_sub(first.at_ms);
        if span < MIN_SPAN_MS {
            return None;
        }

        let count = self.points.len() as f64;
        let mean_t = self.points.iter().map(|p| p.at_ms as f64).sum::<f64>() / count;
        let mean_v = self.points.iter().map(|p| p.value as f64).sum::<f64>() / count;
        let mut covariance = 0.0;
        let mut variance = 0.0;
        for point in &self.points {
            let dt = point.at_ms as f64 - mean_t;
            covariance += dt * (point.value as f64 - mean_v);
            variance += dt * dt;
        }
        if variance <= 0.0 {
            return None;
        }
        let per_ms = covariance / variance;
        let percent = per_ms * 3_600_000.0 / full as f64 * 100.0;
        Some(TrendReading {
            percent_per_hour: percent as f32,
            span_ms: span,
        })
    }

    fn take_gap(&mut self) -> bool {
        std::mem::take(&mut self.gap)
    }

    fn clear(&mut self) {
        self.points.clear();
    }
}

#[derive(Debug, Default)]
pub struct ChargingDetector {
    trend: Trend,
    rising: u8,
    falling: u8,
    flat_at_full: u8,
    last_ac: Option<bool>,
    last_inhibit: Option<bool>,
}

impl ChargingDetector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset_trend(&mut self) {
        self.trend.clear();
        self.rising = 0;
        self.falling = 0;
    }

    pub fn sample(&mut self, sample: &Sample) -> ChargingReport {
        let mut gap = false;
        if self.last_ac.is_some_and(|ac| ac != sample.ac_online)
            || self
                .last_inhibit
                .is_some_and(|mode| mode != sample.inhibit_confirmed)
        {
            self.reset_trend();
            gap = true;
        }
        self.last_ac = Some(sample.ac_online);
        self.last_inhibit = Some(sample.inhibit_confirmed);

        let full = sample.full_mwh.filter(|value| *value > 1_000).or_else(|| {
            if sample.percent_known && sample.percent > 0 && sample.percent <= 100 {
                sample.remaining_mwh.map(|remaining| {
                    ((remaining as u64 * 100) / sample.percent as u64).max(1) as u32
                })
            } else {
                None
            }
        });
        let reading = sample
            .remaining_mwh
            .and_then(|remaining| self.trend.observe(sample.at_ms, remaining, full));
        gap |= self.trend.take_gap();

        let per_hour = reading.map(|reading| reading.percent_per_hour);
        let rising_now = per_hour.is_some_and(|value| value >= RISE_PERCENT_PER_HOUR);
        let falling_now = per_hour.is_some_and(|value| value <= -RISE_PERCENT_PER_HOUR);
        let flat_now = per_hour.is_some_and(|value| value.abs() < RISE_PERCENT_PER_HOUR);

        if rising_now {
            self.rising = self.rising.saturating_add(1);
            self.falling = 0;
        } else if falling_now {
            self.falling = self.falling.saturating_add(1);
            self.rising = 0;
        } else {
            self.rising = 0;
            self.falling = 0;
        }
        let trend_charging = self.rising >= HYSTERESIS;
        let trend_discharging = self.falling >= HYSTERESIS;

        if sample.percent_known && sample.percent >= FULL_PERCENT && flat_now {
            self.flat_at_full = self.flat_at_full.saturating_add(1);
        } else {
            self.flat_at_full = 0;
        }

        let topped_up = sample.charging && self.flat_at_full >= FULL_FLAT_SAMPLES;

        let windows_charging = matches!(sample.windows_code, Some(6..=9));
        let windows_discharging = sample.windows_code == Some(1);
        let bit_charging = sample.charging && !topped_up;

        let flow = if bit_charging || trend_charging {
            ChargeFlow::Charging
        } else if sample.discharging || windows_discharging || trend_discharging {
            ChargeFlow::Discharging
        } else if sample.ac_online && sample.percent_known {
            ChargeFlow::Held
        } else if sample.ac_online {
            ChargeFlow::Unknown
        } else if sample.percent_known {
            ChargeFlow::Discharging
        } else {
            ChargeFlow::Unknown
        };

        let confidence = match flow {
            ChargeFlow::Charging if bit_charging => Confidence::High,
            ChargeFlow::Charging if trend_charging => Confidence::Medium,
            ChargeFlow::Held if flat_now => Confidence::Medium,
            ChargeFlow::Discharging if trend_discharging => Confidence::Medium,
            ChargeFlow::Discharging if sample.discharging && windows_discharging => {
                Confidence::Medium
            }
            _ => Confidence::Low,
        };

        let mut evidence = Vec::new();
        if sample.charging {
            evidence.push(Signal::FirmwareCharging);
        }
        if let Some(code) = sample.windows_code.filter(|_| windows_charging) {
            evidence.push(Signal::WindowsCharging { code });
        }
        if trend_charging {
            if let Some(value) = per_hour {
                evidence.push(Signal::CapacityRising {
                    percent_per_hour: round1(value),
                });
            }
        }
        if sample.discharging {
            evidence.push(Signal::FirmwareDischarging);
        }
        if let Some(code) = sample.windows_code.filter(|_| windows_discharging) {
            evidence.push(Signal::WindowsDischarging { code });
        }
        if trend_discharging {
            if let Some(value) = per_hour {
                evidence.push(Signal::CapacityFalling {
                    percent_per_hour: round1(value),
                });
            }
        }
        if flat_now {
            evidence.push(Signal::CapacityFlat);
        }
        if sample.ac_online {
            evidence.push(Signal::AdapterPresent);
        }
        if sample.windows_code.is_some() && windows_charging != sample.charging {
            evidence.push(Signal::WindowsDisagrees {
                code: sample.windows_code.unwrap_or(0),
            });
        }
        evidence.truncate(4);

        ChargingReport {
            flow,
            confidence,
            evidence,
            trend_percent_per_hour: per_hour.map(round1),
            window_ms: reading.map(|reading| reading.span_ms).unwrap_or(0),
            contradicted: sample.inhibit_confirmed && flow == ChargeFlow::Charging,
            trend_gap: gap,
            windows_code: sample.windows_code,
            at_ms: sample.at_ms,
        }
    }
}

fn round1(value: f32) -> f32 {
    (value * 10.0).round() / 10.0
}

#[cfg(test)]
#[path = "tests/charging.rs"]
mod tests;
