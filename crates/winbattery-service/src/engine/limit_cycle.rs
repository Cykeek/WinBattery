//! A scripted pack that drives the real engine, conflict tracker and detector.
//!
//! The service is one loop: read the pack, ask the engine, write the firmware,
//! read it back, sample the detector. This module rebuilds that loop around a
//! fake pack, so a whole evening of charging can be replayed in a test with the
//! real band, the real conflict tracker and the real charging detector deciding.

use winbattery_core::band::ChargeBand;
use winbattery_core::charge::{ChargeMode, ChargeState};
use winbattery_core::charging::{ChargeFlow, ChargingDetector, ChargingReport, Confidence, Sample};
use winbattery_core::policy::BiosPolicy;

use super::Engine;

const FULL_MWH: i64 = 50_000;
const TICK_MS: u64 = 5_000;
/// 1 percent in 30 s, the rate a gaming pack takes on a fast charger.
const CHARGE_MWH: i64 = 83;
/// 1 percent in 60 s while unplugged.
const DRAIN_MWH: i64 = 42;

#[derive(Clone, Copy)]
struct Reading {
    percent: u8,
    mode: ChargeMode,
    ac: bool,
    charging: bool,
    discharging: bool,
    windows: u16,
    remaining: u32,
}

impl Reading {
    fn state(self, at_ms: u64) -> ChargeState {
        ChargeState {
            mode: self.mode,
            percent: self.percent,
            percent_known: true,
            ac_online: self.ac,
            charging: self.charging,
            discharging: self.discharging,
            charge_rate_mw: None,
            remaining_seconds: None,
            battery_temperature_celsius: None,
            battery_temperature_read_at_ms: None,
            remaining_mwh: Some(self.remaining),
            full_charge_mwh: Some(FULL_MWH as u32),
            windows_code: Some(self.windows),
            bios: None,
            read_at_ms: at_ms,
        }
    }

    fn sample(self, at_ms: u64) -> Sample {
        Sample {
            at_ms,
            percent: self.percent,
            percent_known: true,
            ac_online: self.ac,
            charging: self.charging,
            discharging: self.discharging,
            remaining_mwh: Some(self.remaining),
            full_mwh: Some(FULL_MWH as u32),
            windows_code: Some(self.windows),
            inhibit_confirmed: self.mode == ChargeMode::Inhibit,
        }
    }
}

/// The physical pack: capacity in mWh, the firmware switch, and the adapter.
struct Pack {
    remaining: i64,
    mode: ChargeMode,
    ac: bool,
    /// A firmware that reports inhibit while the pack keeps gaining.
    lie: bool,
}

impl Pack {
    fn at(percent: u8, mode: ChargeMode, ac: bool) -> Self {
        Self {
            remaining: percent as i64 * FULL_MWH / 100,
            mode,
            ac,
            lie: false,
        }
    }

    fn percent(&self) -> u8 {
        (self.remaining.clamp(0, FULL_MWH) * 100 / FULL_MWH) as u8
    }

    fn charging(&self) -> bool {
        self.ac && (self.mode == ChargeMode::Auto || self.lie) && self.percent() < 100
    }

    fn reading(&self) -> Reading {
        let charging = self.charging();
        let discharging = !self.ac;
        let windows = if charging {
            6
        } else if self.ac {
            2
        } else {
            1
        };
        Reading {
            percent: self.percent(),
            mode: self.mode,
            ac: self.ac,
            charging,
            discharging,
            windows,
            remaining: self.remaining.max(0) as u32,
        }
    }

    /// Capacity moves only while the pack is actually charging or draining.
    fn advance(&mut self) {
        if self.charging() {
            self.remaining = (self.remaining + CHARGE_MWH).min(FULL_MWH);
        } else if !self.ac {
            self.remaining = (self.remaining - DRAIN_MWH).max(0);
        }
    }
}

/// The service loop around the pack.
struct World {
    pack: Pack,
    engine: Engine,
    detector: ChargingDetector,
    ms: u64,
    writes: Vec<(u64, ChargeMode, u8)>,
    report: ChargingReport,
}

impl World {
    fn new(percent: u8, stop: u8, mode: ChargeMode) -> Self {
        Self {
            pack: Pack::at(percent, mode, true),
            engine: Engine::new(ChargeBand::new(stop, 5).unwrap(), BiosPolicy::Automatic),
            detector: ChargingDetector::new(),
            ms: 0,
            writes: Vec::new(),
            report: ChargingReport::default(),
        }
    }

    fn percent(&self) -> u8 {
        self.pack.percent()
    }

    fn mode(&self) -> ChargeMode {
        self.pack.mode
    }

    fn tick(&mut self) {
        let reading = self.pack.reading();
        let state = reading.state(self.ms);
        let decision = self.engine.evaluate(&state, self.ms);
        if let Some(mode) = decision.write {
            self.writes.push((self.ms, mode, reading.percent));
            // The reference HP reads back what it was told; a firmware that
            // refuses is the conflict tracker's case, tested there.
            self.pack.mode = mode;
            self.detector.reset_trend();
            self.engine.record_write(mode, mode, self.ms);
        }
        let fresh = self.pack.reading();
        self.report = self.detector.sample(&fresh.sample(self.ms));
        self.pack.advance();
        self.ms += TICK_MS;
    }

    fn run(&mut self, ticks: usize) {
        for _ in 0..ticks {
            self.tick();
        }
    }

    /// A request from the window: the service adopts the band, releases a
    /// held pack when the owner raised the limit above it, and ticks once.
    fn set_limit(&mut self, stop: u8) {
        let previous = self.engine.band().stop;
        let band = ChargeBand::new(stop, 5).unwrap();
        self.engine.set_band(band);
        let state = self.pack.reading().state(self.ms);
        if band.release_on_raise(previous, &state) {
            self.writes.push((self.ms, ChargeMode::Auto, state.percent));
            self.pack.mode = ChargeMode::Auto;
            self.detector.reset_trend();
            self.engine
                .record_write(ChargeMode::Auto, ChargeMode::Auto, self.ms);
        }
        self.tick();
    }

    fn charge_to(&mut self, percent: u8, limit: usize) {
        for _ in 0..limit {
            if self.percent() >= percent {
                return;
            }
            self.tick();
        }
    }

    fn drain_to(&mut self, percent: u8, limit: usize) {
        self.pack.ac = false;
        for _ in 0..limit {
            if self.percent() <= percent {
                return;
            }
            self.tick();
        }
    }
}

fn write_modes(world: &World) -> Vec<ChargeMode> {
    world.writes.iter().map(|(_, mode, _)| *mode).collect()
}

#[test]
fn an_excursion_to_eighty_five_comes_back_to_eighty_and_stops() {
    let mut world = World::new(80, 80, ChargeMode::Inhibit);
    world.run(40);
    assert_eq!(world.mode(), ChargeMode::Inhibit);
    assert!(
        world.writes.is_empty(),
        "nothing to change while already held"
    );
    assert_eq!(world.report.flow, ChargeFlow::Held);
    assert!(!world.report.contradicted);

    // The owner raises the limit for a short while: 80 sits on the new
    // resume point, so the firmware is allowed to charge again.
    world.set_limit(85);
    assert_eq!(write_modes(&world), vec![ChargeMode::Auto]);
    assert!(world.report.flow == ChargeFlow::Charging || world.report.flow == ChargeFlow::Held);

    world.charge_to(83, 400);
    assert_eq!(world.percent(), 83);
    assert_eq!(world.report.flow, ChargeFlow::Charging);
    assert!(world.report.confidence == Confidence::High);

    // Back to eighty while the pack is at eighty-three: the stop is written
    // on the same request, before another tick can add a point.
    world.set_limit(80);
    assert_eq!(world.mode(), ChargeMode::Inhibit);
    assert_eq!(world.writes.last().unwrap().1, ChargeMode::Inhibit);
    assert_eq!(world.writes.last().unwrap().2, 83);
    assert_eq!(world.report.flow, ChargeFlow::Held);
    assert!(!world.report.contradicted);

    world.run(120);
    assert_eq!(
        world.percent(),
        83,
        "the pack must not creep past the limit"
    );
    assert_eq!(world.mode(), ChargeMode::Inhibit);
    assert_eq!(world.report.flow, ChargeFlow::Held);
    assert_eq!(world.report.confidence, Confidence::Medium);
    assert!(world.report.trend_percent_per_hour.unwrap().abs() < 0.5);
    assert!(!world.report.contradicted);

    // Draining below the limit does not release it: the resume point is the
    // limit minus five, so the hold survives 82 through 76.
    world.drain_to(76, 400);
    assert_eq!(world.percent(), 76);
    assert_eq!(
        world.mode(),
        ChargeMode::Inhibit,
        "76 is above the resume point"
    );
    assert_eq!(world.report.flow, ChargeFlow::Discharging);

    // With the adapter back at 76 the band still holds.
    world.pack.ac = true;
    world.tick();
    assert_eq!(world.mode(), ChargeMode::Inhibit);

    world.drain_to(75, 400);
    world.pack.ac = true;
    world.tick();
    assert_eq!(world.mode(), ChargeMode::Auto, "75 is the resume point");
    assert_eq!(world.report.flow, ChargeFlow::Charging);

    world.charge_to(80, 400);
    world.run(2);
    assert_eq!(world.percent(), 80);
    assert_eq!(world.mode(), ChargeMode::Inhibit);
    assert_eq!(
        write_modes(&world),
        vec![
            ChargeMode::Auto,
            ChargeMode::Inhibit,
            ChargeMode::Auto,
            ChargeMode::Inhibit,
        ]
    );
    assert_eq!(world.report.flow, ChargeFlow::Held);
    assert!(!world.report.contradicted);
}

#[test]
fn the_hold_survives_every_point_between_resume_and_stop() {
    let mut world = World::new(79, 80, ChargeMode::Inhibit);
    world.run(30);
    assert!(world.writes.is_empty());
    assert_eq!(world.mode(), ChargeMode::Inhibit);

    for percent in [78u8, 77, 76] {
        world.drain_to(percent, 200);
        world.pack.ac = true;
        world.tick();
        assert_eq!(world.percent(), percent);
        assert_eq!(
            world.mode(),
            ChargeMode::Inhibit,
            "{percent} must not resume"
        );
    }
}

#[test]
fn raising_the_limit_releases_a_held_pack_in_the_same_request() {
    let mut world = World::new(80, 80, ChargeMode::Inhibit);
    world.run(40);
    world.set_limit(90);
    assert_eq!(world.writes.len(), 1);
    assert_eq!(world.mode(), ChargeMode::Auto);
    assert_eq!(world.engine.band().resume, 85);
    world.charge_to(84, 400);
    assert_eq!(
        world.percent(),
        84,
        "a raised limit lets the pack pass eighty"
    );
    world.set_limit(84);
    assert_eq!(
        world.mode(),
        ChargeMode::Inhibit,
        "eighty-four is at the stop"
    );
}

#[test]
fn raising_the_limit_above_a_held_pack_releases_it() {
    // The owner's pack sits at 82 with the limit at 80, above the old resume
    // point of 75. Raising the limit to 85 used to leave it held forever.
    let mut world = World::new(82, 80, ChargeMode::Inhibit);
    world.run(20);
    assert!(world.writes.is_empty());
    world.set_limit(85);
    assert_eq!(write_modes(&world), vec![ChargeMode::Auto]);
    assert_eq!(world.mode(), ChargeMode::Auto);
    world.charge_to(85, 400);
    assert_eq!(world.percent(), 85);
    world.run(2);
    assert_eq!(world.mode(), ChargeMode::Inhibit, "85 is the new stop");
}

#[test]
fn a_replug_above_the_limit_is_cut_off_on_the_first_tick() {
    // HP drops its own inhibit when the adapter leaves, so the pack comes
    // back to AC charging with the limit already below it.
    let mut world = World::new(82, 80, ChargeMode::Inhibit);
    world.run(5);
    world.pack.ac = false;
    world.pack.mode = ChargeMode::Auto;
    world.run(3);
    assert_eq!(world.percent(), 81);
    world.pack.ac = true;
    world.tick();
    assert_eq!(world.mode(), ChargeMode::Inhibit);
    assert!(
        world.percent() <= 82,
        "it must not gain a point before the stop lands"
    );
}

#[test]
fn a_firmware_that_lies_about_inhibit_is_reasserted_on_a_throttle() {
    // At the limit, with the switch reading inhibited and the pack gaining.
    // Two points past it the conflict tracker takes over instead — that
    // boundary is its own test in conflict.rs.
    let mut world = World::new(80, 80, ChargeMode::Inhibit);
    world.pack.lie = true;
    world.run(1);
    assert_eq!(write_modes(&world), vec![ChargeMode::Inhibit]);
    world.run(5);
    assert_eq!(world.writes.len(), 1, "one write per thirty-second window");
    world.run(1);
    assert_eq!(
        world.writes.len(),
        2,
        "the pack is still gaining, so it is told again"
    );
    assert!(!world.engine.is_degraded());
    assert!(world.percent() <= 81, "the stop lands before the guard");
}

#[test]
fn toggling_the_limit_never_latches_degraded() {
    let mut world = World::new(80, 80, ChargeMode::Inhibit);
    world.run(20);
    for _ in 0..10 {
        world.set_limit(85);
        world.run(3);
        world.set_limit(80);
        world.run(3);
    }
    assert!(
        !world.engine.is_degraded(),
        "a toggle is not a firmware conflict"
    );
    assert_eq!(world.mode(), ChargeMode::Inhibit);
    assert_eq!(world.report.flow, ChargeFlow::Held);
}
