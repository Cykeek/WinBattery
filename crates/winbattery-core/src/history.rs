//! The daily charging record.
//!
//! The service is the only writer. Every number here comes from a reading the
//! worker took, attributed to the local day it happened in. A day the service
//! did not run is absent rather than zero: "not recorded" and "nothing
//! happened" are different claims and the card must be able to tell them
//! apart.

use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;
/// What the card shows. The file keeps more, so a longer view needs no migration.
pub const SHOW_DAYS: usize = 7;
pub const MAX_DAYS: usize = 90;
/// A tick that jumps further than this lost readings (suspend, a busy worker).
/// The jump is not attributed: it would be a guess dressed as a measurement.
pub const MAX_STEP_PERCENT: i16 = 2;
/// Time is only attributed up to this much per tick, for the same reason.
pub const MAX_STEP_MS: u64 = 5 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayBucket {
    /// Local calendar day, `YYYY-MM-DD`.
    pub day: String,
    /// Percentage points gained while charging and lost while discharging.
    #[serde(default)]
    pub charged: f32,
    #[serde(default)]
    pub discharged: f32,
    #[serde(default)]
    pub ac_ms: u64,
    #[serde(default)]
    pub bat_ms: u64,
    #[serde(default)]
    pub min: u8,
    #[serde(default)]
    pub max: u8,
    #[serde(default)]
    pub samples: u32,
}

impl DayBucket {
    fn new(day: &str) -> Self {
        Self {
            day: day.to_string(),
            charged: 0.0,
            discharged: 0.0,
            ac_ms: 0,
            bat_ms: 0,
            min: 0,
            max: 0,
            samples: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Reading {
    pub at_ms: u64,
    pub percent: u8,
    pub percent_known: bool,
    pub ac_online: bool,
    pub charging: bool,
    pub discharging: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct History {
    pub version: u32,
    pub days: Vec<DayBucket>,
    /// When a previous record failed its seal. Carried forward, sealed with
    /// everything else, so the warning survives the recovery instead of being
    /// erased by it.
    #[serde(default)]
    pub incident_at_ms: u64,
    #[serde(default)]
    cursor_ms: u64,
    #[serde(default)]
    cursor_percent: u8,
    #[serde(default)]
    cursor_day: String,
}

impl Default for History {
    fn default() -> Self {
        Self {
            version: VERSION,
            days: Vec::new(),
            incident_at_ms: 0,
            cursor_ms: 0,
            cursor_percent: 0,
            cursor_day: String::new(),
        }
    }
}

impl History {
    pub fn new() -> Self {
        Self::default()
    }

    /// One tick. `day` is the local calendar day the reading belongs to; the
    /// core never reads a clock or a time zone, so the attribution is testable.
    pub fn record(&mut self, day: &str, reading: Reading) {
        let Reading {
            at_ms,
            percent,
            percent_known,
            ac_online,
            charging,
            discharging,
        } = reading;
        let same_day = self.cursor_day == day && self.cursor_ms > 0;
        let elapsed = if same_day && at_ms > self.cursor_ms {
            (at_ms - self.cursor_ms).min(MAX_STEP_MS)
        } else {
            0
        };
        let delta = if percent_known && same_day && elapsed > 0 {
            percent as i16 - self.cursor_percent as i16
        } else {
            0
        };

        if self.days.iter().all(|bucket| bucket.day != day) {
            self.days.push(DayBucket::new(day));
            self.days.sort_by(|left, right| left.day.cmp(&right.day));
            while self.days.len() > MAX_DAYS {
                self.days.remove(0);
            }
        }

        if let Some(index) = self.days.iter().position(|bucket| bucket.day == day) {
            let bucket = &mut self.days[index];
            if elapsed > 0 {
                if ac_online {
                    bucket.ac_ms += elapsed;
                } else {
                    bucket.bat_ms += elapsed;
                }
            }

            if percent_known {
                if delta.abs() <= MAX_STEP_PERCENT {
                    if charging && delta > 0 {
                        bucket.charged += delta as f32;
                    } else if discharging && delta < 0 {
                        bucket.discharged += (-delta) as f32;
                    }
                }
                if bucket.samples == 0 {
                    bucket.min = percent;
                    bucket.max = percent;
                } else {
                    bucket.min = bucket.min.min(percent);
                    bucket.max = bucket.max.max(percent);
                }
            }
            bucket.samples += 1;
        }

        if percent_known {
            self.cursor_percent = percent;
        }
        self.cursor_ms = at_ms;
        self.cursor_day = day.to_string();
    }

    /// The rows the card draws: one per calendar day ending at `today`,
    /// oldest first. A day the service did not run comes back with zero
    /// samples, so the card can show a gap instead of a zero bar.
    pub fn window(&self, today: &str, days: usize) -> Vec<DayBucket> {
        (0..days)
            .map(|offset| {
                let delta = offset as i32 - (days as i32 - 1);
                let day = shift_day(today, delta).unwrap_or_else(|| today.to_string());
                self.today(&day)
                    .cloned()
                    .unwrap_or_else(|| DayBucket::new(&day))
            })
            .collect()
    }

    pub fn today(&self, day: &str) -> Option<&DayBucket> {
        self.days.iter().find(|bucket| bucket.day == day)
    }
}

fn parse_day(day: &str) -> Option<(i64, u32, u32)> {
    let mut parts = day.split('-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let date = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((year, month, date))
}

/// Days since 1970-01-01: the calendar arithmetic, without a dependency.
/// Howard Hinnant's civil-date algorithm, valid for every day the record can
/// hold and tested below against known dates.
fn days_from_civil(year: i64, month: u32, date: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = (year - era * 400) as u64;
    let month_prime = ((month + 9) % 12) as u64;
    let day_of_year = (153 * month_prime + 2) / 5 + date as u64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era as i64 - 719_468
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = (days - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let date = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, date)
}

/// The local day `delta` days away from `day`, for laying out the card.
pub fn shift_day(day: &str, delta: i32) -> Option<String> {
    let (year, month, date) = parse_day(day)?;
    let (year, month, date) = civil_from_days(days_from_civil(year, month, date) + delta as i64);
    Some(format!("{year:04}-{month:02}-{date:02}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: &str = "2026-12-01";

    fn tick(
        history: &mut History,
        at_ms: u64,
        percent: u8,
        ac: bool,
        charging: bool,
        discharging: bool,
    ) {
        history.record(
            DAY,
            Reading {
                at_ms,
                percent,
                percent_known: true,
                ac_online: ac,
                charging,
                discharging,
            },
        );
    }

    #[test]
    fn the_first_reading_is_a_baseline_not_a_charge() {
        let mut history = History::new();
        tick(&mut history, 1_000, 80, true, true, false);
        let today = history.today(DAY).unwrap();
        assert_eq!(today.charged, 0.0);
        assert_eq!(today.samples, 1);
        assert_eq!(today.min, 80);
        assert_eq!(today.max, 80);
    }

    #[test]
    fn a_risen_percent_while_charging_counts_as_charged() {
        let mut history = History::new();
        tick(&mut history, 1_000, 80, true, true, false);
        tick(&mut history, 61_000, 81, true, true, false);
        tick(&mut history, 121_000, 82, true, true, false);
        let today = history.today(DAY).unwrap();
        assert_eq!(today.charged, 2.0);
        assert_eq!(today.discharged, 0.0);
        assert_eq!(today.max, 82);
    }

    #[test]
    fn a_fall_while_discharging_counts_as_discharged() {
        let mut history = History::new();
        tick(&mut history, 1_000, 80, false, false, true);
        tick(&mut history, 61_000, 79, false, false, true);
        tick(&mut history, 121_000, 78, false, false, true);
        let today = history.today(DAY).unwrap();
        assert_eq!(today.discharged, 2.0);
        assert_eq!(today.charged, 0.0);
        assert_eq!(today.min, 78);
        assert_eq!(today.bat_ms, 120_000);
    }

    #[test]
    fn a_jump_further_than_two_points_is_not_attributed() {
        let mut history = History::new();
        tick(&mut history, 1_000, 50, true, true, false);
        tick(&mut history, 6_000, 90, true, true, false);
        let today = history.today(DAY).unwrap();
        assert_eq!(today.charged, 0.0, "a 40 point jump is a gap, not a charge");
    }

    #[test]
    fn a_rise_while_held_is_not_a_charge() {
        let mut history = History::new();
        tick(&mut history, 1_000, 80, true, false, false);
        tick(&mut history, 61_000, 81, true, false, false);
        let today = history.today(DAY).unwrap();
        assert_eq!(today.charged, 0.0);
        assert_eq!(today.ac_ms, 60_000);
    }

    #[test]
    fn a_new_day_starts_its_own_bucket_and_no_time_carries_over() {
        let mut history = History::new();
        tick(&mut history, 1_000, 80, true, true, false);
        history.record(
            "2026-12-02",
            Reading {
                at_ms: 86_400_000,
                percent: 81,
                percent_known: true,
                ac_online: true,
                charging: true,
                discharging: false,
            },
        );
        assert_eq!(history.days.len(), 2);
        let first = history.today(DAY).unwrap();
        let second = history.today("2026-12-02").unwrap();
        assert_eq!(first.charged, 0.0);
        assert_eq!(
            second.charged, 0.0,
            "the first reading of a day is a baseline"
        );
        assert_eq!(second.ac_ms, 0);
    }

    #[test]
    fn ninety_days_is_the_ceiling() {
        let mut history = History::new();
        for day in 1..=120 {
            let name = format!("2026-{:02}-{:02}", 1 + (day - 1) / 28, 1 + (day - 1) % 28);
            history.record(
                &name,
                Reading {
                    at_ms: day as u64 * 1_000,
                    percent: 50,
                    percent_known: true,
                    ac_online: true,
                    charging: true,
                    discharging: false,
                },
            );
        }
        assert_eq!(history.days.len(), MAX_DAYS);
    }

    #[test]
    fn the_window_is_the_last_seven_days_ending_today() {
        let mut history = History::new();
        for day in 1..=10 {
            let name = format!("2026-12-{day:02}");
            history.record(
                &name,
                Reading {
                    at_ms: day as u64 * 1_000,
                    percent: 50,
                    percent_known: true,
                    ac_online: true,
                    charging: true,
                    discharging: false,
                },
            );
        }
        let window = history.window("2026-12-10", SHOW_DAYS);
        assert_eq!(window.len(), SHOW_DAYS);
        assert_eq!(window.last().unwrap().day, "2026-12-10");
        assert_eq!(window.first().unwrap().day, "2026-12-04");
    }

    #[test]
    fn an_unknown_percent_still_records_time_but_no_energy() {
        let mut history = History::new();
        let unknown = |at_ms| Reading {
            at_ms,
            percent: 0,
            percent_known: false,
            ac_online: true,
            charging: true,
            discharging: false,
        };
        history.record(DAY, unknown(1_000));
        history.record(DAY, unknown(61_000));
        let today = history.today(DAY).unwrap();
        assert_eq!(today.ac_ms, 60_000);
        assert_eq!(today.charged, 0.0);
        assert_eq!(today.samples, 2);
    }

    #[test]
    fn the_epoch_is_day_zero() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }

    #[test]
    fn a_known_day_matches_the_calendar() {
        assert_eq!(days_from_civil(2026, 12, 1), 20_788);
        assert_eq!(shift_day("2026-12-01", 1).unwrap(), "2026-12-02");
        assert_eq!(shift_day("2026-12-01", -1).unwrap(), "2026-11-30");
    }

    #[test]
    fn month_year_and_leap_day_boundaries() {
        assert_eq!(shift_day("2024-02-28", 1).unwrap(), "2024-02-29");
        assert_eq!(shift_day("2024-02-29", 1).unwrap(), "2024-03-01");
        assert_eq!(shift_day("2025-02-28", 1).unwrap(), "2025-03-01");
        assert_eq!(shift_day("2026-01-01", -1).unwrap(), "2025-12-31");
        assert_eq!(shift_day("2024-12-31", 1).unwrap(), "2025-01-01");
    }

    #[test]
    fn a_window_ends_today_and_marks_the_days_without_readings() {
        let mut history = History::new();
        history.record(
            "2026-12-01",
            Reading {
                at_ms: 1_000,
                percent: 50,
                percent_known: true,
                ac_online: true,
                charging: true,
                discharging: false,
            },
        );
        let window = history.window("2026-12-02", 7);
        assert_eq!(window.len(), 7);
        assert_eq!(window.first().unwrap().day, "2026-11-26");
        assert_eq!(window.last().unwrap().day, "2026-12-02");
        assert_eq!(window.last().unwrap().samples, 0);
        assert_eq!(window[5].day, "2026-12-01");
        assert_eq!(window[5].samples, 1);
    }
}
