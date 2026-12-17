use super::*;

#[test]
fn visualizations_start_empty_overlap_and_finish_within_one_deadline() {
    let now = Instant::now();
    for beat in [
        BATTERY,
        HEALTH,
        DETAILS,
        USAGE,
        USAGE.stagger(4, 4, 50),
        RATE,
        ROUTINE,
        ROUTINE.stagger(6, 6, 45),
    ] {
        assert!(beat.delay + beat.duration <= APPEAR);
        assert_eq!(
            Entrance::new(now, now + beat.delay, false).fraction(beat),
            0.0
        );
        let mut previous = 0.0;
        for ms in 0..=1800 {
            let value = Entrance::new(now, now + Duration::from_millis(ms), false).fraction(beat);
            assert!(value >= previous && (0.0..=1.0).contains(&value));
            previous = value;
        }
        assert_eq!(previous, 1.0);
        assert_eq!(Entrance::new(now, now, true).fraction(beat), 1.0);
        assert_eq!(Entrance::default().fraction(beat), 1.0);
    }
    let partial = Entrance::new(now, now + Duration::from_millis(500), false);
    assert!(partial.fraction(USAGE) > partial.fraction(USAGE.stagger(4, 4, 50)));
}

#[test]
fn values_retarget_continuously_without_restarting_or_inventing_unknowns() {
    let mut value = Value::default();
    assert_eq!(value.sample(None, 0.0), None);
    assert_eq!(value.sample(Some(80.0), 0.0), Some(0.0));
    assert_eq!(value.sample(Some(80.0), 0.5), Some(40.0));
    assert_eq!(value.sample(Some(90.0), 0.5), Some(40.0));
    assert_eq!(value.sample(Some(90.0), 0.75), Some(65.0));
    assert_eq!(value.sample(Some(20.0), 0.75), Some(65.0));
    assert_eq!(value.sample(Some(20.0), 1.0), Some(20.0));
    assert_eq!(value.sample(Some(55.0), 1.0), Some(55.0));
    assert_eq!(value.sample(None, 0.5), None);
    assert_eq!(value.sample(Some(f32::NAN), 0.5), None);
    assert_eq!(value.sample(Some(73.0), 1.0), Some(73.0));
}

#[test]
fn approved_curves_are_monotone_bounded_and_settle_exactly() {
    for curve in [APPEARANCE, FADE, REPOSITION, [0.25, 0.1, 0.25, 1.0]] {
        let mut previous = 0.0;
        for step in 0..=1000 {
            let (value, velocity) = bezier(step as f32 / 1000.0, curve);
            assert!(value >= previous && (0.0..=1.0).contains(&value));
            assert!(velocity.is_finite() && velocity >= 0.0);
            previous = value;
        }
        assert_eq!(bezier(1.0, curve), (1.0, 0.0));
    }
    assert!((bezier(0.5, [0.25, 0.1, 0.25, 1.0]).0 - 0.8024034).abs() < 0.00001);
    assert!((bezier(0.5, FADE).0 - 0.7755613).abs() < 0.00001);
    for slope in [0.0, 0.4, 1.0, 10.0, 1000.0] {
        assert!((progress(0.0, slope).1 - slope).abs() < 0.0001);
        let mut previous = 0.0;
        for step in 0..=1000 {
            let value = progress(step as f32 / 1000.0, slope).0;
            assert!(value >= previous && (0.0..=1.0).contains(&value));
            previous = value;
        }
    }
}
