use super::*;
use winbattery_core::bios::{BiosFeature, BiosFeatureKind, BiosInventory};
use winbattery_core::provider::ProviderError;

struct FakeProvider {
    state: ChargeState,
    writes: Vec<ChargeMode>,
    ignore_write: bool,
    fail_read: bool,
    fail_after_write: bool,
    inventory_error: bool,
    bios_inventory: Option<BiosInventory>,
    bios_writes: Vec<String>,
    ignore_bios_write: bool,
    next_read: Option<ChargeState>,
}

impl ChargeControl for FakeProvider {
    fn probe(&mut self) -> std::result::Result<Capabilities, ProviderError> {
        Ok(capabilities())
    }

    fn read(&mut self) -> std::result::Result<ChargeState, ProviderError> {
        if self.fail_read {
            return Err(ProviderError::Read("test read failure".into()));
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
            edit_block_reason: None,
        })
    }

    fn write_bios_setting(
        &mut self,
        id: &str,
        expected_current: &str,
        value: &str,
    ) -> std::result::Result<(), ProviderError> {
        let inventory = self
            .bios_inventory
            .as_mut()
            .ok_or_else(|| ProviderError::Write("no settings".into()))?;
        let name = inventory
            .resolve_edit(id, expected_current, value)
            .map_err(ProviderError::Write)?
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
            state: ChargeState {
                mode: ChargeMode::Inhibit,
                percent: 82,
                percent_known: true,
                ac_online: true,
                charging: false,
                discharging: false,
                charge_rate_mw: None,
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
            bios_writes: Vec::new(),
            ignore_bios_write: false,
            next_read: None,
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
    let mut charging = ChargingDetector::new();
    let charging_report = charging.sample(&sample_of(&state));
    Worker {
        provider: FakeProvider {
            state: state.clone(),
            ..FakeProvider::new()
        },
        engine: Engine::new(ChargeBand::new(80, DEFAULT_DELTA).unwrap(), policy),
        capabilities: capabilities(),
        inventory: None,
        inventory_at_ms: now_ms(),
        last_state: Some(state),
        last_error: None,
        events: vec![],
        settings: Settings { stop: 80, policy },
        save_settings: save_ok,
        fail_open_attempted: false,
        restore_authorized: false,
        inventory_error: None,
        provider_error: None,
        write_uncertain: None,
        mutation: empty_mutation(),
        charging,
        charging_report,
        verify: None,
        rates: RateRing::new(),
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
