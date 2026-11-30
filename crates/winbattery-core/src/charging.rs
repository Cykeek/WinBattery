use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// A gap larger than this means the machine slept or the worker was late.
/// The trend restarts instead of reading the gap as a rise.
pub const GAP_MS: u64 = 15_000;
/// How far back a slope is measured. Percent is quantised, so a short window
/// cannot separate a real charge from rounding noise.
pub const WINDOW_MS: u64 = 5 * 60 * 1000;
pub const MIN_SPAN_MS: u64 = 3 * 60 * 1000;
pub const MIN_POINTS: usize = 6;
pub const MAX_POINTS: usize = 96;
/// Percent per hour that counts as a real charge (or discharge).
pub const RISE_PERCENT_PER_HOUR: f32 = 0.8;
pub const FLAT_PERCENT_PER_HOUR: f32 = 0.5;
/// Two consecutive evaluations before the trend may overrule the firmware bit.
pub const HYSTERESIS: u8 = 2;
/// A pack that reads full, reports charging, and is flat is topped up, not
/// charging. Three flat evaluations are enough to say so.
pub const FULL_PERCENT: u8 = 99;
pub const FULL_FLAT_SAMPLES: u8 = 3;

/// What the pack is doing, as the service can prove it.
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

/// One reason the service believes what it believes. Ordered strongest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Signal {
    FirmwareCharging,
    WindowsCharging {
        code: u16,
    },
    CapacityRising {
        percent_per_hour: f32,
    },
    FirmwareDischarging,
    WindowsDischarging {
        code: u16,
    },
    CapacityFalling {
        percent_per_hour: f32,
    },
    CapacityFlat,
    AdapterPresent,
    /// The two reporters disagree: Windows says one thing, the firmware bit
    /// another. Recorded rather than averaged.
    WindowsDisagrees {
        code: u16,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChargingReport {
    pub flow: ChargeFlow,
    /// How sure the report is of the flow it names, not how sure it is that the
    /// pack is charging: a flat measured trend under a confirmed inhibit is a
    /// strong "not charging", so it counts as Medium, while a single voice
    /// (the adapter, or the bit on its own) stays Low.
    pub confidence: Confidence,
    pub evidence: Vec<Signal>,
    pub trend_percent_per_hour: Option<f32>,
    pub window_ms: u64,
    /// The firmware was asked to stop and the pack is charging anyway.
    pub contradicted: bool,
    /// The trend was reset this tick (suspend, mode change, adapter change).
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

/// Everything one tick knows about the pack.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub at_ms: u64,
    pub percent: u8,
    pub percent_known: bool,
    pub ac_online: bool,
    pub charging: bool,
    pub discharging: bool,
    /// Remaining capacity in the unit the battery class reports (mWh or mAh).
    pub remaining_mwh: Option<u32>,
    pub full_mwh: Option<u32>,
    pub windows_code: Option<u16>,
    /// The firmware mode was read back as `inhibit`.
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

/// The one place a flow is decided. Three signals, in order: the firmware bit,
/// the measured trend, then the adapter. Nothing infers charging from the
/// adapter alone.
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

    /// Called after a write or whenever the mode is re-read: a slope measured
    /// before the prohibit must not be used to accuse the firmware after it.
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
        // A full, flat pack that still reports the bit is topped up. Keeping
        // the bit would let a stuck flag claim a charge that is not happening.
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
mod tests {
    use super::*;

    fn sample(at_ms: u64, percent: u8, ac: bool, charging: bool, remaining: Option<u32>) -> Sample {
        Sample {
            at_ms,
            percent,
            percent_known: true,
            ac_online: ac,
            charging,
            discharging: false,
            remaining_mwh: remaining,
            full_mwh: Some(60_000),
            windows_code: Some(2),
            inhibit_confirmed: false,
        }
    }

    fn feed_flat(
        detector: &mut ChargingDetector,
        samples: u64,
        percent: u8,
        charging: bool,
    ) -> ChargingReport {
        let mut report = ChargingReport::default();
        for i in 0..samples {
            report = detector.sample(&sample(i * 5_000, percent, true, charging, Some(60_000)));
        }
        report
    }

    #[test]
    fn the_firmware_bit_is_immediate() {
        let mut detector = ChargingDetector::new();
        let report = detector.sample(&sample(0, 50, true, true, Some(30_000)));
        assert_eq!(report.flow, ChargeFlow::Charging);
        assert_eq!(report.confidence, Confidence::High);
        assert!(report.evidence.contains(&Signal::FirmwareCharging));
    }

    #[test]
    fn a_rising_charge_catches_a_lying_bit() {
        let mut detector = ChargingDetector::new();
        let mut report = ChargingReport::default();
        for i in 0..45 {
            // 1 mWh every 5 s is 1.2 %/h of a 60 Wh pack.
            let remaining = 30_000 + i as u32;
            report = detector.sample(&sample(i * 5_000, 50, true, false, Some(remaining)));
        }
        assert_eq!(report.flow, ChargeFlow::Charging);
        assert_eq!(report.confidence, Confidence::Medium);
        assert!(
            report
                .evidence
                .iter()
                .any(|signal| matches!(signal, Signal::CapacityRising { .. }))
        );
    }

    #[test]
    fn a_suspend_gap_is_not_a_rise() {
        let mut detector = ChargingDetector::new();
        for i in 0..20 {
            detector.sample(&sample(i * 5_000, 50, true, false, Some(30_000 + i as u32)));
        }
        let report = detector.sample(&sample(20 * 5_000 + 60_000, 50, true, false, Some(30_030)));
        assert_eq!(report.flow, ChargeFlow::Held);
        assert!(report.trend_gap);
        assert!(
            !report
                .evidence
                .iter()
                .any(|signal| matches!(signal, Signal::CapacityRising { .. }))
        );
    }

    #[test]
    fn a_full_flat_pack_is_topped_up_not_charging() {
        let mut detector = ChargingDetector::new();
        let report = feed_flat(&mut detector, 40, 100, true);
        assert_eq!(report.flow, ChargeFlow::Held);
        assert!(report.evidence.contains(&Signal::CapacityFlat));
        assert!(!report.contradicted);
    }

    #[test]
    fn adapter_present_and_quiet_is_held() {
        let mut detector = ChargingDetector::new();
        let report = feed_flat(&mut detector, 40, 80, false);
        assert_eq!(report.flow, ChargeFlow::Held);
        assert!(report.evidence.contains(&Signal::AdapterPresent));
        // Four minutes of measured flat is a second voice, not a guess.
        assert_eq!(report.confidence, Confidence::Medium);
    }

    #[test]
    fn one_voice_alone_is_low_confidence() {
        let mut detector = ChargingDetector::new();
        let report = detector.sample(&sample(0, 80, true, false, Some(48_000)));
        assert_eq!(report.flow, ChargeFlow::Held);
        assert_eq!(report.confidence, Confidence::Low);
    }

    #[test]
    fn a_charging_report_contradicts_only_a_confirmed_inhibit() {
        let mut detector = ChargingDetector::new();
        let mut sample = sample(0, 80, true, true, Some(48_000));
        sample.inhibit_confirmed = false;
        assert!(!detector.sample(&sample).contradicted);

        let mut detector = ChargingDetector::new();
        sample.inhibit_confirmed = true;
        assert!(detector.sample(&sample).contradicted);
    }

    #[test]
    fn a_mode_change_drops_the_stale_rise() {
        let mut detector = ChargingDetector::new();
        for i in 0..45 {
            detector.sample(&sample(i * 5_000, 50, true, false, Some(30_000 + i as u32)));
        }
        let mut held = sample(45 * 5_000, 50, true, false, Some(30_045));
        held.inhibit_confirmed = true;
        let report = detector.sample(&held);
        assert_eq!(report.flow, ChargeFlow::Held);
        assert!(report.trend_gap);
        assert!(
            !report
                .evidence
                .iter()
                .any(|signal| matches!(signal, Signal::CapacityRising { .. }))
        );
    }

    #[test]
    fn no_battery_reports_unknown_not_zero() {
        let mut detector = ChargingDetector::new();
        let mut sample = Sample {
            percent_known: false,
            percent: 0,
            remaining_mwh: None,
            ..sample(0, 0, false, false, None)
        };
        sample.ac_online = false;
        let report = detector.sample(&sample);
        assert_eq!(report.flow, ChargeFlow::Unknown);
        assert!(report.trend_percent_per_hour.is_none());
    }
}
