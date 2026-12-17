use super::*;

fn state(percent: u8, ac_online: bool, discharging: bool, capacity: Option<u32>) -> ChargeState {
    let mut state = ChargeState::unknown(1_000);
    state.percent = percent;
    state.percent_known = true;
    state.ac_online = ac_online;
    state.discharging = discharging;
    state.full_charge_mwh = capacity;
    state
}

#[test]
fn drain_restarts_after_non_discharging_or_missing_readings() {
    for gap in [
        Some(state(95, true, false, Some(50_000))),
        Some(state(95, false, false, Some(50_000))),
        None,
        Some(ChargeState::unknown(1_000)),
    ] {
        let mut tracker = AppUsageTracker::new(0);
        tracker.sample_drain(Some(&state(100, false, true, Some(50_000))), None);
        tracker.sample_drain(gap.as_ref(), None);
        tracker.sample_drain(Some(&state(90, false, true, Some(50_000))), None);
        assert_eq!(tracker.drain_mwh, 0.0, "gap={gap:?}");
        tracker.sample_drain(Some(&state(89, false, true, Some(50_000))), None);
        assert_eq!(tracker.drain_mwh, 500.0, "gap={gap:?}");
    }
}

#[test]
fn discharge_is_split_across_the_window() {
    let mut tracker = AppUsageTracker::new(0);
    tracker.sample_drain(Some(&state(100, false, true, Some(50_000))), None);

    tracker.sample_drain(Some(&state(90, false, true, Some(50_000))), None);
    assert_eq!(tracker.drain_mwh, 5_000.0);
}

#[test]
fn capacity_from_health_stands_in_for_a_missing_read() {
    let mut tracker = AppUsageTracker::new(0);
    tracker.sample_drain(Some(&state(100, false, true, None)), Some(50_000));
    tracker.sample_drain(Some(&state(90, false, true, None)), Some(50_000));
    assert_eq!(tracker.drain_mwh, 5_000.0);
}

#[test]
fn charging_and_unknown_capacity_do_not_add_drain() {
    let mut tracker = AppUsageTracker::new(0);
    tracker.sample_drain(Some(&state(90, true, false, Some(50_000))), None);
    tracker.sample_drain(Some(&state(80, true, false, Some(50_000))), None);
    assert_eq!(tracker.drain_mwh, 0.0, "on AC nothing discharges");

    tracker.sample_drain(Some(&state(70, false, true, None)), None);
    tracker.sample_drain(Some(&state(60, false, true, None)), None);
    assert_eq!(tracker.drain_mwh, 0.0, "no capacity, no mWh conversion");
}

#[test]
fn empty_tracker_publishes_no_rows() {
    let tracker = AppUsageTracker::new(0);
    let usage = tracker.snapshot(60_000);
    assert!(usage.rows.is_empty());
    assert!(!usage.has_energy());
    assert!(usage.estimated);
}

#[test]
#[ignore = "touches the live process table; run explicitly"]
fn appusage_live_sampler_reads_real_cpu_time() {
    let mut tracker = AppUsageTracker::new(0);
    tracker.sample_processes();
    let first: u64 = tracker.cpu_ms.values().sum();
    std::thread::sleep(std::time::Duration::from_millis(400));
    tracker.sample_processes();
    let second: u64 = tracker.cpu_ms.values().sum();
    assert!(
        second >= first,
        "accumulated CPU time only grows: {first} -> {second}"
    );

    assert!(
        !tracker.cpu_ms.is_empty(),
        "the sampler must name live processes"
    );
    assert!(
        tracker.cpu_ms.keys().all(|name| name.ends_with(".exe")),
        "rows are exe base names: {:?}",
        tracker.cpu_ms.keys().take(5).collect::<Vec<_>>()
    );

    assert!(
        tracker
            .paths
            .values()
            .all(|path| path.ends_with(".exe") && path.len() > 4),
        "rows carry a real image path: {:?}",
        tracker.paths.values().take(3).collect::<Vec<_>>()
    );
}
