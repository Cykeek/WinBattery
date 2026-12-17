use super::*;

fn clock() -> Instant {
    Instant::now()
}

#[test]
fn a_tick_is_not_due_until_the_interval_has_passed() {
    let now = clock();
    let mut ticker = Ticker::new(Duration::from_secs(5), now);
    assert!(!ticker.due(now));
    assert!(!ticker.due(now + Duration::from_millis(4_999)));
    assert!(ticker.due(now + Duration::from_secs(5)));
}

#[test]
fn commands_do_not_starve_the_deadline() {
    let now = clock();
    let mut ticker = Ticker::new(Duration::from_secs(5), now);
    let mut fired = 0;
    for second in 0..=20 {
        let at = now + Duration::from_secs(second);
        if ticker.due(at) {
            fired += 1;
        }
    }
    assert_eq!(fired, 4, "a tick per five seconds across twenty seconds");
}

#[test]
fn a_late_tick_does_not_queue_catch_up_ticks() {
    let now = clock();
    let mut ticker = Ticker::new(Duration::from_secs(5), now);
    let late = now + Duration::from_secs(60);
    assert!(ticker.due(late));
    assert!(!ticker.due(late + Duration::from_millis(1)));
    assert_eq!(ticker.wait(late), Duration::from_secs(5));
}

#[test]
fn the_wait_is_never_zero() {
    let now = clock();
    let mut ticker = Ticker::new(Duration::from_secs(5), now);
    assert!(ticker.wait(now + Duration::from_secs(5)) >= Duration::from_millis(1));
}
