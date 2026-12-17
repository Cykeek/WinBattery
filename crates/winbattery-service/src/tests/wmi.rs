use super::*;

#[test]
fn query_deadline_is_shared_and_exhausted_budget_never_becomes_a_wait() {
    let now = std::time::Instant::now();
    let deadline = now + std::time::Duration::from_millis(200);
    assert_eq!(query_remaining_ms(deadline, now).unwrap(), 200);
    assert_eq!(
        query_remaining_ms(deadline, now + std::time::Duration::from_millis(150)).unwrap(),
        50
    );
    for at in [deadline, deadline + std::time::Duration::from_secs(1)] {
        assert!(matches!(
            query_remaining_ms(deadline, at),
            Err(WmiError::Limit)
        ));
    }
    assert!(matches!(
        query_remaining_ms(deadline, deadline - std::time::Duration::from_micros(500)),
        Err(WmiError::Limit)
    ));
}

#[test]
fn firmware_array_bounds_cannot_overflow_or_exceed_budget() {
    assert_eq!(array_length(0, 3).unwrap(), 4);
    assert_eq!(array_length(0, -1).unwrap(), 0);
    assert!(array_length(i32::MIN, i32::MAX).is_err());
    assert!(array_length(0, 4096).is_err());
    assert!(array_length(2, 0).is_err());
}
