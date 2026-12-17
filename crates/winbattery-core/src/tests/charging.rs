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
