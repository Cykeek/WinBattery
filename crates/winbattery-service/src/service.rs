use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::oneshot;
use winbattery_core::band::{ChargeBand, DEFAULT_DELTA};
use winbattery_core::charge::{ChargeMode, ChargeState};
use winbattery_core::charging::{ChargeFlow, GAP_MS};
use winbattery_core::charging::{ChargingDetector, ChargingReport, Sample};
use winbattery_core::classify::charge_features;
use winbattery_core::conflict::ConflictResolution;
use winbattery_core::devlog::Level;
use winbattery_core::diagnostics::{DiagnosticsExport, redacted_bundle};
use winbattery_core::error_codes::DiagnosticCode as Code;
use winbattery_core::health::HealthTelemetry;
use winbattery_core::ipc::{
    ConflictEventRecord, DiagnosticsSnapshot, MutationOutcome, MutationStep, PROTOCOL_VERSION,
    Response, StatusSnapshot,
};
use winbattery_core::policy::{BiosPolicy, effective_mode};
use winbattery_core::provider::{BiosWriteError, Capabilities, ChargeControl, ProviderError};
use winbattery_core::rate::RateRing;
use winbattery_core::ticker::Ticker;

use crate::appusage::AppUsageTracker;
use crate::energy::Sampler as EnergySampler;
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
    AuthenticateBios {
        password: winbattery_core::ipc::BiosPassword,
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
const HEALTH_REFRESH_MS: u64 = 5 * 60 * 1000;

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

fn same_sample(left: &Sample, right: &Sample) -> bool {
    left.at_ms == right.at_ms
        && left.percent == right.percent
        && left.percent_known == right.percent_known
        && left.ac_online == right.ac_online
        && left.charging == right.charging
        && left.discharging == right.discharging
        && left.remaining_mwh == right.remaining_mwh
        && left.full_mwh == right.full_mwh
        && left.windows_code == right.windows_code
        && left.inhibit_confirmed == right.inhibit_confirmed
}

pub struct Worker<P = Provider> {
    provider: P,
    engine: Engine,
    capabilities: Capabilities,
    support: winbattery_core::provider::SupportState,
    inventory: Option<winbattery_core::bios::BiosInventory>,
    inventory_at_ms: u64,
    last_state: Option<ChargeState>,
    health: Option<HealthTelemetry>,
    health_attempt_at_ms: Option<u64>,
    health_failure_logged: Option<String>,
    last_error: Option<String>,
    last_error_code: Option<Code>,
    events: Vec<ConflictEventRecord>,
    settings: Settings,
    save_settings: fn(&Settings) -> std::io::Result<()>,
    fail_open_attempted: bool,
    restore_authorized: bool,
    inventory_error: Option<String>,
    provider_error: Option<String>,
    write_uncertain: Option<String>,
    write_uncertain_code: Option<Code>,
    mutation: MutationOutcome,
    charging: ChargingDetector,
    charging_sample: Option<Sample>,
    charging_report: ChargingReport,
    rate_charging: ChargingDetector,
    rate_sample: Option<Sample>,
    rate_flow: ChargeFlow,
    verify: Option<Verify>,
    /// The measured rate, kept in memory: a line stitched across a service
    /// restart would be an invention, so the ring starts empty and the card
    /// says it is collecting.
    rates: RateRing,
    rate_last_at_ms: Option<u64>,
    /// Estimated per-app usage: measured CPU time attributed to measured drain.
    app_usage: AppUsageTracker,
    energy: Option<EnergySampler>,
    energy_snapshot: Option<winbattery_core::energy::EnergyTelemetry>,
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
        use winbattery_core::provider::SupportState;
        let probe = provider.probe();
        let support = match &probe {
            Ok(capabilities) if capabilities.supports_auto && capabilities.supports_inhibit => {
                SupportState::Supported
            }
            Ok(_) | Err(ProviderError::Unsupported(_)) => SupportState::Unsupported,
            Err(_) => SupportState::Unknown,
        };
        let (capabilities, provider_error) = match probe {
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
        let (state, last_error, last_error_code) = match provider.read() {
            Ok(state) => (Some(state), None, None),
            Err(error) => {
                let message = error.to_string();
                let code = diagnostic_code(&anyhow::Error::new(error));
                (None, Some(message), Some(code))
            }
        };
        let mut charging = ChargingDetector::new();
        let charging_sample = state.as_ref().map(sample_of);
        let charging_report = charging_sample
            .as_ref()
            .map(|sample| charging.sample(sample))
            .unwrap_or_default();
        let mut rate_charging = ChargingDetector::new();
        let rate_flow = charging_sample
            .as_ref()
            .map(|sample| rate_charging.sample(sample).flow)
            .unwrap_or(ChargeFlow::Unknown);
        let rate_last_at_ms = state.as_ref().and_then(|state| {
            (rate_flow == ChargeFlow::Charging && state.percent_known && state.percent <= 100)
                .then_some(state.read_at_ms)
        });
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
            support,
            inventory,
            inventory_at_ms: now_ms(),
            last_error_code,
            last_state: state,
            health: None,
            health_attempt_at_ms: None,
            health_failure_logged: None,
            last_error,
            events: Vec::new(),
            settings,
            save_settings,
            fail_open_attempted: false,
            restore_authorized: false,
            inventory_error,
            provider_error,
            write_uncertain: None,
            write_uncertain_code: None,
            mutation: empty_mutation(),
            charging,
            charging_sample,
            charging_report,
            rate_charging,
            rate_sample: charging_sample,
            rate_flow,
            verify: None,
            rates: RateRing::new(),
            rate_last_at_ms,
            app_usage: AppUsageTracker::new(now_ms()),
            energy: EnergySampler::spawn(),
            energy_snapshot: None,
            store,
        };
        worker.observe(now_ms());
        if worker.last_error.is_none() {
            worker.refresh_health(now_ms());
        }
        crate::log::detailed(
            Level::Info,
            "service.worker_initialized",
            "worker initialized",
            None,
            None,
            None,
            serde_json::json!({
                "provider": worker.capabilities.provider,
                "supports_auto": worker.capabilities.supports_auto,
                "supports_inhibit": worker.capabilities.supports_inhibit,
                "requires_ac": worker.capabilities.requires_ac,
                "quirks_count": worker.capabilities.quirks.len(),
                "inventory_present": worker.inventory.is_some(),
                "inventory_error_present": worker.inventory_error.is_some(),
                "initial_error_present": worker.last_error.is_some(),
                "initial_error_code": worker.last_error_code.map(|code| format!("{code:?}")),
            }),
        );
        Ok(worker)
    }

    pub fn tick(&mut self, apply: bool) -> Result<()> {
        let result = self.tick_control(apply);
        let capacity = self
            .health
            .as_ref()
            .and_then(|health| health.full_charge_capacity_mwh);
        self.app_usage
            .sample(now_ms(), self.last_state.as_ref(), capacity);
        if let Some(reader) = &mut self.energy {
            self.energy_snapshot = reader.poll(now_ms());
        }
        if result.is_ok() {
            self.refresh_health(now_ms());
        } else {
            self.health = None;
        }
        result
    }

    fn refresh_health(&mut self, now: u64) {
        self.health = self.health.take().filter(|health| health.is_current(now));
        if self
            .health_attempt_at_ms
            .is_some_and(|at| now >= at && now - at < HEALTH_REFRESH_MS)
        {
            return;
        }
        self.health_attempt_at_ms = Some(now);
        self.health = self
            .provider
            .read_health()
            .filter(|health| health.is_current(now_ms()));
        match &self.health {
            Some(health) => {
                self.health_failure_logged = None;
                crate::log::detailed(
                    Level::Info,
                    "sensor.health_read",
                    "battery health telemetry read",
                    None,
                    None,
                    Some("ok"),
                    serde_json::json!({
                        "cycles": health.cycles,
                        "designed_capacity_mwh": health.designed_capacity_mwh,
                        "full_charge_capacity_mwh": health.full_charge_capacity_mwh,
                        "read_at_ms": health.read_at_ms,
                        "age_ms": now_ms().saturating_sub(health.read_at_ms),
                    }),
                );
            }
            None => {
                if self.health_failure_logged.is_none() {
                    crate::log::warn(
                        "sensor.health_read_failed",
                        "health read returned no current telemetry",
                    );
                    self.health_failure_logged =
                        Some("health read returned no current telemetry".to_string());
                }
            }
        }
    }

    fn refresh_inventory(&mut self, now: u64) {
        match self.provider.read_inventory() {
            Ok(inventory) => {
                self.engine.set_features(charge_features(&inventory));
                self.inventory = Some(inventory);
                self.inventory_error = None;
            }
            Err(error) => {
                self.inventory_error = Some(error.to_string());
                self.inventory = None;
                self.engine.set_features(Vec::new());
            }
        }
        self.inventory_at_ms = now;
    }

    fn tick_control(&mut self, apply: bool) -> Result<()> {
        let now = now_ms();
        let state = match self.read_state() {
            Ok(state) => state,
            Err(error) => {
                let error = anyhow::Error::new(error).context(Code::FirmwareRead);
                self.reset_rate();
                self.last_error = Some(error.to_string());
                self.last_error_code = Some(diagnostic_code(&error));
                return Err(error);
            }
        };
        self.set_state(state.clone());
        self.check_verification(&state, now);
        self.observe(now);
        self.last_error = None;
        self.last_error_code = None;

        if now.saturating_sub(self.inventory_at_ms) >= winbattery_core::bios::INVENTORY_TTL_MS {
            self.refresh_inventory(now);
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
            return Err(anyhow::anyhow!(
                "firmware writes blocked until explicit retry: {reason}"
            ))
            .context(Code::WriteUncertain);
        }
        match authorization {
            WriteAuthorization::Enforcement | WriteAuthorization::LimitRaise { .. } => {
                if self.engine.policy() == BiosPolicy::MonitorOnly || self.engine.is_degraded() {
                    return Err(anyhow::anyhow!(
                        "firmware writes are blocked by policy or degraded state"
                    ))
                    .context(Code::PolicyBlocked);
                }
            }
            WriteAuthorization::FailOpen => {
                if self.engine.policy() == BiosPolicy::MonitorOnly
                    || !self.engine.is_degraded()
                    || mode != ChargeMode::Auto
                    || self.fail_open_attempted
                {
                    return Err(anyhow::anyhow!("fail-open write is not authorized"))
                        .context(Code::PolicyBlocked);
                }
                self.fail_open_attempted = true;
            }
            WriteAuthorization::Restore => {
                if self.engine.policy() != BiosPolicy::MonitorOnly
                    || self.engine.is_degraded()
                    || !self.restore_authorized
                    || mode != ChargeMode::Auto
                {
                    return Err(anyhow::anyhow!("restore write is not authorized"))
                        .context(Code::PolicyBlocked);
                }
                self.restore_authorized = false;
            }
        }
        let supported = match mode {
            ChargeMode::Auto => self.capabilities.supports_auto,
            ChargeMode::Inhibit => self.capabilities.supports_inhibit,
        };
        if !supported {
            return Err(anyhow::anyhow!(
                "provider does not support {}",
                mode.as_str()
            ))
            .context(Code::ProviderUnavailable);
        }
        let fresh = self
            .read_state()
            .context(Code::FirmwareRead)
            .context("reading current state before firmware write")?;
        if self.capabilities.requires_ac && !fresh.ac_online {
            return Err(anyhow::anyhow!(
                "provider requires AC power for firmware writes"
            ))
            .context(Code::AcRequired);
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
            return Err(anyhow::anyhow!(
                "fresh telemetry no longer authorizes the firmware change"
            ))
            .context(Code::StateChanged);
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
                match self.read_state() {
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
                        self.write_uncertain_code = Some(Code::ReadBackUnavailable);
                        self.last_error = Some(error.to_string());
                        self.last_error_code = Some(Code::ReadBackUnavailable);
                        self.mutation.read_back = MutationStep::Unknown;
                        self.record_event("read_back_error", error.to_string());
                        crate::log::line(format!(
                            "read_back_error after {}: {error}",
                            mode.as_str()
                        ));
                        return Err(error).context(Code::ReadBackUnavailable);
                    }
                }
            }
            Err(error) => {
                self.write_uncertain = Some(format!("{} outcome unknown: {error}", mode.as_str()));
                self.write_uncertain_code = Some(Code::WriteUncertain);
                self.last_error = Some(error.to_string());
                self.last_error_code = Some(Code::WriteUncertain);
                self.record_event("write_error", error.to_string());
                crate::log::line(format!("write_error {}: {error:#}", mode.as_str()));
                return Err(error).context(Code::WriteUncertain);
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
            self.last_error_code = Some(Code::WriteMismatch);
            self.mutation.read_back = MutationStep::Failed;
            self.record_event("write_mismatch", detail.clone());
            crate::log::line(format!("write_mismatch {detail}"));
            self.charging.reset_trend();
            self.charging_sample = None;
            return Err(anyhow::anyhow!("firmware read-back mismatch: {detail}"))
                .context(Code::WriteMismatch);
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
        self.charging_sample = None;
        Ok(observed)
    }

    /// The one place a reading replaces the last one. Every reading is also a
    /// charging sample, so the report and the state can never disagree about
    /// which tick they came from.
    fn set_state(&mut self, state: ChargeState) {
        let previous = self.charging_report.clone();
        let sample = sample_of(&state);
        let report = if self
            .charging_sample
            .as_ref()
            .is_some_and(|last| same_sample(last, &sample))
        {
            previous.clone()
        } else {
            self.charging_sample = Some(sample);
            self.charging.sample(&sample)
        };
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
            crate::log::detailed(
                Level::Info,
                "charging.flow_changed",
                "canonical charging flow changed",
                None,
                None,
                None,
                serde_json::json!({
                    "from": format!("{:?}", previous.flow),
                    "to": format!("{:?}", report.flow),
                    "percent": state.percent,
                    "ac_online": state.ac_online,
                    "charging_flag": state.charging,
                }),
            );
        }
        if report.flow != ChargeFlow::Charging || !state.percent_known || state.percent > 100 {
            self.reset_rate();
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

    /// One reading feeds the charging rate and daily record. The rate belongs
    /// only to a contiguous session confirmed by the measured report.
    fn observe(&mut self, now: u64) {
        let Some((at, percent, percent_known, ac_online)) = self.last_state.as_ref().map(|state| {
            (
                state.read_at_ms,
                state.percent,
                state.percent_known,
                state.ac_online,
            )
        }) else {
            self.reset_rate();
            return;
        };
        let flow = self.charging_report.flow;
        if flow == ChargeFlow::Charging
            && self.rate_flow == ChargeFlow::Charging
            && percent_known
            && percent <= 100
            && self.rate_last_at_ms == Some(at)
        {
            self.rates.push(at, percent, true);
            self.rate_last_at_ms = Some(at);
        } else {
            self.reset_rate();
        }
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

    fn reset_rate(&mut self) {
        self.rates = RateRing::new();
        self.rate_last_at_ms = None;
    }

    fn read_state(&mut self) -> std::result::Result<ChargeState, ProviderError> {
        match self.provider.read() {
            Ok(state) => {
                crate::log::detailed(
                    Level::Info,
                    "sensor.read",
                    "provider read completed",
                    None,
                    None,
                    Some("ok"),
                    serde_json::json!({
                        "percent": state.percent,
                        "percent_known": state.percent_known,
                        "ac_online": state.ac_online,
                        "charging_flag": state.charging,
                        "discharging_flag": state.discharging,
                        "windows_code": state.windows_code,
                        "charge_rate_mw": state.charge_rate_mw,
                        "remaining_mwh": state.remaining_mwh,
                        "full_charge_mwh": state.full_charge_mwh,
                        "remaining_seconds": state.remaining_seconds,
                        "mode": state.mode.as_str(),
                    }),
                );
                self.validate_rate_read(&state);
                Ok(state)
            }
            Err(error) => {
                crate::log::detailed(
                    Level::Error,
                    "sensor.read_failed",
                    error.to_string(),
                    None,
                    None,
                    Some("error"),
                    serde_json::Value::Null,
                );
                self.rate_flow = ChargeFlow::Unknown;
                self.rate_charging.reset_trend();
                self.rate_sample = None;
                self.reset_rate();
                Err(error)
            }
        }
    }

    fn validate_rate_read(&mut self, state: &ChargeState) {
        let sample = sample_of(state);
        if !self
            .rate_sample
            .as_ref()
            .is_some_and(|last| same_sample(last, &sample))
        {
            self.rate_sample = Some(sample);
            self.rate_flow = self.rate_charging.sample(&sample).flow;
        }
        if self.rate_flow != ChargeFlow::Charging || !state.percent_known || state.percent > 100 {
            let reason = if self.rate_flow != ChargeFlow::Charging {
                "flow_not_charging"
            } else if !state.percent_known {
                "percent_unknown"
            } else {
                "percent_over_100"
            };
            crate::log::detailed(
                Level::Debug,
                "rate.session_reset",
                "charging rate session reset",
                None,
                None,
                None,
                serde_json::json!({
                    "reason": reason,
                    "flow": format!("{:?}", self.rate_flow),
                    "percent": state.percent,
                }),
            );
            self.reset_rate();
            return;
        }
        if self
            .rate_last_at_ms
            .is_some_and(|last| state.read_at_ms < last || state.read_at_ms - last > GAP_MS)
        {
            let gap_ms = self
                .rate_last_at_ms
                .map(|last| state.read_at_ms.saturating_sub(last));
            crate::log::detailed(
                Level::Debug,
                "rate.session_reset",
                "charging rate session reset",
                None,
                None,
                None,
                serde_json::json!({"reason": "gap", "gap_ms": gap_ms, "gap_limit_ms": GAP_MS}),
            );
            self.reset_rate();
        }
        self.rate_last_at_ms = Some(state.read_at_ms);
    }

    pub fn flush(&mut self) {
        self.store.flush(now_ms());
    }

    pub fn status(&self) -> StatusSnapshot {
        let mut status = StatusSnapshot {
            charge_support: winbattery_core::provider::ChargeSupport {
                state: self.support,
                reported_at_ms: now_ms(),
            },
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
            last_error_code: self.last_error_code,
            provider_error_code: if self.write_uncertain.is_some() {
                self.write_uncertain_code.or(Some(Code::WriteUncertain))
            } else {
                self.provider_error
                    .as_ref()
                    .map(|_| Code::ProviderUnavailable)
            },
            inventory_error_code: self.inventory_error.as_ref().map(|_| Code::BiosInventory),
            inventory_error: self.inventory_error.clone(),
            provider_error: self
                .provider_error
                .clone()
                .or_else(|| self.write_uncertain.clone()),
            bios_captured_at_ms: self.inventory.as_ref().map_or(0, |i| i.captured_at_ms),
            bios_controls: self
                .inventory
                .as_ref()
                .map(|i| i.controls())
                .unwrap_or_default(),
            bios_authentication: self
                .inventory
                .as_ref()
                .map(|i| i.authentication)
                .unwrap_or_default(),
            charging: self.charging_report.clone(),
            rate: self.rates.series(),
            history: self.store.published(),
            record: self.store.status(),
            health: self
                .health
                .clone()
                .filter(|health| health.is_current(now_ms())),
            app_usage: self.app_usage.snapshot(now_ms()),
            telemetry_collection: None,
            energy: self
                .energy_snapshot
                .as_ref()
                .filter(|energy| {
                    let now = now_ms();
                    energy.valid()
                        && energy.measured_at_ms <= now
                        && now - energy.measured_at_ms <= 15_000
                })
                .cloned(),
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
        let band = ChargeBand::new(stop, DEFAULT_DELTA).context(Code::InvalidLimit)?;
        let mut next_settings = self.settings;
        next_settings.stop = stop;
        self.persist_settings(next_settings)
            .context("persisting charge limit")?;
        self.engine.set_band(band);
        if self.engine.policy() != BiosPolicy::MonitorOnly && !self.engine.is_degraded() {
            let fresh = self
                .read_state()
                .context(Code::FirmwareRead)
                .context("reading firmware before limit increase")?;
            if stop > previous && self.capabilities.requires_ac && !fresh.ac_online {
                return Err(anyhow::anyhow!(
                    "charge limit saved; provider requires AC power to apply an increase"
                ))
                .context(Code::AcRequired);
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
                self.read_state()
                    .context(Code::FirmwareRead)
                    .context("checking firmware before explicit retry")?;
                // Charge mode alone cannot confirm a BIOS edit. Never replay the edit.
                if matches!(
                    self.write_uncertain_code,
                    Some(
                        Code::BiosWriteUncertain
                            | Code::BiosReadBackUnavailable
                            | Code::BiosReadBackMismatch
                    )
                ) {
                    self.refresh_inventory(now_ms());
                }
                self.engine.resolve(resolution, now_ms());
                self.fail_open_attempted = false;
                self.write_uncertain = None;
                self.write_uncertain_code = None;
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
            | Command::AuthenticateBios { reply, .. }
            | Command::SetBiosSetting { reply, .. }
            | Command::Export { reply } => reply.is_closed(),
            Command::Shutdown => false,
        };
        if abandoned {
            crate::log::debug(
                "service.command_abandoned",
                format!(
                    "command {} abandoned by the client before handling",
                    command_name(&command)
                ),
            );
            return;
        }
        self.mutation = empty_mutation();
        match command {
            Command::Status(reply) => {
                let _ = reply.send(Response::Status(Box::new(self.status())));
            }
            Command::Diagnostics(reply) => {
                let _ = reply.send(Response::Diagnostics(Box::new(self.diagnostics())));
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
                        return Err(anyhow::anyhow!(
                            "restore is blocked by monitor-only or degraded state"
                        ))
                        .context(Code::PolicyBlocked);
                    }
                    if !self.capabilities.supports_auto || !self.capabilities.supports_inhibit {
                        return Err(anyhow::anyhow!(
                            "restore is unavailable: provider does not support charge control"
                        ))
                        .context(Code::ProviderUnavailable);
                    }
                    if self.provider_error.is_some() || self.write_uncertain.is_some() {
                        return Err(anyhow::anyhow!(
                            "restore is unavailable: provider is not writable; retry first"
                        ))
                        .context(Code::WriteUncertain);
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
            Command::AuthenticateBios { password, reply } => {
                let result = self.authenticate_bios(password);
                let _ = reply.send(result);
            }
            Command::Export { reply } => match self.export() {
                Ok(path) => {
                    let _ = reply.send(Response::Exported { path });
                }
                Err(error) => {
                    let _ = reply.send(Response::Error {
                        message: error.to_string(),
                        code: Some(Code::DiagnosticsExport),
                    });
                }
            },
            Command::Shutdown => {}
        }
    }

    fn authenticate_bios(&mut self, password: winbattery_core::ipc::BiosPassword) -> Response {
        use winbattery_core::bios::BiosAuthentication::Authenticated;
        let failure = |message: &str| Response::Error {
            message: message.into(),
            code: Some(Code::BiosEditRejected),
        };
        if !password.valid()
            || self.bios_write_gate().is_err()
            || !self.status().reading_is_current(now_ms())
        {
            return failure("BIOS authentication is unavailable or the password is invalid.");
        }
        let result = self.provider.authenticate_bios(password);
        self.refresh_inventory(now_ms());
        if matches!(result, Err(BiosWriteError::Submitted(_))) {
            self.write_uncertain = Some(
                "BIOS authentication write outcome not confirmed; check firmware before retrying"
                    .into(),
            );
            self.write_uncertain_code = Some(Code::BiosWriteUncertain);
            return Response::Error {
                message:
                    "Firmware did not confirm BIOS authentication. Check firmware before retrying."
                        .into(),
                code: Some(Code::BiosWriteUncertain),
            };
        }
        if result.is_ok()
            && self
                .inventory
                .as_ref()
                .is_some_and(|i| i.authentication == Authenticated)
        {
            Response::Ok
        } else {
            failure("BIOS authentication could not be confirmed.")
        }
    }

    fn bios_write_gate(&self) -> Result<()> {
        if self.engine.policy() == BiosPolicy::MonitorOnly
            || self.engine.is_degraded()
            || self.provider_error.is_some()
            || self.write_uncertain.is_some()
        {
            return Err(anyhow::anyhow!(
                "BIOS edits are blocked by policy, degraded state, or unsupported provider"
            ))
            .context(if self.provider_error.is_some() {
                Code::ProviderUnavailable
            } else if self.write_uncertain.is_some() {
                Code::WriteUncertain
            } else {
                Code::PolicyBlocked
            });
        }
        Ok(())
    }

    fn set_bios_setting(&mut self, id: &str, expected_current: &str, value: &str) -> Result<()> {
        self.bios_write_gate()?;
        if id.len() > 1024 || expected_current.len() > 1024 || value.len() > 1024 {
            return Err(anyhow::anyhow!("BIOS edit exceeds input limits"))
                .context(Code::BiosEditRejected);
        }
        let inventory = self
            .provider
            .read_inventory()
            .context(Code::BiosInventory)
            .context("reading fresh BIOS metadata")?;
        let setting = inventory
            .resolve_edit(id, expected_current, value)
            .map_err(anyhow::Error::msg)
            .context(Code::BiosEditRejected)?;
        if setting.current == value {
            self.mutation.read_back = MutationStep::Succeeded;
            return Ok(());
        }
        match self
            .provider
            .write_bios_setting(id, expected_current, value)
        {
            Err(BiosWriteError::NotSubmitted(error)) => {
                self.refresh_inventory(now_ms());
                let code = match error {
                    ProviderError::Unavailable(_) | ProviderError::Unsupported(_) => {
                        Code::ProviderUnavailable
                    }
                    ProviderError::Inventory(_) => Code::BiosInventory,
                    ProviderError::Protocol(_) => Code::FirmwareProtocol,
                    ProviderError::Read(_) => Code::FirmwareRead,
                    ProviderError::Write(_) => Code::BiosEditRejected,
                };
                return Err(anyhow::Error::new(error)
                    .context(code)
                    .context("BIOS write was not submitted"));
            }
            Err(BiosWriteError::Submitted(error)) => {
                self.refresh_inventory(now_ms());
                self.mutation.firmware = MutationStep::Unknown;
                self.write_uncertain = Some(format!("BIOS write outcome unknown: {error}"));
                self.write_uncertain_code = Some(Code::BiosWriteUncertain);
                return Err(anyhow::Error::new(error)
                    .context(Code::BiosWriteUncertain)
                    .context("BIOS write outcome not confirmed; no retry performed"));
            }
            Ok(()) => {}
        }
        self.mutation.firmware = MutationStep::Succeeded;
        self.mutation.read_back = MutationStep::Unknown;
        let inventory = match self.provider.read_inventory() {
            Ok(inventory) => inventory,
            Err(error) => {
                self.write_uncertain = Some(format!(
                    "BIOS write accepted; read-back unavailable: {error}"
                ));
                self.write_uncertain_code = Some(Code::BiosReadBackUnavailable);
                self.inventory = None;
                self.inventory_error = Some(error.to_string());
                return Err(error)
                    .context(Code::BiosReadBackUnavailable)
                    .context("BIOS write accepted; read-back unavailable");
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
            self.write_uncertain_code = Some(Code::BiosReadBackMismatch);
            self.inventory = Some(inventory);
            return Err(anyhow::anyhow!(
                "BIOS write accepted; requested value not confirmed (may need restart); no retry or rollback performed"
            )).context(Code::BiosReadBackMismatch);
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
        if let Err(error) = (self.save_settings)(&settings).context(Code::SettingsSave) {
            crate::log::detailed(
                Level::Warn,
                "settings.persist_failed",
                format!("{error:#}"),
                Some(format!("{:?}", Code::SettingsSave)),
                None,
                Some("error"),
                serde_json::json!({
                    "stop": settings.stop,
                    "policy": format!("{:?}", settings.policy),
                }),
            );
            return Err(error);
        }
        self.settings = settings;
        self.mutation.persistence = MutationStep::Succeeded;
        crate::log::detailed(
            Level::Info,
            "settings.persisted",
            "settings persisted",
            None,
            None,
            Some("ok"),
            serde_json::json!({
                "stop": self.settings.stop,
                "policy": format!("{:?}", self.settings.policy),
            }),
        );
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
                let code = diagnostic_code(&error);
                self.mutation.code = Some(code);
                self.last_error_code = Some(code);
                let message = format!("{error:#}");
                self.last_error = Some(message.clone());
                self.mutation.message = message;
                if self.mutation.persistence == MutationStep::NotAttempted
                    && self.mutation.firmware == MutationStep::NotAttempted
                {
                    crate::log::detailed(
                        Level::Error,
                        "service.mutation_rejected",
                        self.mutation.message.clone(),
                        Some(format!("{code:?}")),
                        None,
                        Some("error"),
                        serde_json::json!({
                            "completed": false,
                            "persistence": format!("{:?}", self.mutation.persistence),
                            "firmware": format!("{:?}", self.mutation.firmware),
                            "read_back": format!("{:?}", self.mutation.read_back),
                        }),
                    );
                    return Response::Error {
                        message: self.mutation.message.clone(),
                        code: Some(code),
                    };
                }
            }
        }
        crate::log::detailed(
            if self.mutation.completed {
                Level::Info
            } else {
                Level::Error
            },
            "service.mutation_result",
            self.mutation.message.clone(),
            self.mutation.code.map(|code| format!("{code:?}")),
            None,
            Some(if self.mutation.completed {
                "ok"
            } else {
                "error"
            }),
            serde_json::json!({
                "completed": self.mutation.completed,
                "persistence": format!("{:?}", self.mutation.persistence),
                "firmware": format!("{:?}", self.mutation.firmware),
                "read_back": format!("{:?}", self.mutation.read_back),
            }),
        );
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
        let bytes_len = bytes.len();
        std::fs::write(&path, bytes)?;
        crate::log::detailed(
            Level::Info,
            "service.diagnostics_exported",
            "diagnostics bundle exported",
            None,
            None,
            Some("ok"),
            serde_json::json!({
                "file": path.file_name().map(|name| name.to_string_lossy().into_owned()),
                "bytes": bytes_len,
            }),
        );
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

fn command_name(command: &Command) -> &'static str {
    match command {
        Command::Status(_) => "get_status",
        Command::Diagnostics(_) => "get_diagnostics",
        Command::SetBand { .. } => "set_band",
        Command::SetPolicy { .. } => "set_policy",
        Command::Resolve { .. } => "resolve_conflict",
        Command::RestoreAuto { .. } => "restore_auto",
        Command::ApplyOnce { .. } => "apply_once",
        Command::AuthenticateBios { .. } => "authenticate_bios",
        Command::SetBiosSetting { .. } => "set_bios_setting",
        Command::Export { .. } => "export_diagnostics",
        Command::Shutdown => "shutdown",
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
                let message = format!("{error:#}");
                crate::log::error("service.worker_init_failed", message.clone());
                let _ = ready_send.send(Err(message));
                return;
            }
        };
        crate::log::info("service.worker_ready", "worker initialized and ready");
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
                    crate::log::info("service.shutdown_received", "shutdown command received");
                    worker.flush();
                    break;
                }
                Ok(command) => worker.handle(command),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    crate::log::warn(
                        "service.worker_channel_disconnected",
                        "command channel disconnected; worker loop ending",
                    );
                    break;
                }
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
        Err(error) => {
            let message = format!("worker readiness unavailable: {error}");
            crate::log::error("service.worker_readiness_timeout", message.clone());
            anyhow::bail!("{message}")
        }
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
        code: None,
        completed: false,
        persistence: MutationStep::NotAttempted,
        firmware: MutationStep::NotAttempted,
        read_back: MutationStep::NotAttempted,
        message: String::new(),
    }
}

fn diagnostic_code(error: &anyhow::Error) -> Code {
    use winbattery_core::provider::ProviderError;
    let context = error.downcast_ref::<Code>().copied();
    if context.is_some_and(|code| code != Code::FirmwareRead) {
        return context.unwrap();
    }
    match error.downcast_ref::<ProviderError>() {
        Some(ProviderError::Unavailable(_) | ProviderError::Unsupported(_)) => {
            Code::ProviderUnavailable
        }
        Some(ProviderError::Read(_)) => Code::FirmwareRead,
        Some(ProviderError::Write(_)) => Code::WriteUncertain,
        Some(ProviderError::Inventory(_)) => Code::BiosInventory,
        Some(ProviderError::Protocol(_)) => Code::FirmwareProtocol,
        None => context.unwrap_or(Code::Internal),
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod health_tests {
    use super::*;
    use winbattery_core::bios::BiosInventory;
    use winbattery_core::health::HealthTelemetry;
    use winbattery_core::provider::ProviderError;

    struct HealthProvider {
        health: Option<HealthTelemetry>,
        reads: usize,
        writes: Vec<ChargeMode>,
        mode: ChargeMode,
        fail_read: bool,
    }

    impl ChargeControl for HealthProvider {
        fn probe(&mut self) -> Result<Capabilities, ProviderError> {
            Ok(Capabilities {
                provider: "test".into(),
                supports_inhibit: true,
                supports_auto: true,
                requires_ac: false,
                quirks: vec![],
            })
        }
        fn read(&mut self) -> Result<ChargeState, ProviderError> {
            if self.fail_read {
                return Err(ProviderError::Read("test unavailable".into()));
            }
            Ok(ChargeState {
                mode: self.mode,
                percent: 90,
                percent_known: true,
                ac_online: true,
                charging: false,
                discharging: false,
                charge_rate_mw: None,
                remaining_seconds: None,
                remaining_mwh: None,
                full_charge_mwh: None,
                windows_code: None,
                bios: None,
                read_at_ms: now_ms(),
            })
        }
        fn read_health(&mut self) -> Option<HealthTelemetry> {
            self.reads += 1;
            self.health.clone()
        }
        fn write_mode(&mut self, mode: ChargeMode) -> Result<(), ProviderError> {
            self.writes.push(mode);
            self.mode = mode;
            Ok(())
        }
        fn read_inventory(&mut self) -> Result<BiosInventory, ProviderError> {
            Err(ProviderError::Inventory("test unavailable".into()))
        }
    }

    fn worker() -> Worker<HealthProvider> {
        Worker::initialize(
            HealthProvider {
                health: Some(HealthTelemetry {
                    designed_capacity_mwh: Some(40_000),
                    full_charge_capacity_mwh: Some(32_000),
                    cycles: Some(181),
                    read_at_ms: now_ms(),
                }),
                reads: 0,
                writes: vec![],
                mode: ChargeMode::Auto,
                fail_read: false,
            },
            Settings {
                stop: 80,
                policy: BiosPolicy::Always,
            },
            |_| Ok(()),
            Store::disabled(),
        )
        .unwrap()
    }

    #[test]
    fn old_status_json_has_unknown_health() {
        let status: StatusSnapshot = serde_json::from_str(
            r#"{
            "protocol_version":3,"service_version":"test","provider":null,"state":null,
            "band_stop":80,"band_resume":75,"policy":"always","effective":"monitor",
            "conflict":{"state":"clear"},"bios_features":[],
            "last_error":null,"updated_at_ms":1000
        }"#,
        )
        .unwrap();
        assert!(status.health.is_none());
    }

    #[test]
    fn health_cache_bounds_attempts_and_clears_failed_or_replaced_readings() {
        let mut worker = worker();
        let first = worker.provider.reads;
        assert!(worker.status().health.is_some());
        worker.tick(false).unwrap();
        worker.tick(false).unwrap();
        assert_eq!(worker.provider.reads, first);
        worker.health_attempt_at_ms = None;
        worker.provider.health = None;
        worker.tick(false).unwrap();
        assert!(worker.status().health.is_none());
        assert_eq!(worker.provider.reads, first + 1);
        assert!(worker.status().last_error.is_none());
        worker.tick(false).unwrap();
        assert_eq!(worker.provider.reads, first + 1);
        worker.health_attempt_at_ms = None;
        worker.provider.health = Some(HealthTelemetry {
            designed_capacity_mwh: Some(50_000),
            full_charge_capacity_mwh: Some(45_000),
            cycles: None,
            read_at_ms: now_ms(),
        });
        worker.tick(false).unwrap();
        assert_eq!(worker.status().health.unwrap().percent(), Some(90.0));
    }

    #[test]
    fn health_age_is_independent_and_never_changes_enforcement_evidence() {
        let mut worker = worker();
        worker.health.as_mut().unwrap().read_at_ms =
            now_ms() - winbattery_core::health::MAX_AGE_MS - 1;
        assert!(worker.status().health.is_none());
        worker.provider.health = None;
        worker.health_attempt_at_ms = None;
        worker.tick(true).unwrap();
        let status = worker.status();
        assert!(status.health.is_none());
        assert!(status.last_error.is_none());
        assert_eq!(
            status.effective,
            winbattery_core::policy::EffectiveMode::Enforce
        );
        assert_eq!(status.state.unwrap().full_charge_mwh, None);
        assert_eq!(worker.provider.writes, [ChargeMode::Inhibit]);
    }

    #[test]
    fn health_stale_future_and_control_failure_clear_cached_measurements() {
        let mut worker = worker();
        for at in [
            0,
            now_ms() - winbattery_core::health::MAX_AGE_MS - 1,
            now_ms() + 60_000,
        ] {
            worker.provider.health.as_mut().unwrap().read_at_ms = at;
            worker.health_attempt_at_ms = None;
            worker.tick(false).unwrap();
            assert!(worker.status().health.is_none());
            assert!(worker.status().last_error.is_none());
        }
        worker.provider.health.as_mut().unwrap().read_at_ms = now_ms();
        worker.health_attempt_at_ms = None;
        worker.tick(false).unwrap();
        assert!(worker.status().health.is_some());
        worker.provider.fail_read = true;
        assert!(worker.tick(false).is_err());
        assert!(worker.status().health.is_none());
        assert!(worker.status().last_error.is_some());
        assert!(worker.provider.writes.is_empty());
    }

    #[test]
    fn health_cache_refreshes_at_its_age_bound_and_keeps_its_original_sample_time() {
        let mut worker = worker();
        let initial = worker.health.clone().unwrap();
        let attempt = worker.health_attempt_at_ms.unwrap();
        worker.refresh_health(attempt + HEALTH_REFRESH_MS - 1);
        assert_eq!(worker.provider.reads, 1);
        assert_eq!(
            worker.health.as_ref().unwrap().read_at_ms,
            initial.read_at_ms
        );
        worker.provider.health = None;
        worker.refresh_health(attempt + HEALTH_REFRESH_MS);
        assert_eq!(worker.provider.reads, 2);
        assert!(worker.health.is_none());
        worker.refresh_health(attempt + HEALTH_REFRESH_MS + 1);
        assert_eq!(worker.provider.reads, 2);
    }
}
