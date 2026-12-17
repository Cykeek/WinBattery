use super::*;
use std::collections::VecDeque;
use winbattery_core::bios::{BiosAuthentication, BiosFeature, BiosFeatureKind, BiosInventory};
use winbattery_core::ipc::BiosPassword;
use winbattery_core::provider::{BiosWriteError, ProviderError};

#[test]
fn diagnostic_causes_survive_mutation_context() {
    use winbattery_core::error_codes::DiagnosticCode as Code;
    let code = |response: Response| match response {
        Response::Error { code, .. } => code,
        Response::Mutation(outcome) => outcome.code,
        other => panic!("unexpected response {other:?}"),
    };
    let mut failed_save = worker(BiosPolicy::Always);
    failed_save.save_settings = save_error;
    assert_eq!(
        code(response(&mut failed_save, |reply| Command::SetBand {
            stop: 85,
            reply
        })),
        Some(Code::SettingsSave)
    );
    let mut invalid = worker(BiosPolicy::Always);
    assert_eq!(
        code(response(&mut invalid, |reply| Command::SetBand {
            stop: 255,
            reply
        })),
        Some(Code::InvalidLimit)
    );
    let mut read = worker(BiosPolicy::Always);
    read.provider.fail_read = true;
    assert_eq!(
        code(response(&mut read, |reply| Command::ApplyOnce { reply })),
        Some(Code::FirmwareRead)
    );
    let mut uncertain = worker(BiosPolicy::Always);
    uncertain.provider.state.mode = ChargeMode::Auto;
    uncertain.provider.fail_after_write = true;
    assert_eq!(
        code(response(&mut uncertain, |reply| Command::ApplyOnce {
            reply
        })),
        Some(Code::ReadBackUnavailable)
    );
    let mut mismatch = worker(BiosPolicy::Always);
    mismatch.provider.state.mode = ChargeMode::Auto;
    mismatch.provider.ignore_write = true;
    assert_eq!(
        code(response(&mut mismatch, |reply| Command::ApplyOnce {
            reply
        })),
        Some(Code::WriteMismatch)
    );
}

#[test]
fn read_context_does_not_mask_a_typed_provider_cause() {
    let protocol = anyhow::Error::new(ProviderError::Protocol("invalid reply".into()))
        .context(Code::FirmwareRead);
    assert_eq!(diagnostic_code(&protocol), Code::FirmwareProtocol);
    let unavailable = anyhow::Error::new(ProviderError::Unavailable("missing provider".into()))
        .context(Code::FirmwareRead);
    assert_eq!(diagnostic_code(&unavailable), Code::ProviderUnavailable);
    let uncertain = anyhow::Error::new(ProviderError::Protocol("invalid reply".into()))
        .context(Code::ReadBackUnavailable);
    assert_eq!(diagnostic_code(&uncertain), Code::ReadBackUnavailable);
}

struct FakeProvider {
    probe_error: Option<ProviderError>,
    state: ChargeState,
    writes: Vec<ChargeMode>,
    ignore_write: bool,
    fail_read: bool,
    fail_after_write: bool,
    inventory_error: bool,
    bios_inventory: Option<BiosInventory>,
    auth_calls: usize,
    auth_error: Option<BiosWriteError>,
    bios_writes: Vec<String>,
    ignore_bios_write: bool,
    bios_write_unavailable: bool,
    bios_write_protocol: bool,
    bios_write_read_failure: bool,
    next_read: Option<ChargeState>,
    scripted_reads: VecDeque<ChargeState>,
}

impl ChargeControl for FakeProvider {
    fn probe(&mut self) -> std::result::Result<Capabilities, ProviderError> {
        if let Some(error) = self.probe_error.take() {
            return Err(error);
        }
        Ok(capabilities())
    }

    fn read(&mut self) -> std::result::Result<ChargeState, ProviderError> {
        if self.fail_read {
            return Err(ProviderError::Read("test read failure".into()));
        }
        if let Some(state) = self.scripted_reads.pop_front() {
            self.state = state.clone();
            return Ok(state);
        }
        if let Some(state) = self.next_read.take() {
            self.state = state;
        }
        self.state.read_at_ms = now_ms();
        Ok(self.state.clone())
    }

    fn write_mode(&mut self, mode: ChargeMode) -> std::result::Result<(), ProviderError> {
        self.writes.push(mode);
        if !self.ignore_write {
            self.state.mode = mode;
        }
        self.fail_read |= self.fail_after_write;
        Ok(())
    }

    fn read_inventory(&mut self) -> std::result::Result<BiosInventory, ProviderError> {
        if self.inventory_error {
            return Err(ProviderError::Inventory(
                "test inventory unavailable".into(),
            ));
        }
        if let Some(inventory) = &self.bios_inventory {
            return Ok(inventory.clone());
        }
        Ok(BiosInventory {
            model: "test".into(),
            sku: "test".into(),
            board: "test".into(),
            bios_version: "test".into(),
            settings: vec![],
            captured_at_ms: now_ms(),
            authentication: BiosAuthentication::NotRequired,
            edit_block_reason: None,
        })
    }

    fn authenticate_bios(
        &mut self,
        password: BiosPassword,
    ) -> std::result::Result<(), BiosWriteError> {
        self.auth_calls += 1;
        assert!(password.expose() == AUTH_MARKER);
        if let Some(error) = self.auth_error.take() {
            return Err(error);
        }
        let inventory = self.bios_inventory.as_mut().unwrap();
        assert!(inventory.authentication_target().is_some());
        inventory.authentication = BiosAuthentication::Authenticated;
        Ok(())
    }

    fn write_bios_setting(
        &mut self,
        id: &str,
        expected_current: &str,
        value: &str,
    ) -> std::result::Result<(), BiosWriteError> {
        if self.bios_write_unavailable {
            return Err(BiosWriteError::NotSubmitted(ProviderError::Unavailable(
                "BIOS interface unavailable".into(),
            )));
        }
        if self.bios_write_protocol {
            return Err(BiosWriteError::NotSubmitted(ProviderError::Protocol(
                "unexpected BIOS interface".into(),
            )));
        }
        if self.bios_write_read_failure {
            return Err(BiosWriteError::NotSubmitted(ProviderError::Read(
                "BIOS inventory read failed".into(),
            )));
        }
        let inventory = self.bios_inventory.as_mut().ok_or_else(|| {
            BiosWriteError::NotSubmitted(ProviderError::Write("no settings".into()))
        })?;
        let name = inventory
            .resolve_edit(id, expected_current, value)
            .map_err(|error| BiosWriteError::NotSubmitted(ProviderError::Write(error)))?
            .name
            .clone();
        self.bios_writes.push(id.into());
        if !self.ignore_bios_write {
            inventory
                .settings
                .iter_mut()
                .find(|s| s.name == name)
                .unwrap()
                .current = value.into();
        }
        Ok(())
    }
}

impl FakeProvider {
    fn new() -> Self {
        Self {
            probe_error: None,
            state: ChargeState {
                mode: ChargeMode::Inhibit,
                percent: 82,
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
            },
            writes: vec![],
            ignore_write: false,
            fail_read: false,
            fail_after_write: false,
            inventory_error: false,
            bios_inventory: None,
            auth_calls: 0,
            auth_error: None,
            bios_writes: Vec::new(),
            ignore_bios_write: false,
            bios_write_unavailable: false,
            bios_write_protocol: false,
            bios_write_read_failure: false,
            next_read: None,
            scripted_reads: VecDeque::new(),
        }
    }
}

fn capabilities() -> Capabilities {
    Capabilities {
        provider: "test".into(),
        supports_inhibit: true,
        supports_auto: true,
        requires_ac: false,
        quirks: vec![],
    }
}

fn feature() -> BiosFeature {
    BiosFeature {
        id: "test".into(),
        name: "test".into(),
        kind: BiosFeatureKind::ChargeLimit,
        current: "Disable".into(),
        possible: vec!["Disable".into(), "Enable".into()],
        enabled: false,
        enabled_known: true,
        status: None,
        read_only: false,
    }
}

fn save_ok(_: &Settings) -> std::io::Result<()> {
    Ok(())
}

fn save_error(_: &Settings) -> std::io::Result<()> {
    Err(std::io::Error::other("test save failure"))
}

#[test]
fn initial_read_failure_is_not_enforcement_and_recovers_without_writing() {
    let mut worker = Worker::initialize(
        FakeProvider {
            fail_read: true,
            ..FakeProvider::new()
        },
        Settings::default(),
        save_ok,
        Store::disabled(),
    )
    .unwrap();
    let status = worker.status();
    assert!(status.state.is_none());
    assert!(status.last_error.is_some());
    assert_eq!(
        status.effective,
        winbattery_core::policy::EffectiveMode::Monitor
    );
    worker.provider.fail_read = false;
    worker.tick(true).unwrap();
    let status = worker.status();
    assert!(status.state.is_some());
    assert!(status.last_error.is_none());
    assert_eq!(
        status.effective,
        winbattery_core::policy::EffectiveMode::Enforce
    );
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn failed_read_does_not_claim_enforcement_from_cached_evidence() {
    let mut worker = worker(BiosPolicy::Always);
    let before = worker.status();
    worker.provider.fail_read = true;
    assert!(worker.tick(true).is_err());
    let failed = worker.status();
    assert_eq!(failed.updated_at_ms, before.updated_at_ms);
    assert_eq!(failed.state.unwrap().mode, ChargeMode::Inhibit);
    assert!(failed.last_error.is_some());
    assert_eq!(
        failed.effective,
        winbattery_core::policy::EffectiveMode::Monitor
    );
    assert!(worker.provider.writes.is_empty());
    worker.provider.fail_read = false;
    worker.tick(true).unwrap();
    assert_eq!(
        worker.status().effective,
        winbattery_core::policy::EffectiveMode::Enforce
    );
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn stale_or_missing_reading_does_not_claim_enforcement() {
    let mut worker = worker(BiosPolicy::Always);
    worker.last_state.as_mut().unwrap().read_at_ms = now_ms().saturating_sub(20_000);
    assert_eq!(
        worker.status().effective,
        winbattery_core::policy::EffectiveMode::Monitor
    );
    worker.last_state = None;
    assert_eq!(
        worker.status().effective,
        winbattery_core::policy::EffectiveMode::Monitor
    );
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn energy_status_uses_only_fresh_cache_without_refreshing_battery_time() {
    use winbattery_core::energy::{EnergyChannel, EnergyTelemetry};

    let mut worker = worker(BiosPolicy::Always);
    let battery_at_ms = now_ms().saturating_sub(30_000);
    worker.last_state.as_mut().unwrap().read_at_ms = battery_at_ms;
    assert!(worker.status().energy.is_none());
    let mut legacy = serde_json::to_value(worker.status()).unwrap();
    legacy.as_object_mut().unwrap().remove("energy");
    assert!(
        serde_json::from_value::<StatusSnapshot>(legacy)
            .unwrap()
            .energy
            .is_none()
    );
    let telemetry = EnergyTelemetry {
        source: "test".into(),
        unit: "mWh / W".into(),
        measured_at_ms: now_ms(),
        channels: vec![EnergyChannel {
            name: "channel".into(),
            coverage: "test".into(),
            interval_ms: 1,
            energy_mwh: 1.0,
            average_watts: 1.0,
        }],
    };
    worker.energy_snapshot = Some(telemetry.clone());
    let status = worker.status();
    assert_eq!(status.energy, Some(telemetry));
    assert_eq!(status.updated_at_ms, battery_at_ms);
    assert_eq!(
        status.effective,
        winbattery_core::policy::EffectiveMode::Monitor
    );
    worker.energy_snapshot.as_mut().unwrap().channels[0].interval_ms = 0;
    assert!(worker.status().energy.is_none());
    worker.energy_snapshot.as_mut().unwrap().channels[0].interval_ms = 1;
    worker.energy_snapshot.as_mut().unwrap().measured_at_ms = now_ms().saturating_sub(30_000);
    assert!(worker.status().energy.is_none());
    worker.energy_snapshot.as_mut().unwrap().measured_at_ms = u64::MAX;
    assert!(worker.status().energy.is_none());
    assert_eq!(worker.status().updated_at_ms, battery_at_ms);
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn current_reading_requires_matching_fresh_timestamps_and_no_error() {
    let mut status = worker(BiosPolicy::Always).status();
    status.updated_at_ms = 100_000;
    status.state.as_mut().unwrap().read_at_ms = 100_000;
    assert!(status.reading_is_current(100_000));
    assert!(status.reading_is_current(115_000));
    assert!(!status.reading_is_current(115_001));
    assert!(!status.reading_is_current(99_999));
    status.last_error = Some("read failed".into());
    assert!(!status.reading_is_current(100_000));
    status.last_error = Some("write/read-back outcome unverified".into());
    assert!(!status.reading_is_current(100_000));
    status.last_error = None;
    status.state.as_mut().unwrap().read_at_ms = 99_999;
    assert!(!status.reading_is_current(100_000));
    status.updated_at_ms = 0;
    status.state.as_mut().unwrap().read_at_ms = 0;
    assert!(!status.reading_is_current(0));
    status.state = None;
    assert!(!status.reading_is_current(100_000));
}

fn worker(policy: BiosPolicy) -> Worker<FakeProvider> {
    let state = FakeProvider::new().state;
    let charging_sample = Some(sample_of(&state));
    let mut charging = ChargingDetector::new();
    let charging_report = charging.sample(&sample_of(&state));
    let mut rate_charging = ChargingDetector::new();
    let rate_flow = rate_charging.sample(&sample_of(&state)).flow;
    let rate_last_at_ms =
        (rate_flow == ChargeFlow::Charging && state.percent_known && state.percent <= 100)
            .then_some(state.read_at_ms);
    Worker {
        provider: FakeProvider {
            state: state.clone(),
            ..FakeProvider::new()
        },
        engine: Engine::new(ChargeBand::new(80, DEFAULT_DELTA).unwrap(), policy),
        capabilities: capabilities(),
        support: winbattery_core::provider::SupportState::Supported,
        inventory: None,
        inventory_at_ms: now_ms(),
        last_state: Some(state),
        health: None,
        health_attempt_at_ms: None,
        health_failure_logged: None,
        last_error: None,
        last_error_code: None,
        events: vec![],
        settings: Settings { stop: 80, policy },
        save_settings: save_ok,
        fail_open_attempted: false,
        restore_authorized: false,
        inventory_error: None,
        provider_error: None,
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
        energy: None,
        energy_snapshot: None,
        store: Store::disabled(),
    }
}

fn degrade(worker: &mut Worker<FakeProvider>) {
    worker
        .engine
        .record_write(ChargeMode::Auto, ChargeMode::Inhibit, 0);
    worker
        .engine
        .record_write(ChargeMode::Auto, ChargeMode::Inhibit, 1);
    assert!(worker.engine.is_degraded());
}

fn response(
    worker: &mut Worker<FakeProvider>,
    command: impl FnOnce(oneshot::Sender<Response>) -> Command,
) -> Response {
    let (send, mut receive) = oneshot::channel();
    worker.handle(command(send));
    receive.try_recv().unwrap()
}

fn succeeded(response: &Response) -> bool {
    matches!(response, Response::Ok)
        || matches!(response, Response::Mutation(outcome)
        if outcome.completed && ![outcome.persistence, outcome.firmware, outcome.read_back].iter().any(|step| matches!(step, MutationStep::Failed | MutationStep::Unknown)))
}

fn failed(response: &Response) -> bool {
    !succeeded(response)
}

#[test]
fn legacy_charge_state_defaults_optional_runtime_to_unknown() {
    let mut value = serde_json::to_value(ChargeState::unknown(1_000)).unwrap();
    let object = value.as_object_mut().unwrap();
    object.remove("remaining_seconds");
    let state: ChargeState = serde_json::from_value(value).unwrap();
    assert_eq!(state.remaining_seconds, None);
}

fn charging_rate_state(at_ms: u64, percent: u8) -> ChargeState {
    let mut state = ChargeState::unknown(at_ms);
    state.percent = percent;
    state.percent_known = true;
    state.ac_online = true;
    state.charging = true;
    state
}

fn observe_charging_rate(worker: &mut Worker<FakeProvider>, at_ms: u64, percent: u8) {
    let state = charging_rate_state(at_ms, percent);
    worker.validate_rate_read(&state);
    worker.set_state(state);
    worker.observe(at_ms);
}

fn populate_rate(worker: &mut Worker<FakeProvider>, start: u64) {
    for elapsed in (0..=240_000).step_by(5_000) {
        observe_charging_rate(worker, start + elapsed, 50 + (elapsed / 60_000) as u8);
    }
    assert!(worker.rates.current().is_some());
}

fn scripted_noncharging(at_ms: u64) -> ChargeState {
    let mut state = ChargeState::unknown(at_ms);
    state.mode = ChargeMode::Auto;
    state.percent_known = true;
    state.percent = 50;
    state.discharging = true;
    state
}

fn script_reads(worker: &mut Worker<FakeProvider>, states: impl IntoIterator<Item = ChargeState>) {
    worker.provider.scripted_reads.extend(states);
}

#[test]
fn rate_series_is_limited_to_the_current_contiguous_charging_session() {
    let mut worker = worker(BiosPolicy::Always);
    let start = now_ms() + 1;
    for elapsed in (0..=240_000).step_by(5_000) {
        observe_charging_rate(&mut worker, start + elapsed, 50 + (elapsed / 60_000) as u8);
    }
    assert!(worker.rates.current().unwrap() > 0.0);

    let mut held = ChargeState::unknown(start + 245_000);
    held.percent_known = true;
    held.percent = 54;
    held.ac_online = true;
    worker.set_state(held.clone());
    worker.observe(held.read_at_ms);
    assert!(worker.rates.is_empty());

    let mut discharging = held;
    discharging.read_at_ms += 5_000;
    discharging.ac_online = false;
    discharging.discharging = true;
    worker.set_state(discharging.clone());
    worker.observe(discharging.read_at_ms);
    assert!(worker.rates.is_empty());

    let mut unknown_percent = ChargeState::unknown(discharging.read_at_ms + 5_000);
    unknown_percent.percent = 55;
    unknown_percent.ac_online = false;
    unknown_percent.percent_known = false;
    worker.set_state(unknown_percent.clone());
    worker.observe(unknown_percent.read_at_ms);
    assert!(worker.rates.is_empty());

    let next_session = unknown_percent.read_at_ms + 5_000;
    observe_charging_rate(&mut worker, next_session, 70);
    for elapsed in (5_000..=240_000).step_by(5_000) {
        observe_charging_rate(
            &mut worker,
            next_session + elapsed,
            70 + (elapsed / 60_000) as u8,
        );
    }
    assert!(worker.rates.current().unwrap() > 0.0);
}

#[test]
fn rate_series_restarts_after_gap_backwards_time_and_read_error() {
    let mut worker = worker(BiosPolicy::Always);
    let start = now_ms() + 1;
    for elapsed in (0..=240_000).step_by(5_000) {
        observe_charging_rate(&mut worker, start + elapsed, 50 + (elapsed / 60_000) as u8);
    }
    assert!(worker.rates.current().is_some());

    observe_charging_rate(&mut worker, start + 260_000, 55);
    assert_eq!(worker.rates.len(), 1);
    assert!(worker.rates.series().points.is_empty());

    observe_charging_rate(&mut worker, start + 250_000, 56);
    assert_eq!(worker.rates.len(), 1);
    assert!(worker.rates.series().points.is_empty());

    for elapsed in (5_000..=240_000).step_by(5_000) {
        observe_charging_rate(
            &mut worker,
            start + 250_000 + elapsed,
            56 + (elapsed / 60_000) as u8,
        );
    }
    assert!(worker.rates.current().is_some());

    observe_charging_rate(&mut worker, start + 520_000, 60);
    assert_eq!(worker.rates.len(), 1);
    assert!(worker.rates.series().points.is_empty());

    for elapsed in (5_000..=240_000).step_by(5_000) {
        observe_charging_rate(
            &mut worker,
            start + 520_000 + elapsed,
            60 + (elapsed / 60_000) as u8,
        );
    }
    assert!(worker.rates.current().is_some());
    observe_charging_rate(&mut worker, start + 780_000, 65);
    assert_eq!(worker.rates.len(), 1);
    assert!(worker.rates.series().points.is_empty());
    worker.provider.fail_read = true;
    assert!(worker.tick(false).is_err());
    assert!(worker.rates.is_empty());
}

#[test]
fn successful_discarded_prechecks_break_rate_sessions_before_reentry() {
    let start = now_ms() + 1;
    let end = start + 240_000;

    let mut set_band = worker(BiosPolicy::Always);
    populate_rate(&mut set_band, start);
    script_reads(&mut set_band, [scripted_noncharging(end + 5_000)]);
    set_band.set_band(90).unwrap();
    script_reads(&mut set_band, [charging_rate_state(end + 10_000, 55)]);
    set_band.tick(false).unwrap();
    assert!(set_band.rates.series().points.is_empty());

    let mut retry = worker(BiosPolicy::Always);
    populate_rate(&mut retry, start);
    script_reads(
        &mut retry,
        [
            scripted_noncharging(end + 5_000),
            charging_rate_state(end + 10_000, 55),
        ],
    );
    retry.resolve(ConflictResolution::Retry).unwrap();
    assert_eq!(retry.rates.len(), 1);
    assert!(retry.status().rate.points.is_empty());

    let mut ac_required = worker(BiosPolicy::Always);
    populate_rate(&mut ac_required, start);
    ac_required.capabilities.requires_ac = true;
    let mut offline = scripted_noncharging(end + 5_000);
    offline.discharging = false;
    script_reads(&mut ac_required, [offline]);
    assert!(ac_required.set_band(90).is_err());
    assert!(ac_required.rates.is_empty());
}

#[test]
fn duplicate_tick_and_final_readback_preserve_a_charging_rate_series() {
    let start = now_ms() + 1;
    let mut duplicate_tick = worker(BiosPolicy::Always);
    populate_rate(&mut duplicate_tick, start);
    let before = duplicate_tick.rates.series();
    script_reads(
        &mut duplicate_tick,
        [charging_rate_state(start + 240_000, 54)],
    );
    duplicate_tick.tick(false).unwrap();
    assert_eq!(duplicate_tick.rates.series(), before);

    let mut readback = worker(BiosPolicy::Always);
    populate_rate(&mut readback, start);
    let before = readback.rates.series();
    let mut before_write = charging_rate_state(start + 240_000, 54);
    before_write.mode = ChargeMode::Inhibit;
    let mut before_write_again = before_write.clone();
    before_write_again.read_at_ms = start + 240_000;
    let mut after_write = before_write.clone();
    after_write.mode = ChargeMode::Auto;
    script_reads(
        &mut readback,
        [before_write, before_write_again, after_write],
    );
    readback.set_band(90).unwrap();
    assert_eq!(readback.rates.series(), before);
}

#[test]
fn discarded_reads_define_backward_and_gap_boundaries() {
    let start = now_ms() + 1;
    let end = start + 240_000;
    let mut backwards = worker(BiosPolicy::Always);
    populate_rate(&mut backwards, start);
    let mut before_write = charging_rate_state(end + 5_000, 55);
    before_write.mode = ChargeMode::Inhibit;
    let mut intermediate = before_write.clone();
    intermediate.read_at_ms = end + 4_000;
    let mut readback = before_write.clone();
    readback.mode = ChargeMode::Auto;
    readback.read_at_ms = end + 3_000;
    script_reads(&mut backwards, [before_write, intermediate, readback]);
    backwards.set_band(90).unwrap();
    assert!(backwards.rates.is_empty());

    let mut gap_boundary = worker(BiosPolicy::Always);
    populate_rate(&mut gap_boundary, start);
    let mut first_precheck = charging_rate_state(end + 5_000, 55);
    first_precheck.mode = ChargeMode::Auto;
    script_reads(&mut gap_boundary, [first_precheck]);
    gap_boundary.set_band(81).unwrap();
    let mut second_precheck = charging_rate_state(end + 20_001, 55);
    second_precheck.mode = ChargeMode::Auto;
    script_reads(&mut gap_boundary, [second_precheck]);
    gap_boundary.set_band(82).unwrap();
    assert!(gap_boundary.status().rate.points.is_empty());
}

#[test]
fn rate_series_accepts_canonical_capacity_charging_without_the_firmware_bit() {
    let mut worker = worker(BiosPolicy::Always);
    let start = now_ms() + 1;
    for elapsed in (0..=600_000).step_by(5_000) {
        let mut state = charging_rate_state(start + elapsed, 50 + (elapsed / 60_000) as u8);
        state.charging = false;
        state.remaining_mwh = Some(30_000 + (elapsed / 5_000) as u32);
        state.full_charge_mwh = Some(60_000);
        script_reads(&mut worker, [state]);
        worker.tick(false).unwrap();
    }
    assert_eq!(worker.charging_report.flow, ChargeFlow::Charging);
    assert!(worker.rates.current().is_some());
}

fn capacity_rate_worker(start_percent: u8) -> Worker<FakeProvider> {
    let mut worker = worker(BiosPolicy::Always);
    let start = now_ms() + 1;
    for elapsed in (0..=600_000).step_by(5_000) {
        let mut state =
            charging_rate_state(start + elapsed, start_percent + (elapsed / 60_000) as u8);
        state.charging = false;
        state.remaining_mwh = Some(30_000 + (elapsed / 5_000) as u32);
        state.full_charge_mwh = Some(60_000);
        script_reads(&mut worker, [state]);
        worker.tick(false).unwrap();
    }
    assert_eq!(worker.status().charging.flow, ChargeFlow::Charging);
    assert!(!worker.status().rate.points.is_empty());
    worker
}

#[test]
fn capacity_only_duplicate_discarded_set_band_preserves_canonical_and_full_rate() {
    let mut worker = capacity_rate_worker(50);
    let before = worker.status();
    script_reads(&mut worker, [before.state.clone().unwrap()]);
    worker.set_band(90).unwrap();
    let after = worker.status();
    assert_eq!(after.charging, before.charging);
    assert_eq!(after.rate, before.rate);
    assert_eq!(worker.settings.stop, 90);
    assert_eq!(worker.mutation.persistence, MutationStep::Succeeded);
    assert!(worker.provider.scripted_reads.is_empty());
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn capacity_only_duplicate_tick_preserves_canonical_and_full_rate() {
    let mut worker = capacity_rate_worker(50);
    let before = worker.status();
    script_reads(&mut worker, [before.state.clone().unwrap()]);
    worker.tick(false).unwrap();
    let after = worker.status();
    assert_eq!(after.charging, before.charging);
    assert_eq!(after.rate, before.rate);
    assert!(worker.provider.scripted_reads.is_empty());
    assert!(worker.provider.writes.is_empty());

    let mut telemetry = after.state.unwrap();
    telemetry.remaining_seconds = Some(1234);
    script_reads(&mut worker, [telemetry.clone()]);
    worker.tick(false).unwrap();
    assert_eq!(worker.status().state, Some(telemetry));
    assert_eq!(worker.status().charging, before.charging);
    assert_eq!(worker.status().rate, before.rate);
}

#[test]
fn capacity_only_duplicate_readback_preserves_canonical_and_full_rate() {
    let mut worker = capacity_rate_worker(50);
    let before = worker.status();
    let state = before.state.clone().unwrap();
    worker.engine.set_policy(BiosPolicy::MonitorOnly);
    worker.restore_authorized = true;
    script_reads(&mut worker, [state.clone(), state]);
    assert_eq!(
        worker
            .write_firmware(ChargeMode::Auto, WriteAuthorization::Restore)
            .unwrap(),
        ChargeMode::Auto
    );
    let after = worker.status();
    assert_eq!(after.charging, before.charging);
    assert_eq!(after.rate, before.rate);
    assert_eq!(worker.provider.writes, [ChargeMode::Auto]);
    assert_eq!(worker.mutation.firmware, MutationStep::Succeeded);
    assert_eq!(worker.mutation.read_back, MutationStep::Succeeded);
    assert!(worker.provider.scripted_reads.is_empty());
}

#[test]
fn capacity_only_discarded_sample_does_not_skip_primary_sampling() {
    let mut worker = capacity_rate_worker(50);
    let before = worker.status();
    let mut next = before.state.clone().unwrap();
    next.read_at_ms += 5_000;
    next.remaining_mwh = next.remaining_mwh.map(|value| value + 1);
    script_reads(&mut worker, [next.clone(), next.clone()]);
    worker.set_band(90).unwrap();
    assert_eq!(worker.status().charging, before.charging);
    worker.tick(false).unwrap();
    let after = worker.status();
    assert_eq!(after.charging.flow, ChargeFlow::Charging);
    assert_eq!(after.charging.at_ms, next.read_at_ms);
    assert_eq!(after.rate.points.len(), before.rate.points.len() + 1);
    assert_eq!(
        &after.rate.points[..before.rate.points.len()],
        before.rate.points
    );
    assert!(worker.provider.scripted_reads.is_empty());
}

#[test]
fn capacity_only_changed_sample_fields_are_resampled_by_both_detectors() {
    for field in 0..9 {
        let mut worker = capacity_rate_worker(50);
        let original = worker.status().state.unwrap();
        let mut changed = original.clone();
        match field {
            0 => changed.percent += 1,
            1 => changed.percent_known = false,
            2 => changed.ac_online = false,
            3 => changed.charging = true,
            4 => changed.discharging = true,
            5 => changed.remaining_mwh = changed.remaining_mwh.map(|value| value + 1),
            6 => changed.full_charge_mwh = Some(61_000),
            7 => changed.windows_code = Some(1),
            8 => changed.mode = ChargeMode::Inhibit,
            _ => unreachable!(),
        }
        script_reads(&mut worker, [changed.clone()]);
        let read = worker.read_state().unwrap();
        worker.set_state(read);
        assert!(worker.status().charging.trend_gap, "field {field}");
        let mut next = original;
        next.read_at_ms += 5_000;
        next.remaining_mwh = next.remaining_mwh.map(|value| value + 1);
        script_reads(&mut worker, [next]);
        worker.tick(false).unwrap();
        assert_eq!(worker.rate_flow, ChargeFlow::Held, "field {field}");
        assert_eq!(
            worker.status().charging.flow,
            ChargeFlow::Held,
            "field {field}"
        );
        assert!(worker.status().rate.points.is_empty(), "field {field}");
    }
}

#[test]
fn capacity_only_primary_write_reset_epochs_do_not_reuse_cached_charging() {
    for mismatch in [false, true] {
        let mut worker = capacity_rate_worker(70);
        let state = worker.status().state.unwrap();
        script_reads(&mut worker, [state.clone(), state.clone(), state]);
        if mismatch {
            worker.provider.ignore_write = true;
            assert!(
                worker
                    .write_firmware(ChargeMode::Inhibit, WriteAuthorization::Enforcement)
                    .is_err()
            );
            assert_eq!(worker.mutation.read_back, MutationStep::Failed);
        } else {
            worker.engine.set_policy(BiosPolicy::MonitorOnly);
            worker.restore_authorized = true;
            worker
                .write_firmware(ChargeMode::Auto, WriteAuthorization::Restore)
                .unwrap();
            assert_eq!(worker.mutation.read_back, MutationStep::Succeeded);
        }
        worker.tick(false).unwrap();
        assert_eq!(
            worker.status().charging.flow,
            ChargeFlow::Held,
            "mismatch {mismatch}"
        );
        assert!(
            worker.status().rate.points.is_empty(),
            "mismatch {mismatch}"
        );
        assert_eq!(worker.provider.writes.len(), 1);
        assert!(worker.provider.scripted_reads.is_empty());
    }
}

#[test]
fn capacity_only_rate_read_error_epoch_does_not_reuse_cached_charging() {
    let mut worker = capacity_rate_worker(50);
    let before = worker.status();
    worker.provider.fail_read = true;
    assert!(worker.set_band(90).is_err());
    worker.provider.fail_read = false;
    script_reads(&mut worker, [before.state.clone().unwrap()]);
    worker.tick(false).unwrap();
    assert_eq!(worker.status().charging, before.charging);
    assert_eq!(worker.rate_flow, ChargeFlow::Held);
    assert!(worker.status().rate.points.is_empty());
}

#[test]
fn capacity_only_invalid_noncharging_backward_and_gap_reads_still_reset_rate() {
    for boundary in 0..5 {
        let mut worker = capacity_rate_worker(50);
        let before = worker.status();
        let mut state = before.state.clone().unwrap();
        match boundary {
            0 => state.percent_known = false,
            1 => state.percent = 101,
            2 => state.ac_online = false,
            3 => state.read_at_ms -= 1,
            4 => state.read_at_ms += GAP_MS + 1,
            _ => unreachable!(),
        }
        script_reads(&mut worker, [state]);
        worker.set_band(90).unwrap();
        assert_eq!(
            worker.status().charging,
            before.charging,
            "boundary {boundary}"
        );
        assert!(
            worker.status().rate.points.is_empty(),
            "boundary {boundary}"
        );
    }
}

#[test]
fn dry_run_never_performs_fail_open_writes() {
    let mut worker = worker(BiosPolicy::Always);
    degrade(&mut worker);
    worker.tick(false).unwrap();
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn raising_a_limit_in_monitor_mode_does_not_write() {
    let mut worker = worker(BiosPolicy::MonitorOnly);
    worker.engine.set_features(vec![feature()]);
    worker.set_band(90).unwrap();
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn raising_a_limit_while_degraded_does_not_write() {
    let mut worker = worker(BiosPolicy::Always);
    worker.engine.set_features(vec![feature()]);
    degrade(&mut worker);
    worker.set_band(90).unwrap();
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn release_mismatch_is_an_error_not_write_ok() {
    let mut worker = worker(BiosPolicy::Always);
    worker.engine.set_features(vec![feature()]);
    worker.provider.ignore_write = true;
    assert!(worker.set_band(90).is_err());
    assert!(!worker.events.iter().any(|event| event.kind == "write_ok"));
}

#[test]
fn read_back_failure_after_release_is_not_acknowledged() {
    let mut worker = worker(BiosPolicy::Always);
    worker.engine.set_features(vec![feature()]);
    worker.provider.fail_after_write = true;
    let result = response(&mut worker, |reply| Command::SetBand { stop: 90, reply });
    assert!(failed(&result));
    assert_eq!(worker.provider.writes, vec![ChargeMode::Auto]);
    assert!(!worker.events.iter().any(|event| event.kind == "write_ok"));
}

#[test]
fn use_bios_persists_monitor_only() {
    let mut worker = worker(BiosPolicy::Always);
    let result = response(&mut worker, |reply| Command::Resolve {
        resolution: ConflictResolution::UseBios,
        reply,
    });
    assert!(succeeded(&result));
    assert_eq!(worker.settings.policy, BiosPolicy::MonitorOnly);
    assert_eq!(worker.engine.policy(), BiosPolicy::MonitorOnly);
    worker.tick(true).unwrap();
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn unavailable_restore_cannot_save_policy_or_write_firmware() {
    fn unexpected_save(_: &Settings) -> std::io::Result<()> {
        panic!("blocked Restore must not invoke persistence");
    }

    for case in 0..7 {
        let mut worker = worker(BiosPolicy::Always);
        worker.save_settings = unexpected_save;
        match case {
            0 => worker.capabilities.supports_auto = false,
            1 => worker.capabilities.supports_inhibit = false,
            2 => worker.provider_error = Some("provider unavailable".into()),
            3 => worker.write_uncertain = Some("previous write unconfirmed".into()),
            4 => degrade(&mut worker),
            5 => {
                worker.settings.policy = BiosPolicy::MonitorOnly;
                worker.engine.set_policy(BiosPolicy::MonitorOnly);
            }
            6 => {
                worker.capabilities.supports_auto = false;
                worker.capabilities.supports_inhibit = false;
                worker.provider.fail_read = true;
                worker.last_state = None;
            }
            _ => unreachable!(),
        }
        let policy = worker.settings.policy;
        let result = response(&mut worker, |reply| Command::RestoreAuto { reply });
        assert!(
            matches!(result, Response::Error { .. }),
            "case {case}: {result:?}"
        );
        assert_eq!(worker.settings.policy, policy);
        assert_eq!(worker.engine.policy(), policy);
        assert_eq!(worker.settings.stop, 80);
        assert!(!worker.restore_authorized);
        assert_eq!(worker.mutation.persistence, MutationStep::NotAttempted);
        assert_eq!(worker.mutation.firmware, MutationStep::NotAttempted);
        assert_eq!(worker.mutation.read_back, MutationStep::NotAttempted);
        assert!(worker.provider.writes.is_empty());
        assert!(worker.provider.bios_writes.is_empty());
    }
}

#[test]
fn successful_restore_reads_back_then_enters_monitor_only() {
    let mut worker = worker(BiosPolicy::Always);
    let result = response(&mut worker, |reply| Command::RestoreAuto { reply });
    assert!(succeeded(&result));
    assert_eq!(worker.provider.writes, vec![ChargeMode::Auto]);
    assert_eq!(worker.engine.policy(), BiosPolicy::MonitorOnly);
    assert_eq!(worker.settings.policy, BiosPolicy::MonitorOnly);
    assert!(worker.events.iter().any(|event| event.kind == "write_ok"));
}

#[test]
fn restore_read_back_failure_reports_saved_policy_without_success() {
    let mut worker = worker(BiosPolicy::Always);
    worker.provider.fail_after_write = true;
    let result = response(&mut worker, |reply| Command::RestoreAuto { reply });
    let Response::Mutation(outcome) = result else {
        panic!("expected partial Restore outcome");
    };
    assert!(!outcome.completed);
    assert_eq!(outcome.persistence, MutationStep::Succeeded);
    assert_eq!(outcome.firmware, MutationStep::Succeeded);
    assert_eq!(outcome.read_back, MutationStep::Unknown);
    assert_eq!(worker.settings.policy, BiosPolicy::MonitorOnly);
    assert_eq!(worker.engine.policy(), BiosPolicy::MonitorOnly);
    assert_eq!(worker.provider.writes, [ChargeMode::Auto]);
    assert!(!worker.restore_authorized);
}

#[test]
fn policy_save_failure_leaves_policy_unchanged() {
    let mut worker = worker(BiosPolicy::Always);
    worker.save_settings = save_error;
    let result = response(&mut worker, |reply| Command::SetPolicy {
        policy: BiosPolicy::MonitorOnly,
        reply,
    });
    assert!(failed(&result));
    assert_eq!(worker.engine.policy(), BiosPolicy::Always);
    assert_eq!(worker.settings.policy, BiosPolicy::Always);
}

#[test]
fn save_failure_does_not_change_the_band_or_write_firmware() {
    let mut worker = worker(BiosPolicy::Always);
    worker.save_settings = save_error;
    let result = response(&mut worker, |reply| Command::SetBand { stop: 90, reply });
    assert!(failed(&result));
    assert_eq!(worker.settings.stop, 80);
    assert_eq!(worker.engine.band().stop, 80);
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn restore_save_failure_cannot_write_firmware() {
    let mut worker = worker(BiosPolicy::Always);
    worker.save_settings = save_error;
    let result = response(&mut worker, |reply| Command::RestoreAuto { reply });
    assert!(failed(&result));
    assert!(worker.provider.writes.is_empty());
    assert_eq!(worker.engine.policy(), BiosPolicy::Always);
}

#[test]
fn read_failure_cannot_acknowledge_a_mutation() {
    let mut worker = worker(BiosPolicy::Always);
    worker.provider.fail_read = true;
    let result = response(&mut worker, |reply| Command::SetPolicy {
        policy: BiosPolicy::Automatic,
        reply,
    });
    assert!(failed(&result));
}

#[test]
fn fail_open_is_attempted_only_once_until_explicit_retry() {
    let mut worker = worker(BiosPolicy::Always);
    worker.provider.ignore_write = true;
    degrade(&mut worker);
    let _ = worker.tick(true);
    let _ = worker.tick(true);
    let _ = worker.tick(true);
    assert_eq!(worker.provider.writes, vec![ChargeMode::Auto]);
}

#[test]
fn restore_in_monitor_mode_is_denied_without_a_write() {
    let mut worker = worker(BiosPolicy::MonitorOnly);
    let result = response(&mut worker, |reply| Command::RestoreAuto { reply });
    assert!(failed(&result));
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn capability_ac_requirement_denies_limit_raise_without_adapter() {
    let mut worker = worker(BiosPolicy::Always);
    worker.capabilities.requires_ac = true;
    worker.provider.state.ac_online = false;
    assert!(worker.set_band(90).is_err());
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn unreadable_fresh_state_denies_limit_raise_before_write() {
    let mut worker = worker(BiosPolicy::Always);
    worker.provider.fail_read = true;
    assert!(worker.set_band(90).is_err());
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn degraded_entry_when_already_auto_does_not_arm_a_later_recovery() {
    let mut worker = worker(BiosPolicy::Always);
    worker.provider.state.mode = ChargeMode::Auto;
    degrade(&mut worker);
    worker.tick(true).unwrap();
    worker.provider.state.mode = ChargeMode::Inhibit;
    worker.tick(true).unwrap();
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn optional_inventory_failure_does_not_disable_charge_control() {
    let provider = FakeProvider {
        inventory_error: true,
        ..FakeProvider::new()
    };
    let mut worker = Worker::initialize(
        provider,
        Settings {
            stop: 80,
            policy: BiosPolicy::Always,
        },
        save_ok,
        Store::disabled(),
    )
    .unwrap();
    assert!(worker.inventory.is_none());
    assert!(worker.inventory_error.is_some());
    assert!(worker.status().provider.is_some());
    worker.tick(true).unwrap();
}

#[test]
fn support_distinguishes_explicit_rejection_from_probe_failure_and_empty_bios() {
    use winbattery_core::provider::SupportState;
    for (error, expected) in [
        (None, SupportState::Supported),
        (
            Some(ProviderError::Unsupported("unverified profile".into())),
            SupportState::Unsupported,
        ),
        (
            Some(ProviderError::Unavailable("access denied".into())),
            SupportState::Unknown,
        ),
        (
            Some(ProviderError::Read("temporary failure".into())),
            SupportState::Unknown,
        ),
        (
            Some(ProviderError::Protocol("unknown phase".into())),
            SupportState::Unknown,
        ),
    ] {
        let worker = Worker::initialize(
            FakeProvider {
                probe_error: error,
                ..FakeProvider::new()
            },
            Settings {
                stop: 80,
                policy: BiosPolicy::MonitorOnly,
            },
            save_ok,
            Store::disabled(),
        )
        .unwrap();
        let status = worker.status();
        assert_eq!(status.charge_support.state, expected);
        assert!(status.charge_support.reported_at_ms > 0);
        assert!(status.bios_features.is_empty());
        assert!(worker.provider.writes.is_empty());
    }
}

#[test]
fn unsupported_without_battery_reading_still_reports_fresh_support_evidence() {
    use crate::provider::Provider;
    use winbattery_core::provider::SupportState;
    let worker = Worker::initialize(
        Provider::Unsupported("unverified profile".into()),
        Settings {
            stop: 80,
            policy: BiosPolicy::MonitorOnly,
        },
        save_ok,
        Store::disabled(),
    )
    .unwrap();
    let status = worker.status();
    assert_eq!(status.charge_support.state, SupportState::Unsupported);
    assert!(status.charge_support.reported_at_ms > 0);
    assert!(status.provider.is_none());
    assert!(status.state.is_none());
    assert_eq!(status.updated_at_ms, 0);
    assert!(status.inventory_error.is_some());
    assert_eq!(
        status.effective,
        winbattery_core::policy::EffectiveMode::Monitor
    );
}

#[test]
fn partial_completion_reports_persisted_but_unconfirmed_write() {
    let mut worker = worker(BiosPolicy::Always);
    worker.provider.fail_after_write = true;
    let result = response(&mut worker, |reply| Command::SetBand { stop: 90, reply });
    let Response::Mutation(outcome) = result else {
        panic!("expected detailed mutation response");
    };
    assert_eq!(outcome.persistence, MutationStep::Succeeded);
    assert_ne!(outcome.firmware, MutationStep::NotAttempted);
    assert_ne!(outcome.read_back, MutationStep::Succeeded);
}

fn bios_fixture() -> BiosInventory {
    BiosInventory {
        model: "test".into(),
        sku: String::new(),
        board: String::new(),
        bios_version: String::new(),
        captured_at_ms: 0,
        authentication: BiosAuthentication::NotRequired,
        edit_block_reason: None,
        settings: vec![winbattery_core::bios::BiosSetting {
            name: "Battery Care".into(),
            path: String::new(),
            current: "Enable".into(),
            possible: vec!["Enable".into(), "Disable".into()],
            read_only: false,
            security_level: 0,
            display_in_ui: true,
            edit_block_reason: None,
        }],
    }
}

const AUTH_MARKER: &str = "synthetic-auth-marker";

fn locked_worker(policy: BiosPolicy) -> Worker<FakeProvider> {
    let mut worker = worker(policy);
    worker.provider.bios_inventory = Some(BiosInventory {
        authentication: BiosAuthentication::Required,
        ..bios_fixture()
    });
    worker.refresh_inventory(now_ms());
    worker
}

fn authenticate(worker: &mut Worker<FakeProvider>, input: &str) -> Response {
    response(worker, |reply| Command::AuthenticateBios {
        password: BiosPassword::new(input.into()),
        reply,
    })
}

#[test]
fn bios_auth_rejects_invalid_input_monitor_policy_and_stale_readings_before_provider() {
    let mut stale = locked_worker(BiosPolicy::Always);
    stale.last_state.as_mut().unwrap().read_at_ms = 0;
    for (mut worker, input) in [
        (locked_worker(BiosPolicy::Always), ""),
        (locked_worker(BiosPolicy::Always), "invalid\n"),
        (locked_worker(BiosPolicy::MonitorOnly), AUTH_MARKER),
        (stale, AUTH_MARKER),
    ] {
        assert!(matches!(
            authenticate(&mut worker, input),
            Response::Error {
                code: Some(Code::BiosEditRejected),
                ..
            }
        ));
        assert_eq!(worker.provider.auth_calls, 0);
        assert!(worker.provider.bios_writes.is_empty());
        assert_eq!(
            worker.status().bios_authentication,
            BiosAuthentication::Required
        );
    }
}

#[test]
fn bios_auth_unlocks_edit_only_after_confirmation_then_reads_back() {
    let mut worker = locked_worker(BiosPolicy::Always);
    let status = worker.status();
    assert_eq!(status.bios_authentication, BiosAuthentication::Required);
    assert!(status.bios_controls[0].blocked_reason.is_some());
    let edit = |reply| Command::SetBiosSetting {
        id: status.bios_controls[0].id.clone(),
        expected_current: "Enable".into(),
        value: "Disable".into(),
        reply,
    };
    let mut locked = locked_worker(BiosPolicy::Always);
    assert!(failed(&response(&mut locked, edit)));
    assert!(locked.provider.bios_writes.is_empty());
    assert_eq!(locked.provider.auth_calls, 0);
    assert!(matches!(
        authenticate(&mut worker, AUTH_MARKER),
        Response::Ok
    ));
    let status = worker.status();
    assert_eq!(
        status.bios_authentication,
        BiosAuthentication::Authenticated
    );
    assert!(status.bios_controls[0].blocked_reason.is_none());
    assert_eq!(status.bios_controls[0].current, "Enable");
    assert!(worker.provider.bios_writes.is_empty());
    assert!(succeeded(&response(&mut worker, edit)));
    assert_eq!(worker.mutation.firmware, MutationStep::Succeeded);
    assert_eq!(worker.mutation.read_back, MutationStep::Succeeded);
    assert_eq!(worker.provider.auth_calls, 1);
    assert_eq!(
        worker.provider.bios_writes,
        [status.bios_controls[0].id.clone()]
    );
    assert_eq!(worker.status().bios_controls[0].current, "Disable");
}

#[test]
fn bios_auth_provider_success_without_inventory_confirmation_is_not_success() {
    let mut worker = locked_worker(BiosPolicy::Always);
    worker.provider.inventory_error = true;
    assert!(failed(&authenticate(&mut worker, AUTH_MARKER)));
    assert_eq!(worker.provider.auth_calls, 1);
    let status = worker.status();
    assert_eq!(status.bios_authentication, BiosAuthentication::Unknown);
    assert!(status.inventory_error.is_some());
    assert!(status.bios_controls.is_empty());
}

#[test]
fn bios_auth_failure_redacts_provider_detail_from_reply_and_diagnostics() {
    let mut worker = locked_worker(BiosPolicy::Always);
    worker.provider.auth_error = Some(BiosWriteError::NotSubmitted(ProviderError::Write(
        AUTH_MARKER.into(),
    )));
    let result = authenticate(&mut worker, AUTH_MARKER);
    assert!(matches!(
        result,
        Response::Error {
            code: Some(Code::BiosEditRejected),
            ..
        }
    ));
    let wire = serde_json::to_string(&(result, worker.diagnostics())).unwrap();
    assert!(!wire.contains(AUTH_MARKER));
    assert_eq!(worker.provider.auth_calls, 1);
    assert!(worker.write_uncertain.is_none());
    let status = worker.status();
    assert_eq!(status.bios_authentication, BiosAuthentication::Required);
    assert!(status.bios_controls[0].blocked_reason.is_some());
}

#[test]
fn bios_auth_rejection_keeps_service_writable_for_an_explicit_retry() {
    let mut worker = locked_worker(BiosPolicy::Always);
    worker.provider.auth_error = Some(BiosWriteError::NotSubmitted(ProviderError::Write(
        "SetBIOSSetting rejected the request with code 6; no retry performed".into(),
    )));
    let rejected = authenticate(&mut worker, AUTH_MARKER);
    assert!(matches!(
        rejected,
        Response::Error {
            code: Some(Code::BiosEditRejected),
            ..
        }
    ));
    assert!(worker.write_uncertain.is_none());
    let status = worker.status();
    assert_eq!(status.bios_authentication, BiosAuthentication::Required);
    assert_eq!(
        status.effective,
        winbattery_core::policy::EffectiveMode::Enforce
    );
    assert!(status.provider_error.is_none());
    assert!(matches!(
        authenticate(&mut worker, AUTH_MARKER),
        Response::Ok
    ));
    assert_eq!(worker.provider.auth_calls, 2);
    assert_eq!(
        worker.status().bios_authentication,
        BiosAuthentication::Authenticated
    );
}

#[test]
fn bios_auth_submitted_uncertainty_blocks_resubmission_and_retry_never_replays() {
    let mut worker = locked_worker(BiosPolicy::Always);
    worker.provider.auth_error = Some(BiosWriteError::Submitted(ProviderError::Write(
        AUTH_MARKER.into(),
    )));
    let result = authenticate(&mut worker, AUTH_MARKER);
    assert!(matches!(
        result,
        Response::Error {
            code: Some(Code::BiosWriteUncertain),
            ..
        }
    ));
    let wire = serde_json::to_string(&(result, worker.diagnostics())).unwrap();
    assert!(!wire.contains(AUTH_MARKER));
    let status = worker.status();
    assert_eq!(status.provider_error_code, Some(Code::BiosWriteUncertain));
    assert_eq!(
        status.effective,
        winbattery_core::policy::EffectiveMode::Monitor
    );
    assert!(failed(&authenticate(&mut worker, AUTH_MARKER)));
    worker.resolve(ConflictResolution::Retry).unwrap();
    assert_eq!(worker.provider.auth_calls, 1);
    assert!(worker.provider.bios_writes.is_empty());
    assert_eq!(
        worker.status().bios_authentication,
        BiosAuthentication::Required
    );
}

#[test]
fn battery_only_status_hides_unrelated_bios_and_commands_cannot_write_them() {
    for name in [
        "Secure Boot",
        "Fan Always On",
        "USB Boot",
        "USB Charge Limit",
    ] {
        let mut worker = worker(BiosPolicy::Always);
        let mut inventory = bios_fixture();
        let mut unrelated = inventory.settings[0].clone();
        unrelated.name = name.into();
        let id = unrelated.id();
        inventory.settings.push(unrelated);
        worker.inventory = Some(inventory.clone());
        worker.provider.bios_inventory = Some(inventory);
        assert_eq!(worker.status().bios_controls.len(), 1, "{name}");
        assert_eq!(worker.status().bios_controls[0].name, "Battery Care");
        let result = response(&mut worker, |reply| Command::SetBiosSetting {
            id,
            expected_current: "Enable".into(),
            value: "Disable".into(),
            reply,
        });
        assert!(failed(&result), "{name}");
        assert!(worker.provider.bios_writes.is_empty(), "{name}");
        assert!(worker.provider.writes.is_empty(), "{name}");
    }
}

#[test]
fn bios_edit_validates_fresh_metadata_then_reads_back() {
    let mut worker = worker(BiosPolicy::Always);
    let inventory = bios_fixture();
    let id = inventory.settings[0].id();
    worker.provider.bios_inventory = Some(inventory);
    let result = response(&mut worker, |reply| Command::SetBiosSetting {
        id: id.clone(),
        expected_current: "Enable".into(),
        value: "Disable".into(),
        reply,
    });
    assert!(succeeded(&result));
    assert_eq!(worker.provider.bios_writes, vec![id]);
    assert_eq!(worker.status().bios_controls[0].current, "Disable");
}

#[test]
fn bios_pre_submit_provider_refusal_is_not_an_uncertain_write() {
    let mut worker = worker(BiosPolicy::Always);
    let inventory = bios_fixture();
    let id = inventory.settings[0].id();
    worker.inventory = Some(inventory.clone());
    worker.provider.bios_inventory = Some(inventory);
    worker.provider.bios_write_unavailable = true;

    let result = response(&mut worker, |reply| Command::SetBiosSetting {
        id,
        expected_current: "Enable".into(),
        value: "Disable".into(),
        reply,
    });

    let Response::Error { code, .. } = result else {
        panic!("expected a rejected mutation response");
    };
    assert_eq!(code, Some(Code::ProviderUnavailable));
    assert_eq!(worker.mutation.firmware, MutationStep::NotAttempted);
    assert!(!worker.mutation.completed);
    assert!(worker.write_uncertain.is_none());
    assert!(worker.provider.bios_writes.is_empty());
}

#[test]
fn bios_pre_submit_interface_failure_uses_protocol_cause() {
    let mut worker = worker(BiosPolicy::Always);
    let inventory = bios_fixture();
    let id = inventory.settings[0].id();
    worker.inventory = Some(inventory.clone());
    worker.provider.bios_inventory = Some(inventory);
    worker.provider.bios_write_protocol = true;

    let result = response(&mut worker, |reply| Command::SetBiosSetting {
        id,
        expected_current: "Enable".into(),
        value: "Disable".into(),
        reply,
    });

    let Response::Error { code, .. } = result else {
        panic!("expected a rejected mutation response");
    };
    assert_eq!(code, Some(Code::FirmwareProtocol));
    assert_eq!(worker.mutation.firmware, MutationStep::NotAttempted);
    assert!(worker.write_uncertain.is_none());
}

#[test]
fn bios_pre_submit_inventory_read_failure_uses_firmware_read_cause() {
    let mut worker = worker(BiosPolicy::Always);
    let inventory = bios_fixture();
    let id = inventory.settings[0].id();
    worker.inventory = Some(inventory.clone());
    worker.provider.bios_inventory = Some(inventory);
    worker.provider.bios_write_read_failure = true;

    let result = response(&mut worker, |reply| Command::SetBiosSetting {
        id,
        expected_current: "Enable".into(),
        value: "Disable".into(),
        reply,
    });

    let Response::Error { code, .. } = result else {
        panic!("expected a rejected mutation response");
    };
    assert_eq!(code, Some(Code::FirmwareRead));
    assert_eq!(worker.mutation.firmware, MutationStep::NotAttempted);
    assert!(worker.write_uncertain.is_none());
}

#[test]
fn bios_unknown_value_stale_current_policy_and_metadata_deny_writes() {
    for case in 0..5 {
        let mut worker = worker(BiosPolicy::Always);
        let mut inventory = bios_fixture();
        let id = inventory.settings[0].id();
        if case == 0 {
            inventory.edit_block_reason = Some("unknown authentication".into());
        }
        if case == 1 {
            worker.engine.set_policy(BiosPolicy::MonitorOnly);
        }
        if case == 2 {
            degrade(&mut worker);
        }
        worker.provider.bios_inventory = Some(inventory);
        let result = response(&mut worker, |reply| Command::SetBiosSetting {
            id,
            expected_current: if case == 3 { "stale" } else { "Enable" }.into(),
            value: if case == 4 { "invalid" } else { "Disable" }.into(),
            reply,
        });
        assert!(failed(&result), "case {case}");
        assert!(worker.provider.bios_writes.is_empty(), "case {case}");
    }
}

#[test]
fn retry_after_uncertain_bios_edit_never_publishes_pre_edit_inventory() {
    for unavailable in [false, true] {
        let mut worker = worker(BiosPolicy::Always);
        worker.inventory = Some(bios_fixture());
        worker.inventory_at_ms = now_ms();
        worker.write_uncertain = Some("BIOS write outcome unknown".into());
        worker.write_uncertain_code = Some(Code::BiosWriteUncertain);
        let mut actual = bios_fixture();
        actual.settings[0].current = "Disable".into();
        worker.provider.bios_inventory = Some(actual);
        worker.provider.inventory_error = unavailable;

        worker.resolve(ConflictResolution::Retry).unwrap();
        let status = worker.status();
        assert!(worker.provider.bios_writes.is_empty());
        if unavailable {
            assert!(status.inventory_error.is_some());
            assert!(status.bios_controls.is_empty() && status.bios_features.is_empty());
        } else {
            assert_eq!(status.bios_controls[0].current, "Disable");
        }
    }
}

#[test]
fn bios_accepted_mismatch_reports_partial_result_without_retry() {
    let mut worker = worker(BiosPolicy::Always);
    let inventory = bios_fixture();
    let id = inventory.settings[0].id();
    worker.provider.bios_inventory = Some(inventory);
    worker.provider.ignore_bios_write = true;
    let result = response(&mut worker, |reply| Command::SetBiosSetting {
        id,
        expected_current: "Enable".into(),
        value: "Disable".into(),
        reply,
    });
    let Response::Mutation(outcome) = result else {
        panic!("expected partial outcome");
    };
    assert_eq!(outcome.firmware, MutationStep::Succeeded);
    assert_eq!(outcome.read_back, MutationStep::Failed);
    assert_eq!(worker.provider.bios_writes.len(), 1);
}

#[test]
fn fresh_state_must_still_authorize_an_enforcement_write() {
    for ac_online in [false, true] {
        let mut worker = worker(BiosPolicy::Always);
        worker.provider.state.mode = ChargeMode::Auto;
        let mut fresh = worker.provider.state.clone();
        fresh.ac_online = ac_online;
        fresh.percent = 60;
        worker.provider.next_read = Some(fresh);
        assert!(
            worker
                .write_firmware(ChargeMode::Inhibit, WriteAuthorization::Enforcement)
                .is_err()
        );
        assert!(worker.provider.writes.is_empty());
    }
}

#[test]
fn use_bios_save_failure_preserves_enforcement_and_restart_preserves_success() {
    let mut worker = worker(BiosPolicy::Always);
    worker.save_settings = save_error;
    let result = response(&mut worker, |reply| Command::Resolve {
        resolution: ConflictResolution::UseBios,
        reply,
    });
    assert!(failed(&result));
    assert_eq!(worker.engine.policy(), BiosPolicy::Always);
    worker.save_settings = save_ok;
    worker.resolve(ConflictResolution::UseBios).unwrap();
    let mut restarted = Worker::initialize(
        FakeProvider::new(),
        worker.settings,
        save_ok,
        Store::disabled(),
    )
    .unwrap();
    restarted.tick(true).unwrap();
    assert_eq!(restarted.engine.policy(), BiosPolicy::MonitorOnly);
    assert!(restarted.provider.writes.is_empty());
}

#[test]
fn worker_initialization_failure_reaches_the_host() {
    let result =
        spawn_worker_with::<FakeProvider>(|| anyhow::bail!("injected initialization failure"));
    let error = result.expect_err("host must not report a ready worker");
    assert!(
        error
            .to_string()
            .contains("injected initialization failure")
    );
}

#[test]
fn ready_worker_accepts_status_and_shuts_down() {
    let (handle, commands) = spawn_worker_with(|| {
        Worker::initialize(
            FakeProvider::new(),
            Settings {
                stop: 80,
                policy: BiosPolicy::MonitorOnly,
            },
            save_ok,
            Store::disabled(),
        )
    })
    .unwrap();
    let (send, mut receive) = oneshot::channel();
    commands.send(Command::Status(send)).unwrap();
    commands.send(Command::Shutdown).unwrap();
    handle.join().unwrap();
    assert!(matches!(receive.try_recv().unwrap(), Response::Status(_)));
}

#[test]
fn abandoned_mutation_does_not_execute_later_from_the_queue() {
    let mut worker = worker(BiosPolicy::Always);
    let (reply, response) = oneshot::channel();
    drop(response);
    worker.handle(Command::SetBand { stop: 90, reply });
    assert_eq!(worker.settings.stop, 80);
    assert!(worker.provider.writes.is_empty());
}

#[test]
fn uncertain_firmware_outcome_blocks_later_writes_until_explicit_retry() {
    let mut worker = worker(BiosPolicy::Always);
    worker.provider.state.mode = ChargeMode::Auto;
    worker.provider.fail_after_write = true;
    assert!(worker.tick(true).is_err());
    worker.provider.fail_read = false;
    worker.provider.fail_after_write = false;
    worker.provider.state.mode = ChargeMode::Auto;
    let _ = worker.tick(true);
    assert_eq!(worker.provider.writes.len(), 1);
    assert!(worker.status().provider_error.is_some());
    worker.resolve(ConflictResolution::Retry).unwrap();
    assert_eq!(worker.provider.writes.len(), 2);
    assert!(worker.status().provider_error.is_none());
}

#[test]
fn failed_explicit_retry_reports_unknown_and_reblocks_writes() {
    let mut worker = worker(BiosPolicy::Always);
    worker.provider.state.mode = ChargeMode::Auto;
    worker.provider.fail_after_write = true;
    assert!(worker.tick(true).is_err());
    worker.provider.fail_read = false;
    worker.provider.state.mode = ChargeMode::Auto;
    let result = response(&mut worker, |reply| Command::Resolve {
        resolution: ConflictResolution::Retry,
        reply,
    });
    assert!(failed(&result));
    assert_eq!(worker.provider.writes.len(), 2);
    assert!(worker.status().provider_error.is_some());
    worker.provider.fail_read = false;
    worker.provider.state.mode = ChargeMode::Auto;
    assert!(worker.tick(true).is_err());
    assert_eq!(worker.provider.writes.len(), 2);
}
