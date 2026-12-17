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
    ring.push(12_000, 50, true);
    ring.push(10_500, 50, true);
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

    assert!(ring.series().points.is_empty());
    let _ = fill;
}
