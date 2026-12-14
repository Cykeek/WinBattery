use std::time::{Duration, Instant};

pub(crate) const PROGRESS: Duration = Duration::from_millis(1200);
pub(crate) const REVEAL: Duration = Duration::from_millis(1000);
pub(crate) const APPEAR: Duration = Duration::from_millis(1800);
pub(crate) const NOTICE_ENTER: Duration = Duration::from_millis(1000);
pub(crate) const NOTICE_MOVE: Duration = Duration::from_millis(800);
pub(crate) const NOTICE_EXIT: Duration = Duration::from_millis(600);
pub(crate) const REDUCED: Duration = Duration::from_millis(120);
pub(crate) const APPEARANCE: [f32; 4] = [0.22, 1.0, 0.36, 1.0];
pub(crate) const FADE: [f32; 4] = [0.4, 0.0, 0.2, 1.0];
pub(crate) const REPOSITION: [f32; 4] = [0.25, 1.0, 0.5, 1.0];

#[derive(Clone, Copy)]
pub(crate) struct Beat {
    delay: Duration,
    duration: Duration,
}

pub(crate) const BATTERY: Beat = Beat::new(200, 1400);
pub(crate) const HEALTH: Beat = Beat::new(250, 1400);
pub(crate) const DETAILS: Beat = Beat::new(300, 600);
pub(crate) const USAGE: Beat = Beat::new(350, 1100);
pub(crate) const RATE: Beat = Beat::new(400, 1300);
pub(crate) const ROUTINE: Beat = Beat::new(450, 1080);

impl Beat {
    const fn new(delay: u64, duration: u64) -> Self {
        Self {
            delay: Duration::from_millis(delay),
            duration: Duration::from_millis(duration),
        }
    }

    pub(crate) fn stagger(self, index: usize, last: usize, step_ms: u64) -> Self {
        Self {
            delay: self.delay + Duration::from_millis(index.min(last) as u64 * step_ms),
            ..self
        }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Entrance {
    elapsed: Option<Duration>,
}

impl Entrance {
    pub(crate) fn new(started: Instant, now: Instant, reduced: bool) -> Self {
        Self {
            elapsed: (!reduced).then(|| now.saturating_duration_since(started)),
        }
    }

    pub(crate) fn fraction(self, beat: Beat) -> f32 {
        self.elapsed.map_or(1.0, |elapsed| {
            let t = elapsed.saturating_sub(beat.delay).as_secs_f32() / beat.duration.as_secs_f32();
            progress(t, 0.1).0
        })
    }
}

/// Presentation only. A new measurement retargets the painted value over the
/// remaining beat; unknown clears immediately, never becoming a measured zero.
#[derive(Default)]
pub(crate) struct Value {
    target: Option<f32>,
    from: f32,
    at: f32,
}

impl Value {
    pub(crate) fn sample(&mut self, target: Option<f32>, fraction: f32) -> Option<f32> {
        let target = target.filter(|value| value.is_finite());
        let fraction = fraction.clamp(0.0, 1.0);
        if fraction >= 1.0 || target.is_none() {
            self.target = target;
            self.from = target.unwrap_or(0.0);
            self.at = 0.0;
            return target;
        }
        if self.target != target {
            self.from = self.current(fraction).unwrap_or(0.0);
            self.at = if self.target.is_some() { fraction } else { 0.0 };
            self.target = target;
        }
        self.current(fraction)
    }

    fn current(&self, fraction: f32) -> Option<f32> {
        self.target.map(|target| {
            self.from
                + (target - self.from) * ((fraction - self.at) / (1.0 - self.at)).clamp(0.0, 1.0)
        })
    }
}

pub(crate) fn duration(normal: Duration, reduced: bool) -> Duration {
    if reduced { REDUCED } else { normal }
}

pub(crate) fn ease(t: f32, curve: [f32; 4], reduced: bool) -> f32 {
    if reduced {
        t.clamp(0.0, 1.0)
    } else {
        bezier(t, curve).0
    }
}

pub(crate) fn progress(t: f32, slope: f32) -> (f32, f32) {
    let x = if slope > 0.0 {
        0.25f32.min(0.9 / slope)
    } else {
        0.25
    };
    bezier(t, [x, slope * x, 0.25, 1.0])
}

fn bezier(t: f32, [x1, y1, x2, y2]: [f32; 4]) -> (f32, f32) {
    if t <= 0.0 {
        return (0.0, y1 / x1);
    }
    if t >= 1.0 {
        return (1.0, 0.0);
    }
    let (t, x1, y1, x2, y2) = (
        f64::from(t),
        f64::from(x1),
        f64::from(y1),
        f64::from(x2),
        f64::from(y2),
    );
    let component = |u: f64, a: f64, b: f64| {
        3.0 * (1.0 - u).powi(2) * u * a + 3.0 * (1.0 - u) * u * u * b + u.powi(3)
    };
    let derivative = |u: f64, a: f64, b: f64| {
        3.0 * (1.0 - u).powi(2) * a + 6.0 * (1.0 - u) * u * (b - a) + 3.0 * u * u * (1.0 - b)
    };
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..32 {
        let middle = (low + high) * 0.5;
        if component(middle, x1, x2) < t {
            low = middle;
        } else {
            high = middle;
        }
    }
    let u = (low + high) * 0.5;
    (
        component(u, y1, y2) as f32,
        (derivative(u, y1, y2) / derivative(u, x1, x2)) as f32,
    )
}

pub(crate) fn reduced_motion() -> bool {
    if cfg!(feature = "dev-logs") && crate::client::private_capture() {
        match std::env::var("BG_STARTUP_REDUCED_MOTION").as_deref() {
            Ok("1") => return true,
            Ok("0") => return false,
            _ => {}
        }
    }
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
    };
    let mut enabled = 0i32;
    let result = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut i32).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    result.is_err() || enabled == 0
}

#[cfg(test)]
mod tests {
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
                let value =
                    Entrance::new(now, now + Duration::from_millis(ms), false).fraction(beat);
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
}
