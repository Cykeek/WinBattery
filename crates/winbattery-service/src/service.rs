use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::oneshot;
use winbattery_core::band::{ChargeBand, DEFAULT_DELTA};
use winbattery_core::charge::{ChargeMode, ChargeState};
use winbattery_core::charging::ChargeFlow;
use winbattery_core::charging::{ChargingDetector, ChargingReport, Sample};
use winbattery_core::classify::charge_features;
use winbattery_core::conflict::ConflictResolution;
use winbattery_core::diagnostics::{DiagnosticsExport, redacted_bundle};
use winbattery_core::ipc::{
    ConflictEventRecord, DiagnosticsSnapshot, PROTOCOL_VERSION, Response, StatusSnapshot,
};
use winbattery_core::policy::{BiosPolicy, effective_mode};
use winbattery_core::provider::{Capabilities, ChargeControl};
use winbattery_core::rate::RateRing;
use winbattery_core::ticker::Ticker;

use crate::engine::Engine;
use crate::provider::HpProvider;
use crate::record::Store;
use crate::settings::{self, Settings};

/// How often the worker reads the pack, decides, and (when enforcement asks
/// for a change) writes. Small enough that the window never shows a value the
/// machine has already left, large enough that an idle service is quiet.
pub const TICK_INTERVAL: Duration = Duration::from_secs(5);

pub enum Command {
    Status(oneshot::Sender<Response>),
    Diagnostics(oneshot::Sender<Response>),
    SetBand {
        stop: u8,
        reply: oneshot::Sender<Response>,
    },
    SetPolicy {
        policy: BiosPolicy,
        reply: oneshot::Sender<Response>,
    },
    Resolve {
        resolution: ConflictResolution,
        reply: oneshot::Sender<Response>,
    },
    RestoreAuto {
        reply: oneshot::Sender<Response>,
    },
    Export {
        reply: oneshot::Sender<Response>,
    },
    Shutdown,
}

/// A write to `Inhibit` is a request, not a result. The worker watches the
/// pack for this long before it calls the stop effective.
const WRITE_VERIFY_MS: u64 = 30_000;

struct Verify {
    until_ms: u64,
}

fn sample_of(state: &ChargeState) -> Sample {
    Sample {
        at_ms: state.read_at_ms,
        percent: state.percent,
        percent_known: state.percent_known,
        ac_online: state.ac_online,
        charging: state.charging,
        discharging: state.discharging,
        remaining_mwh: state.remaining_mwh,
        full_mwh: state.full_charge_mwh,
        windows_code: state.windows_code,
        inhibit_confirmed: state.mode == ChargeMode::Inhibit,
    }
}

pub struct Worker {
    provider: HpProvider,
    engine: Engine,
    capabilities: Capabilities,
    inventory: Option<winbattery_core::bios::BiosInventory>,
    inventory_at_ms: u64,
    last_state: Option<ChargeState>,
    last_error: Option<String>,
    events: Vec<ConflictEventRecord>,
    settings: Settings,
    charging: ChargingDetector,
    charging_report: ChargingReport,
    verify: Option<Verify>,
    /// The measured rate, kept in memory: a line stitched across a service
    /// restart would be an invention, so the ring starts empty and the card
    /// says it is collecting.
    rates: RateRing,
    /// The daily record and the seal that vouches for it.
    store: Store,
}

impl Worker {
    pub fn new(settings: Settings) -> Result<Self> {
        let mut provider = HpProvider::new().context("opening HP firmware provider")?;
        let capabilities = provider.probe().context("probing firmware")?;
        let state = provider.read().context("reading firmware state")?;
        let mut charging = ChargingDetector::new();
        let charging_report = charging.sample(&sample_of(&state));
        let inventory = provider
            .read_inventory()
            .context("reading BIOS inventory")?;
        let features = charge_features(&inventory);
        let band = ChargeBand::new(settings.stop, DEFAULT_DELTA)?;
        let mut engine = Engine::new(band, settings.policy);
        engine.set_features(features);

        let store = match Store::open_default(now_ms()) {
            Ok(store) => store,
            Err(error) => {
                // A record that cannot open must not stop enforcement: the
                // limit is the product, the graph is the explanation.
                crate::log::line(format!("record unavailable: {error:#}"));
                Store::disabled()
            }
        };

        let mut worker = Self {
            provider,
            engine,
            capabilities,
            inventory: Some(inventory),
            inventory_at_ms: now_ms(),
            last_state: Some(state),
            last_error: None,
            events: Vec::new(),
            settings,
            charging,
            charging_report,
            verify: None,
            rates: RateRing::new(),
            store,
        };
        worker.observe(now_ms());
        Ok(worker)
    }

    pub fn tick(&mut self, apply: bool) -> Result<()> {
        let now = now_ms();
        let state = match self.provider.read() {
            Ok(state) => state,
            Err(error) => {
                self.last_error = Some(error.to_string());
                return Err(error.into());
            }
        };
        self.set_state(state.clone());
        self.check_verification(&state, now);
        self.observe(now);
        self.last_error = None;

        if now.saturating_sub(self.inventory_at_ms) > 5 * 60 * 1000 {
            match self.provider.read_inventory() {
                Ok(inventory) => {
                    let features = charge_features(&inventory);
                    self.engine.set_features(features);
                    self.inventory = Some(inventory);
                    self.inventory_at_ms = now;
                }
                Err(error) => {
                    self.last_error = Some(error.to_string());
                }
            }
        }

        let decision = self.engine.evaluate(&state, now);
        if let Some(transition) = decision.transition {
            self.record_event("conflict", format!("{transition:?}"));
        }
        if decision.fail_open {
            self.record_event("fail_open", "conflict tracker is degraded".to_string());
            if state.mode != ChargeMode::Auto {
                let _ = self.provider.write_mode(ChargeMode::Auto);
                if let Ok(observed) = self.provider.read() {
                    self.set_state(observed);
                }
            }
        }

        let Some(mode) = decision.write else {
            return Ok(());
        };

        if !apply {
            self.record_event(
                "would_write",
                format!("{} at {}%", mode.as_str(), state.percent),
            );
            return Ok(());
        }

        let observed = match self.provider.write_mode(mode) {
            Ok(observed) => observed,
            Err(error) => {
                self.record_event("write_error", error.to_string());
                crate::log::line(format!("write_error {}: {error:#}", mode.as_str()));
                self.last_error = Some(error.to_string());
                return Err(error.into());
            }
        };

        if observed != mode {
            self.record_event(
                "write_mismatch",
                format!(
                    "asked {}, firmware reports {}",
                    mode.as_str(),
                    observed.as_str()
                ),
            );
            crate::log::line(format!(
                "write_mismatch asked {}, firmware reports {}",
                mode.as_str(),
                observed.as_str()
            ));
        }
        if let Some(transition) = self.engine.record_write(mode, observed, now) {
            self.record_event("conflict", format!("{transition:?}"));
        }
        if self.engine.is_degraded() {
            let _ = self.provider.write_mode(ChargeMode::Auto);
            self.record_event(
                "fail_open",
                "wrote auto after firmware conflict".to_string(),
            );
            if let Ok(state) = self.provider.read() {
                self.set_state(state);
            }
        } else if observed == mode {
            self.record_event(
                "write_ok",
                format!("{} at {}%", mode.as_str(), state.percent),
            );
            // The audit line the owner asks for: what was asked, what the
            // firmware read back, and at which charge level.
            crate::log::line(format!("write_ok {} at {}%", mode.as_str(), state.percent));
        }

        // A slope measured before the write cannot be used to judge what the
        // firmware does after it.
        self.charging.reset_trend();
        if let Ok(fresh) = self.provider.read() {
            self.set_state(fresh);
        }
        if mode == ChargeMode::Inhibit && observed == mode {
            self.verify = Some(Verify {
                until_ms: now + WRITE_VERIFY_MS,
            });
        }

        Ok(())
    }

    /// The one place a reading replaces the last one. Every reading is also a
    /// charging sample, so the report and the state can never disagree about
    /// which tick they came from.
    fn set_state(&mut self, state: ChargeState) {
        let previous = self.charging_report.clone();
        let report = self.charging.sample(&sample_of(&state));
        if report.contradicted && !previous.contradicted {
            self.record_event(
                "charging_contradiction",
                format!("inhibit confirmed, pack charging at {}%", state.percent),
            );
            crate::log::line(format!(
                "charging_contradiction inhibit confirmed, pack charging at {}%",
                state.percent
            ));
        }
        if report.flow != previous.flow {
            self.record_event("charging", format!("{:?}", report.flow));
        }
        self.charging_report = report;
        self.last_state = Some(state);
    }

    /// A stop is effective only after the pack agreed for the whole window.
    fn check_verification(&mut self, state: &ChargeState, now: u64) {
        let Some(until_ms) = self.verify.as_ref().map(|verify| verify.until_ms) else {
            return;
        };
        if now < until_ms {
            return;
        }
        self.verify = None;
        if state.mode == ChargeMode::Inhibit && state.charging {
            let waited = now.saturating_sub(until_ms - WRITE_VERIFY_MS) / 1000;
            self.record_event(
                "write_ineffective",
                format!(
                    "still charging {waited}s after inhibit at {}%",
                    state.percent
                ),
            );
            crate::log::line(format!(
                "write_ineffective still charging {waited}s after inhibit at {}%",
                state.percent
            ));
        }
    }

    /// One reading feeds both graphs: the rate ring and the daily record. The
    /// flow comes from the measured report, not the firmware bit, so a held
    /// pack whose percent creeps up is not counted as a charge.
    fn observe(&mut self, now: u64) {
        let Some((at, percent, percent_known, ac_online)) = self.last_state.as_ref().map(|state| {
            (
                state.read_at_ms,
                state.percent,
                state.percent_known,
                state.ac_online,
            )
        }) else {
            return;
        };
        let flow = self.charging_report.flow;
        self.rates.push(at, percent, percent_known);
        self.store.record(
            at,
            percent,
            percent_known,
            ac_online,
            flow == ChargeFlow::Charging,
            flow == ChargeFlow::Discharging,
        );
        self.store.maybe_save(now);
    }

    pub fn flush(&mut self) {
        self.store.flush(now_ms());
    }

    pub fn status(&self) -> StatusSnapshot {
        StatusSnapshot {
            protocol_version: PROTOCOL_VERSION,
            service_version: env!("CARGO_PKG_VERSION").to_string(),
            provider: Some(self.capabilities.provider.clone()),
            state: self.last_state.clone(),
            band_stop: self.engine.band().stop,
            band_resume: self.engine.band().resume,
            policy: self.engine.policy(),
            effective: effective_mode(self.engine.policy(), self.engine.features()),
            conflict: self.engine.conflict().clone(),
            bios_features: self.engine.features().to_vec(),
            last_error: self.last_error.clone(),
            charging: self.charging_report.clone(),
            rate: self.rates.series(),
            history: self.store.published(),
            record: self.store.status(),
            // The moment the pack was read, not the moment this reply was
            // built: a snapshot that stamps itself with the reply time hides a
            // worker that stopped reading, which is what the owner saw.
            updated_at_ms: self
                .last_state
                .as_ref()
                .map(|state| state.read_at_ms)
                .unwrap_or(0),
        }
    }

    pub fn diagnostics(&self) -> DiagnosticsSnapshot {
        DiagnosticsSnapshot {
            status: self.status(),
            inventory: self.inventory.clone(),
            conflict_events: self.events.clone(),
            provider_quirks: self.capabilities.quirks.clone(),
        }
    }

    pub fn set_band(&mut self, stop: u8) -> Result<()> {
        let previous = self.engine.band().stop;
        let band = ChargeBand::new(stop, DEFAULT_DELTA)?;
        self.engine.set_band(band);
        if let Some(state) = self.last_state.clone() {
            if band.release_on_raise(previous, &state) {
                self.release(&state);
            }
        }
        Ok(())
    }

    /// The owner raised the limit above a held pack: let it charge again in
    /// the same request, instead of waiting for the pack to fall to the new
    /// resume point on its own.
    fn release(&mut self, state: &winbattery_core::charge::ChargeState) {
        match self.provider.write_mode(ChargeMode::Auto) {
            Ok(observed) => {
                self.engine
                    .record_write(ChargeMode::Auto, observed, now_ms());
                self.record_event(
                    "write_ok",
                    format!("auto at {}% after the limit was raised", state.percent),
                );
                crate::log::line(format!(
                    "write_ok auto at {}% (limit raised to {})",
                    state.percent,
                    self.engine.band().stop
                ));
                if let Ok(fresh) = self.provider.read() {
                    self.set_state(fresh);
                }
            }
            Err(error) => {
                self.record_event("write_error", error.to_string());
                crate::log::line(format!("write_error auto: {error:#}"));
                self.last_error = Some(error.to_string());
            }
        }
    }

    pub fn set_policy(&mut self, policy: BiosPolicy) {
        self.engine.set_policy(policy);
    }

    pub fn resolve(&mut self, resolution: ConflictResolution) {
        self.engine.resolve(resolution, now_ms());
    }

    pub fn handle(&mut self, command: Command) {
        match command {
            Command::Status(reply) => {
                let _ = reply.send(Response::Status(self.status()));
            }
            Command::Diagnostics(reply) => {
                let _ = reply.send(Response::Diagnostics(self.diagnostics()));
            }
            Command::SetBand { stop, reply } => match self.set_band(stop) {
                Ok(()) => {
                    self.settings.stop = stop;
                    let _ = settings::save(&self.settings);
                    let _ = self.tick(true);
                    let _ = reply.send(Response::Ok);
                }
                Err(error) => {
                    let _ = reply.send(Response::Error {
                        message: error.to_string(),
                    });
                }
            },
            Command::SetPolicy { policy, reply } => {
                self.set_policy(policy);
                self.settings.policy = policy;
                let _ = settings::save(&self.settings);
                let _ = self.tick(true);
                let _ = reply.send(Response::Ok);
            }
            Command::Resolve { resolution, reply } => {
                self.resolve(resolution);
                let _ = reply.send(Response::Ok);
            }
            Command::RestoreAuto { reply } => match self.provider.write_mode(ChargeMode::Auto) {
                Ok(_) => {
                    self.set_policy(BiosPolicy::MonitorOnly);
                    self.settings.policy = BiosPolicy::MonitorOnly;
                    let _ = settings::save(&self.settings);
                    let _ = self.tick(true);
                    let _ = reply.send(Response::Ok);
                }
                Err(error) => {
                    let _ = reply.send(Response::Error {
                        message: error.to_string(),
                    });
                }
            },
            Command::Export { reply } => match self.export() {
                Ok(path) => {
                    let _ = reply.send(Response::Exported { path });
                }
                Err(error) => {
                    let _ = reply.send(Response::Error {
                        message: error.to_string(),
                    });
                }
            },
            Command::Shutdown => {}
        }
    }

    /// Write a redacted bundle to a service-owned directory.
    ///
    /// The destination is chosen here, never by the caller: a pipe client must
    /// not be able to aim a LocalSystem write at a path of its choosing.
    pub fn export(&self) -> Result<String> {
        let bundle = redacted_bundle(
            self.status(),
            self.inventory.clone(),
            self.events.clone(),
            self.capabilities.quirks.clone(),
        );
        let export = DiagnosticsExport::new(env!("CARGO_PKG_VERSION"), bundle);
        let bytes = serde_json::to_vec_pretty(&export)?;
        let dir = settings::data_dir()?;
        std::fs::create_dir_all(&dir)?;
        let stamp = now_ms();
        let path = dir.join(format!("diagnostics-{stamp}.json"));
        std::fs::write(&path, bytes)?;
        Ok(path.to_string_lossy().to_string())
    }

    fn record_event(&mut self, kind: &str, detail: String) {
        self.events.push(ConflictEventRecord {
            at_ms: now_ms(),
            kind: kind.to_string(),
            detail,
        });
        if self.events.len() > 256 {
            self.events.remove(0);
        }
    }
}

pub fn spawn_worker(
    settings: Settings,
) -> (
    std::thread::JoinHandle<()>,
    std::sync::mpsc::Sender<Command>,
) {
    let (sender, receiver) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let mut worker = match Worker::new(settings) {
            Ok(worker) => worker,
            Err(error) => {
                crate::log::line(format!("worker initialization failed: {error:#}"));
                eprintln!("worker initialization failed: {error:#}");
                return;
            }
        };

        // The tick is driven by a deadline, never by the channel going quiet.
        // A window that polls status every three seconds kept `recv_timeout`
        // from ever expiring, so the worker stopped reading the pack for as
        // long as the app was open: the page froze at the startup reading and
        // the limit was never re-evaluated.
        let mut ticker = Ticker::new(TICK_INTERVAL, Instant::now());
        loop {
            if ticker.due(Instant::now()) {
                if let Err(error) = worker.tick(true) {
                    crate::log::line(format!("enforcement tick failed: {error:#}"));
                    eprintln!("enforcement tick failed: {error:#}");
                }
            }

            match receiver.recv_timeout(ticker.wait(Instant::now())) {
                Ok(Command::Shutdown) => {
                    worker.flush();
                    break;
                }
                Ok(command) => worker.handle(command),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    (handle, sender)
}

pub fn run_console(stop: u8, policy: BiosPolicy, apply: bool, once: bool) -> Result<()> {
    let settings = Settings { stop, policy };
    let mut worker = Worker::new(settings)?;
    loop {
        if let Err(error) = worker.tick(apply) {
            eprintln!("tick failed: {error:#}");
        }

        if once {
            println!("{}", serde_json::to_string_pretty(&worker.diagnostics())?);
            return Ok(());
        }

        let status = worker.status();
        println!(
            "[{}] mode={} percent={} ac={} effective={} conflict={:?}",
            now_ms() / 1000,
            status
                .state
                .as_ref()
                .map(|state| state.mode.as_str())
                .unwrap_or("?"),
            status
                .state
                .as_ref()
                .map(|state| state.percent)
                .unwrap_or(0),
            status
                .state
                .as_ref()
                .map(|state| state.ac_online)
                .unwrap_or(false),
            status.effective.as_str(),
            status.conflict
        );
        std::thread::sleep(TICK_INTERVAL);
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}
