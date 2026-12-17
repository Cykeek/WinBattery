use serde::{Deserialize, Serialize};

pub const VERSION: u32 = 1;

pub const SHOW_DAYS: usize = 7;
pub const MAX_DAYS: usize = 90;

pub const MAX_STEP_PERCENT: i16 = 2;

pub const MAX_STEP_MS: u64 = 5 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayBucket {
    pub day: String,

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

pub fn shift_day(day: &str, delta: i32) -> Option<String> {
    let (year, month, date) = parse_day(day)?;
    let (year, month, date) = civil_from_days(days_from_civil(year, month, date) + delta as i64);
    Some(format!("{year:04}-{month:02}-{date:02}"))
}

#[cfg(test)]
#[path = "tests/history.rs"]
mod tests;
