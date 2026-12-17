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
