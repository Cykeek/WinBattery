//! Time-driven tick scheduling for the enforcement loop.
//!
//! The worker used to tick only when its command channel went quiet, so a
//! window that polled status every few seconds kept the channel busy and the
//! loop never reached its timeout: the state froze at whatever the service read
//! when it started, and the limit was never re-evaluated while the app was
//! open. A deadline that is independent of the channel removes that coupling.

use std::time::{Duration, Instant};

/// A fixed interval whose deadline only moves when a tick is taken.
#[derive(Debug, Clone)]
pub struct Ticker {
    interval: Duration,
    next: Instant,
}

impl Ticker {
    /// Start with a deadline one interval from now.
    pub fn new(interval: Duration, now: Instant) -> Self {
        Self {
            interval,
            next: now + interval,
        }
    }

    /// True when the deadline has passed; taking it moves the deadline on.
    ///
    /// The deadline advances from `now`, not from the previous deadline, so a
    /// late tick never queues a burst of catch-up ticks after the process was
    /// suspended.
    pub fn due(&mut self, now: Instant) -> bool {
        if now < self.next {
            return false;
        }
        self.next = now + self.interval;
        true
    }

    /// How long a blocking wait may sleep before the deadline is due.
    ///
    /// Never zero: a zero timeout would turn the wait into a spin.
    pub fn wait(&mut self, now: Instant) -> Duration {
        self.next
            .saturating_duration_since(now)
            .max(Duration::from_millis(1))
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }
}

#[cfg(test)]
mod tests {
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
        // The bug: the loop waited on the channel with a timeout, so a command
        // every few seconds reset the wait and the deadline never arrived.
        let now = clock();
        let mut ticker = Ticker::new(Duration::from_secs(5), now);
        let mut fired = 0;
        for second in 0..=20 {
            // A command arrives every second, and the loop re-checks the clock
            // after each one.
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
}
