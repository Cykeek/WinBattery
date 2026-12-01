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
    ConflictEventRecord, DiagnosticsSnapshot, MutationOutcome, MutationStep, PROTOCOL_VERSION,
    Response, StatusSnapshot,
};
use winbattery_core::policy::{BiosPolicy, effective_mode};
use winbattery_core::provider::{Capabilities, ChargeControl};
use winbattery_core::rate::RateRing;
use winbattery_core::ticker::Ticker;

use crate::engine::Engine;
use crate::provider::Provider;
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
    ApplyOnce {
        reply: oneshot::Sender<Response>,
    },
    SetBiosSetting {
        id: String,
        expected_current: String,
        value: String,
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteAuthorization {
    Enforcement,
    LimitRaise { previous_stop: u8 },
    FailOpen,
    Restore,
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

pub struct Worker<P = Provider> {
    provider: P,
    engine: Engine,
    capabilities: Capabilities,
    inventory: Option<winbattery_core::bios::BiosInventory>,
    inventory_at_ms: u64,
    last_state: Option<ChargeState>,
    last_error: Option<String>,
    events: Vec<ConflictEventRecord>,
    settings: Settings,
    save_settings: fn(&Settings) -> std::io::Result<()>,
    fail_open_attempted: bool,
    restore_authorized: bool,
    inventory_error: Option<String>,
    provider_error: Option<String>,
    write_uncertain: Option<String>,
    mutation: MutationOutcome,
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
        let provider = Provider::detect();
        let store = match Store::open_default(now_ms()) {
            Ok(store) => store,
            Err(error) => {
                crate::log::line(format!("record unavailable: {error:#}"));
                Store::disabled()
            }
        };
        Self::initialize(provider, settings, settings::save, store)
    }
}

impl<P: ChargeControl> Worker<P> {
    fn initialize(
        mut provider: P,
        settings: Settings,
        save_settings: fn(&Settings) -> std::io::Result<()>,
        store: Store,
    ) -> Result<Self> {
        let (capabilities, provider_error) = match provider.probe() {
            Ok(capabilities) => {
                let error = (!capabilities.supports_auto || !capabilities.supports_inhibit)
                    .then(|| capabilities.quirks.join("; "));
                (capabilities, error)
            }
            Err(error) => (
                Capabilities {
                    provider: "unsupported".into(),
                    supports_inhibit: false,
                    supports_auto: false,
                    requires_ac: false,
                    quirks: vec![error.to_string()],
                },
                Some(error.to_string()),
            ),
        };
        let (state, last_error) = match provider.read() {
            Ok(state) => (Some(state), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let mut charging = ChargingDetector::new();
        let charging_report = state
            .as_ref()
            .map(|state| charging.sample(&sample_of(state)))
            .unwrap_or_default();
        let (inventory, inventory_error) = match provider.read_inventory() {
            Ok(inventory) => (Some(inventory), None),
            Err(error) => (None, Some(error.to_string())),
        };
        let features = inventory.as_ref().map(charge_features).unwrap_or_default();
        let band = ChargeBand::new(settings.stop, DEFAULT_DELTA)?;
        let mut engine = Engine::new(band, settings.policy);
        engine.set_features(features);

        let mut worker = Self {
            provider,
            engine,
            capabilities,
            inventory,
            inventory_at_ms: now_ms(),
            last_state: state,
            last_error,
            events: Vec::new(),
            settings,
            save_settings,
            fail_open_attempted: false,
            restore_authorized: false,
            inventory_error,
            provider_error,
            write_uncertain: None,
            mutation: empty_mutation(),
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
                    self.inventory_error = None;
                }
                Err(error) => {
                    self.inventory_error = Some(error.to_string());
                    self.inventory = None;
                    self.engine.set_features(Vec::new());
                    self.inventory_at_ms = now;
                }
            }
        }

        let decision = self.engine.evaluate(&state, now);
        if let Some(transition) = decision.transition {
            self.record_event("conflict", format!("{transition:?}"));
        }
        if decision.fail_open
            && apply
            && self.engine.policy() != BiosPolicy::MonitorOnly
            && !self.fail_open_attempted
        {
            self.record_event("fail_open", "conflict tracker entered degraded".to_string());
            if state.mode == ChargeMode::Auto {
                self.fail_open_attempted = true;
            } else {
                self.write_firmware(ChargeMode::Auto, WriteAuthorization::FailOpen)?;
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

        let observed = self.write_firmware(mode, WriteAuthorization::Enforcement)?;
        if mode == ChargeMode::Inhibit && observed == mode {
            self.verify = Some(Verify {
                until_ms: now + WRITE_VERIFY_MS,
            });
        }

        Ok(())
    }

    fn write_firmware(
        &mut self,
        mode: ChargeMode,
        authorization: WriteAuthorization,
    ) -> Result<ChargeMode> {
        if let Some(reason) = &self.write_uncertain {
            anyhow::bail!("firmware writes blocked until explicit retry: {reason}");
        }
        match authorization {
            WriteAuthorization::Enforcement | WriteAuthorization::LimitRaise { .. } => {
                if self.engine.policy() == BiosPolicy::MonitorOnly || self.engine.is_degraded() {
                    anyhow::bail!("firmware writes are blocked by policy or degraded state");
                }
            }
            WriteAuthorization::FailOpen => {
                if self.engine.policy() == BiosPolicy::MonitorOnly
                    || !self.engine.is_degraded()
                    || mode != ChargeMode::Auto
                    || self.fail_open_attempted
                {
                    anyhow::bail!("fail-open write is not authorized");
                }
                self.fail_open_attempted = true;
            }
            WriteAuthorization::Restore => {
                if self.engine.policy() != BiosPolicy::MonitorOnly
                    || self.engine.is_degraded()
                    || !self.restore_authorized
                    || mode != ChargeMode::Auto
                {
                    anyhow::bail!("restore write is not authorized");
                }
                self.restore_authorized = false;
            }
        }
        let supported = match mode {
            ChargeMode::Auto => self.capabilities.supports_auto,
            ChargeMode::Inhibit => self.capabilities.supports_inhibit,
        };
        if !supported {
            anyhow::bail!("provider does not support {}", mode.as_str());
        }
        let fresh = self
            .provider
            .read()
            .context("reading current state before firmware write")?;
        if self.capabilities.requires_ac && !fresh.ac_online {
            anyhow::bail!("provider requires AC power for firmware writes");
        }
        let authorized = match authorization {
            WriteAuthorization::Enforcement => matches!(
                (self.engine.band().decide(&fresh), mode),
                (
                    winbattery_core::band::BandDecision::Inhibit,
                    ChargeMode::Inhibit
                ) | (
                    winbattery_core::band::BandDecision::Resume,
                    ChargeMode::Auto
                )
            ),
            WriteAuthorization::LimitRaise { previous_stop } => {
                mode == ChargeMode::Auto
                    && self.engine.band().release_on_raise(previous_stop, &fresh)
            }
            WriteAuthorization::FailOpen | WriteAuthorization::Restore => true,
        };
        if !authorized {
            self.set_state(fresh);
            anyhow::bail!("fresh telemetry no longer authorizes the firmware change");
        }
        self.set_state(fresh);

        let before = self
            .last_state
            .as_ref()
            .map(|state| state.percent)
            .unwrap_or(0);
        self.mutation.firmware = MutationStep::Unknown;
        self.mutation.read_back = MutationStep::NotAttempted;
        let write_result = self.provider.write_mode(mode);
        let observed = match write_result {
            Ok(_) => {
                self.mutation.firmware = MutationStep::Succeeded;
                match self.provider.read() {
                    Ok(state) => {
                        let observed = state.mode;
                        self.mutation.read_back = MutationStep::Succeeded;
                        self.set_state(state);
                        observed
                    }
                    Err(error) => {
                        self.write_uncertain = Some(format!(
                            "{} accepted; read-back unavailable: {error}",
                            mode.as_str()
                        ));
                        self.last_error = Some(error.to_string());
                        self.mutation.read_back = MutationStep::Unknown;
                        self.record_event("read_back_error", error.to_string());
                        crate::log::line(format!(
                            "read_back_error after {}: {error}",
                            mode.as_str()
                        ));
                        return Err(error.into());
                    }
                }
            }
            Err(error) => {
                self.write_uncertain = Some(format!("{} outcome unknown: {error}", mode.as_str()));
                self.last_error = Some(error.to_string());
                self.record_event("write_error", error.to_string());
                crate::log::line(format!("write_error {}: {error:#}", mode.as_str()));
                return Err(error.into());
            }
        };

        if let Some(transition) = self.engine.record_write(mode, observed, now_ms()) {
            self.record_event("conflict", format!("{transition:?}"));
        }
        if observed != mode {
            let detail = format!(
                "asked {}, firmware reports {}",
                mode.as_str(),
                observed.as_str()
            );
            self.last_error = Some(detail.clone());
            self.mutation.read_back = MutationStep::Failed;
            self.record_event("write_mismatch", detail.clone());
            crate::log::line(format!("write_mismatch {detail}"));
            self.charging.reset_trend();
            anyhow::bail!("firmware read-back mismatch: {detail}");
        }

        self.record_event(
            if authorization == WriteAuthorization::FailOpen {
                "fail_open_ok"
            } else {
                "write_ok"
            },
            format!("{} at {}%", mode.as_str(), before),
        );
        crate::log::line(format!(
            "{} {} at {}%",
            if authorization == WriteAuthorization::FailOpen {
                "fail_open_ok"
            } else {
                "write_ok"
            },
            mode.as_str(),
            before
        ));
        self.charging.reset_trend();
        Ok(observed)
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
        let mut status = StatusSnapshot {
            protocol_version: PROTOCOL_VERSION,
            service_version: env!("CARGO_PKG_VERSION").to_string(),
            provider: (self.capabilities.supports_auto && self.capabilities.supports_inhibit)
                .then(|| self.capabilities.provider.clone()),
            state: self.last_state.clone(),
            band_stop: self.engine.band().stop,
            band_resume: self.engine.band().resume,
            policy: self.engine.policy(),
            effective: if self.provider_error.is_some()
                || self.write_uncertain.is_some()
                || self.engine.is_degraded()
            {
                winbattery_core::policy::EffectiveMode::Monitor
            } else {
                effective_mode(self.engine.policy(), self.engine.features())
            },
            conflict: self.engine.conflict().clone(),
            bios_features: self.engine.features().to_vec(),
            last_error: self.last_error.clone(),
            inventory_error: self.inventory_error.clone(),
            provider_error: self
                .provider_error
                .clone()
                .or_else(|| self.write_uncertain.clone()),
            bios_controls: self
                .inventory
                .as_ref()
                .map(|i| i.controls())
                .unwrap_or_default(),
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
        };
        if !status.reading_is_current(now_ms()) {
            status.effective = winbattery_core::policy::EffectiveMode::Monitor;
        }
        status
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
        let mut next_settings = self.settings;
        next_settings.stop = stop;
        self.persist_settings(next_settings)
            .context("persisting charge limit")?;
        self.engine.set_band(band);
        if self.engine.policy() != BiosPolicy::MonitorOnly && !self.engine.is_degraded() {
            let fresh = self
                .provider
                .read()
                .context("reading firmware before limit increase")?;
            if stop > previous && self.capabilities.requires_ac && !fresh.ac_online {
                anyhow::bail!(
                    "charge limit saved; provider requires AC power to apply an increase"
                );
            }
            if band.release_on_raise(previous, &fresh) {
                self.write_firmware(
                    ChargeMode::Auto,
                    WriteAuthorization::LimitRaise {
                        previous_stop: previous,
                    },
                )
                .context("releasing firmware after limit increase")?;
            }
        }
        Ok(())
    }

    pub fn set_policy(&mut self, policy: BiosPolicy) {
        self.engine.set_policy(policy);
    }

    pub fn resolve(&mut self, resolution: ConflictResolution) -> Result<()> {
        match resolution {
            ConflictResolution::UseBios => {
                let mut next_settings = self.settings;
                next_settings.policy = BiosPolicy::MonitorOnly;
                self.persist_settings(next_settings)
                    .context("persisting monitor-only policy")?;
                self.engine.set_policy(BiosPolicy::MonitorOnly);
                self.engine.resolve(resolution, now_ms());
            }
            ConflictResolution::Retry => {
                self.provider
                    .read()
                    .context("checking firmware before explicit retry")?;
                self.engine.resolve(resolution, now_ms());
                self.fail_open_attempted = false;
                self.write_uncertain = None;
                self.tick(true)
                    .context("applying explicit firmware retry")?;
            }
        }
        Ok(())
    }

    pub fn handle(&mut self, command: Command) {
        let abandoned = match &command {
            Command::Status(reply)
            | Command::Diagnostics(reply)
            | Command::SetBand { reply, .. }
            | Command::SetPolicy { reply, .. }
            | Command::Resolve { reply, .. }
            | Command::RestoreAuto { reply }
            | Command::ApplyOnce { reply }
            | Command::SetBiosSetting { reply, .. }
            | Command::Export { reply } => reply.is_closed(),
            Command::Shutdown => false,
        };
        if abandoned {
            return;
        }
        self.mutation = empty_mutation();
        match command {
            Command::Status(reply) => {
                let _ = reply.send(Response::Status(self.status()));
            }
            Command::Diagnostics(reply) => {
                let _ = reply.send(Response::Diagnostics(self.diagnostics()));
            }
            Command::SetBand { stop, reply } => {
                let result = self
                    .set_band(stop)
                    .and_then(|()| self.tick(true).context("applying updated charge limit"));
                let response = self.mutation_response(result);
                let _ = reply.send(response);
            }
            Command::SetPolicy { policy, reply } => {
                let result = (|| -> Result<()> {
                    let mut next_settings = self.settings;
                    next_settings.policy = policy;
                    self.persist_settings(next_settings)
                        .context("persisting BIOS policy")?;
                    self.set_policy(policy);
                    self.tick(true).context("applying BIOS policy")
                })();
                let response = self.mutation_response(result);
                let _ = reply.send(response);
            }
            Command::Resolve { resolution, reply } => {
                let result = self.resolve(resolution);
                let response = self.mutation_response(result);
                let _ = reply.send(response);
            }
            Command::RestoreAuto { reply } => {
                let result = (|| -> Result<()> {
                    if self.engine.policy() == BiosPolicy::MonitorOnly || self.engine.is_degraded()
                    {
                        anyhow::bail!("restore is blocked by monitor-only or degraded state");
                    }
                    if !self.capabilities.supports_auto || !self.capabilities.supports_inhibit {
                        anyhow::bail!(
                            "restore is unavailable: provider does not support charge control"
                        );
                    }
                    if self.provider_error.is_some() || self.write_uncertain.is_some() {
                        anyhow::bail!(
                            "restore is unavailable: provider is not writable; retry first"
                        );
                    }
                    let mut next_settings = self.settings;
                    next_settings.policy = BiosPolicy::MonitorOnly;
                    self.persist_settings(next_settings)
                        .context("persisting monitor-only policy")?;
                    self.set_policy(BiosPolicy::MonitorOnly);
                    self.restore_authorized = true;
                    self.write_firmware(ChargeMode::Auto, WriteAuthorization::Restore)
                        .context("restoring automatic firmware charging")?;
                    Ok(())
                })();
                let response = self.mutation_response(result);
                let _ = reply.send(response);
            }
            Command::ApplyOnce { reply } => {
                let result = self.tick(true);
                let response = self.mutation_response(result);
                let _ = reply.send(response);
            }
            Command::SetBiosSetting {
                id,
                expected_current,
                value,
                reply,
            } => {
                let result = self.set_bios_setting(&id, &expected_current, &value);
                let response = self.mutation_response(result);
                let _ = reply.send(response);
            }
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

    fn set_bios_setting(&mut self, id: &str, expected_current: &str, value: &str) -> Result<()> {
        if self.engine.policy() == BiosPolicy::MonitorOnly
            || self.engine.is_degraded()
            || self.provider_error.is_some()
            || self.write_uncertain.is_some()
        {
            anyhow::bail!(
                "BIOS edits are blocked by policy, degraded state, or unsupported provider"
            );
        }
        if id.len() > 1024 || expected_current.len() > 1024 || value.len() > 1024 {
            anyhow::bail!("BIOS edit exceeds input limits");
        }
        let inventory = self
            .provider
            .read_inventory()
            .context("reading fresh BIOS metadata")?;
        let setting = inventory
            .resolve_edit(id, expected_current, value)
            .map_err(anyhow::Error::msg)?;
        if setting.current == value {
            return Ok(());
        }
        self.mutation.firmware = MutationStep::Unknown;
        if let Err(error) = self
            .provider
            .write_bios_setting(id, expected_current, value)
        {
            self.write_uncertain = Some(format!("BIOS write outcome unknown: {error}"));
            return Err(error).context("BIOS write outcome not confirmed; no retry performed");
        }
        self.mutation.firmware = MutationStep::Succeeded;
        self.mutation.read_back = MutationStep::Unknown;
        let inventory = match self.provider.read_inventory() {
            Ok(inventory) => inventory,
            Err(error) => {
                self.write_uncertain = Some(format!(
                    "BIOS write accepted; read-back unavailable: {error}"
                ));
                self.inventory = None;
                self.inventory_error = Some(error.to_string());
                return Err(error).context("BIOS write accepted; read-back unavailable");
            }
        };
        let current = inventory
            .named()
            .filter(|s| s.id() == id)
            .collect::<Vec<_>>();
        if current.len() != 1 || current[0].current != value {
            self.mutation.read_back = MutationStep::Failed;
            self.write_uncertain = Some(
                "BIOS write accepted; requested value unconfirmed, may require restart".into(),
            );
            self.inventory = Some(inventory);
            anyhow::bail!(
                "BIOS write accepted; requested value not confirmed (may need restart); no retry or rollback performed"
            );
        }
        self.mutation.read_back = MutationStep::Succeeded;
        self.engine.set_features(charge_features(&inventory));
        self.inventory = Some(inventory);
        self.inventory_at_ms = now_ms();
        self.inventory_error = None;
        self.record_event("bios_write_ok", id.to_string());
        Ok(())
    }

    fn persist_settings(&mut self, settings: Settings) -> Result<()> {
        self.mutation.persistence = MutationStep::Failed;
        (self.save_settings)(&settings)?;
        self.settings = settings;
        self.mutation.persistence = MutationStep::Succeeded;
        Ok(())
    }

    fn mutation_response(&mut self, result: Result<()>) -> Response {
        self.mutation.completed = result.is_ok();
        match result {
            Ok(()) => {
                self.mutation.message =
                    "Request completed; firmware success is reported only after read-back".into()
            }
            Err(error) => {
                let message = format!("{error:#}");
                self.last_error = Some(message.clone());
                self.mutation.message = message;
                if self.mutation.persistence == MutationStep::NotAttempted
                    && self.mutation.firmware == MutationStep::NotAttempted
                {
                    return Response::Error {
                        message: self.mutation.message.clone(),
                    };
                }
            }
        }
        Response::Mutation(self.mutation.clone())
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
) -> Result<(
    std::thread::JoinHandle<()>,
    std::sync::mpsc::SyncSender<Command>,
)> {
    spawn_worker_with(move || Worker::new(settings))
}

fn spawn_worker_with<P: ChargeControl + 'static>(
    initialize: impl FnOnce() -> Result<Worker<P>> + Send + 'static,
) -> Result<(
    std::thread::JoinHandle<()>,
    std::sync::mpsc::SyncSender<Command>,
)> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(16);
    let (ready_send, ready_receive) = std::sync::mpsc::sync_channel(1);
    let (activate_send, activate_receive) = std::sync::mpsc::sync_channel(1);
    let handle = std::thread::spawn(move || {
        let mut worker = match initialize() {
            Ok(worker) => worker,
            Err(error) => {
                let _ = ready_send.send(Err(format!("{error:#}")));
                return;
            }
        };
        if ready_send.send(Ok(())).is_err() || activate_receive.recv().is_err() {
            return;
        }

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
    match ready_receive.recv_timeout(Duration::from_secs(30)) {
        Ok(Ok(())) => {
            activate_send
                .send(())
                .context("activating service worker")?;
            Ok((handle, sender))
        }
        Ok(Err(error)) => {
            let _ = handle.join();
            anyhow::bail!("worker initialization failed: {error}")
        }
        Err(error) => anyhow::bail!("worker readiness unavailable: {error}"),
    }
}

pub fn run_console(stop: u8, policy: BiosPolicy, apply: bool, once: bool) -> Result<()> {
    if apply {
        anyhow::bail!("console firmware writes are disabled; use the LocalSystem service");
    }
    let settings = Settings { stop, policy };
    let mut worker = Worker::initialize(
        Provider::detect(),
        settings,
        settings::save,
        Store::disabled(),
    )?;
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

fn empty_mutation() -> MutationOutcome {
    MutationOutcome {
        completed: false,
        persistence: MutationStep::NotAttempted,
        firmware: MutationStep::NotAttempted,
        read_back: MutationStep::NotAttempted,
        message: String::new(),
    }
}

#[cfg(test)]
mod tests;
