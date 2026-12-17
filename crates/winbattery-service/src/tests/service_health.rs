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
    worker.health.as_mut().unwrap().read_at_ms = now_ms() - winbattery_core::health::MAX_AGE_MS - 1;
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
