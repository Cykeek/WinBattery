use super::*;

#[test]
fn set_bios_setting_return_codes_separate_rejections_from_uncertainty() {
    assert!(set_bios_setting_result(0).is_ok());
    for code in [1, 5, 6] {
        assert!(
            matches!(
                set_bios_setting_result(code),
                Err(BiosWriteError::NotSubmitted(_))
            ),
            "code {code}"
        );
    }
    for code in [2, 3, 4, 7, u32::MAX] {
        assert!(
            matches!(
                set_bios_setting_result(code),
                Err(BiosWriteError::Submitted(_))
            ),
            "code {code}"
        );
    }
}

#[test]
fn battery_watts_require_valid_units_identity_and_direction() {
    let mut pack = HealthReading {
        instance_name: "test-pack".into(),
        active: Some(true),
        value: None,
        capabilities: Some(0x8000_0000),
    };
    assert_eq!(
        absolute_battery_instance(&[pack.clone()]),
        Some("test-pack".into())
    );
    pack.capabilities = Some(0x4000_0000);
    assert_eq!(absolute_battery_instance(&[pack.clone()]), None);
    pack.capabilities = None;
    assert_eq!(absolute_battery_instance(&[pack.clone()]), None);
    pack.capabilities = Some(0);
    assert_eq!(
        absolute_battery_instance(&[pack.clone(), pack.clone()]),
        None
    );
    pack.active = Some(false);
    assert_eq!(absolute_battery_instance(&[pack]), None);
    assert_eq!(
        battery_rate_mw(true, false, Some(25_600), Some(0)),
        Some(25_600)
    );
    assert_eq!(
        battery_rate_mw(false, true, Some(0), Some(18_200)),
        Some(-18_200)
    );
    assert_eq!(battery_rate_mw(false, false, Some(0), Some(0)), Some(0));
    assert_eq!(battery_rate_mw(true, false, Some(0), Some(0)), Some(0));
    for invalid in [None, Some(u32::MAX), Some(0x8000_0000)] {
        assert_eq!(battery_rate_mw(true, false, invalid, Some(0)), None);
        assert_eq!(battery_rate_mw(false, true, Some(0), invalid), None);
    }
    assert_eq!(battery_rate_mw(true, true, Some(1000), Some(1000)), None);
    assert_eq!(battery_rate_mw(false, false, None, None), None);
    assert_eq!(battery_rate_mw(false, false, Some(1000), Some(0)), None);
    eprintln!(
        "final-home watts: measured charging/discharge/idle; invalid units/rates/identity unknown"
    );
}

#[test]
fn runtime_estimate_requires_known_discharging_battery_and_finite_os_seconds() {
    let mut status = SYSTEM_POWER_STATUS {
        ACLineStatus: 0,
        BatteryFlag: 1,
        BatteryLifePercent: 50,
        BatteryLifeTime: 3_600,
        ..Default::default()
    };
    assert_eq!(remaining_seconds(&status), Some(3_600));
    status.BatteryLifeTime = 0;
    assert_eq!(remaining_seconds(&status), Some(0));
    status.BatteryLifeTime = u32::MAX;
    assert_eq!(remaining_seconds(&status), None);
    status.BatteryLifeTime = 3_600;
    for ac in [1, 255] {
        status.ACLineStatus = ac;
        assert_eq!(remaining_seconds(&status), None);
    }
    status.ACLineStatus = 0;
    for flag in [8, 16, 32, 64, 128, 255] {
        status.BatteryFlag = flag;
        assert_eq!(remaining_seconds(&status), None);
    }
    status.BatteryFlag = 1;
    status.BatteryLifePercent = 255;
    assert_eq!(remaining_seconds(&status), None);
    eprintln!("runtime-stats-20261205-r1 runtime success=3600s unknown/MAX/AC/invalid=None");
}

#[test]
fn delayed_health_provider_never_blocks_control_or_queues_another_request() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    };
    use std::time::{Duration, Instant};

    let (started_send, started_receive) = mpsc::sync_channel(1);
    let (release_send, release_receive) = mpsc::sync_channel(1);
    let (finished_send, finished_receive) = mpsc::sync_channel(1);
    let calls = Arc::new(AtomicUsize::new(0));
    let reads = Arc::clone(&calls);
    let mut reader = HealthReader::spawn(move |_| {
        reads.fetch_add(1, Ordering::SeqCst);
        let _ = started_send.send(());
        let _ = release_receive.recv();
        let _ = finished_send.send(());
        Some(HealthTelemetry {
            designed_capacity_mwh: Some(40_000),
            full_charge_capacity_mwh: Some(32_000),
            cycles: Some(181),
            read_at_ms: now_ms(),
        })
    });
    let started = Instant::now();
    assert!(reader.read_until(started + HEALTH_BUDGET).is_none());
    assert!(started.elapsed() < Duration::from_secs(1));
    started_receive
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert!(
        reader
            .read_until(Instant::now() + Duration::from_secs(1))
            .is_none()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(reader.pending.as_ref().unwrap().try_recv().is_err());
    release_send.send(()).unwrap();
    finished_receive
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        reader
            .pending
            .take()
            .unwrap()
            .recv_timeout(Duration::from_secs(1))
            .unwrap(),
        None
    );
}

#[test]
fn exhausted_health_request_never_calls_optional_provider() {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::{Duration, Instant};

    let calls = Arc::new(AtomicUsize::new(0));
    let reads = Arc::clone(&calls);
    let mut reader = HealthReader::spawn(move |_| {
        reads.fetch_add(1, Ordering::SeqCst);
        None
    });
    assert!(
        reader
            .read_until(Instant::now() - Duration::from_secs(1))
            .is_none()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(reader.pending.is_none());
}

#[test]
fn isolated_health_reader_preserves_partial_evidence_and_reports_failure_as_unknown() {
    let mut reads = 0;
    let mut reader = HealthReader::spawn(move |_| {
        reads += 1;
        (reads == 1).then_some(HealthTelemetry {
            designed_capacity_mwh: None,
            full_charge_capacity_mwh: None,
            cycles: Some(181),
            read_at_ms: 1_000,
        })
    });
    let health = reader
        .read_until(Instant::now() + Duration::from_secs(1))
        .unwrap();
    assert_eq!(health.percent(), None);
    assert_eq!(health.cycles, Some(181));
    assert_eq!(health.read_at_ms, 1_000);
    assert!(
        reader
            .read_until(Instant::now() + Duration::from_secs(1))
            .is_none()
    );
    assert!(reader.pending.is_none());
}

fn reply(phase: u8) -> HpReply {
    HpReply {
        return_code: 0,
        sign: PASS.to_vec(),
        data: vec![phase, 0xFF, 0x00, 0x00],
    }
}

fn pack(name: &str, value: Option<u32>) -> HealthReading {
    HealthReading {
        instance_name: name.into(),
        active: Some(true),
        value,
        capabilities: Some(0x8000_0000),
    }
}

#[test]
fn late_health_query_failures_are_debug_only_when_discarding() {
    let past = Instant::now() - Duration::from_millis(1);
    let future = Instant::now() + Duration::from_secs(5);
    assert_eq!(
        health_failure_level(&WmiError::Limit, past, true),
        Level::Debug
    );
    assert_eq!(
        health_failure_level(&WmiError::Limit, past, false),
        Level::Warn
    );
    assert_eq!(
        health_failure_level(&WmiError::Limit, future, true),
        Level::Warn
    );
    assert_eq!(
        health_failure_level(&WmiError::Empty, past, true),
        Level::Warn
    );
    eprintln!("devlog late health query Limit+discard=Debug other failures=Warn");
}

#[test]
fn health_requires_one_active_matching_pack_and_known_units() {
    let mut design = pack("test-pack", Some(40_000));
    let full = pack("TEST-PACK", Some(44_000));
    let cycle = pack("test-pack", Some(181));
    let read = |design: &HealthReading| {
        health_from_readings(
            std::slice::from_ref(design),
            Some(std::slice::from_ref(&full)),
            Some(std::slice::from_ref(&cycle)),
            1_000,
        )
    };
    let health = read(&design).unwrap();
    assert_eq!(health.percent(), Some(110.0));
    assert_eq!(health.cycles, Some(181));
    for capabilities in [None, Some(0xC000_0000)] {
        design.capabilities = capabilities;
        let health = read(&design).unwrap();
        assert_eq!(health.percent(), None);
        assert_eq!(health.designed_capacity_mwh, None);
        assert_eq!(health.full_charge_capacity_mwh, None);
        assert_eq!(health.cycles, Some(181));
    }
}

#[test]
fn health_ambiguity_mismatch_and_unknown_identity_never_merge_packs() {
    let design = pack("test-pack", Some(40_000));
    let full = pack("test-pack", Some(32_000));
    let cycle = pack("test-pack", Some(181));
    for invalid in [
        vec![],
        vec![pack("", Some(40_000))],
        vec![pack("other-pack", Some(40_000)), design.clone()],
        vec![HealthReading {
            active: None,
            ..design.clone()
        }],
        vec![HealthReading {
            active: Some(false),
            ..design.clone()
        }],
    ] {
        assert!(
            health_from_readings(
                &invalid,
                Some(std::slice::from_ref(&full)),
                Some(std::slice::from_ref(&cycle)),
                1_000
            )
            .is_none()
        );
    }
    let health = health_from_readings(
        std::slice::from_ref(&design),
        Some(&[pack("other-pack", Some(32_000))]),
        Some(std::slice::from_ref(&cycle)),
        1_000,
    )
    .unwrap();
    assert_eq!(health.percent(), None);
    assert_eq!(health.cycles, Some(181));
    let health = health_from_readings(
        &[design],
        Some(&[full.clone(), full]),
        Some(&[pack("other-pack", Some(181))]),
        1_000,
    )
    .unwrap();
    assert_eq!(health.full_charge_capacity_mwh, None);
    assert_eq!(health.cycles, None);
}

#[test]
fn health_partial_reads_keep_cycles_independent_and_zero_unknown() {
    let design = pack("test-pack", Some(40_000));
    let health = health_from_readings(
        std::slice::from_ref(&design),
        None,
        Some(&[pack("test-pack", Some(181))]),
        1_000,
    )
    .unwrap();
    assert_eq!(health.percent(), None);
    assert_eq!(health.cycles, Some(181));
    for cycles in [None, Some(0), Some(u32::MAX)] {
        let health = health_from_readings(
            std::slice::from_ref(&design),
            Some(&[pack("test-pack", Some(32_000))]),
            Some(&[pack("test-pack", cycles)]),
            1_000,
        )
        .unwrap();
        assert_eq!(health.percent(), Some(80.0));
        assert_eq!(health.cycles, None);
    }
    let health = health_from_readings(
        &[design],
        Some(&[pack("test-pack", Some(32_000))]),
        None,
        1_000,
    )
    .unwrap();
    assert_eq!(health.percent(), Some(80.0));
    assert_eq!(health.cycles, None);
}

#[test]
fn only_phase_four_reads_as_inhibited() {
    for phase in [PHASE_IDLE, PHASE_CHARGING, PHASE_BATTERY] {
        assert_eq!(
            HpProvider::parse_mode(&reply(phase)).unwrap(),
            ChargeMode::Auto,
            "phase 0x{phase:02X} permits charging"
        );
    }
    assert_eq!(
        HpProvider::parse_mode(&reply(PHASE_INHIBIT)).unwrap(),
        ChargeMode::Inhibit
    );
}

#[test]
fn an_unknown_phase_is_not_reported_as_auto() {
    assert!(matches!(
        HpProvider::parse_mode(&reply(0x7F)),
        Err(ProviderError::Protocol(_))
    ));
}

#[test]
fn profile_requires_all_verified_hardware_fields() {
    assert!(profile_matches("HP", "HP Laptop 15-fc0xxx", "8B2F", "F.25"));
    for (manufacturer, model, board, bios) in [
        ("Other", "HP Laptop 15-fc0xxx", "8B2F", "F.25"),
        ("HP", "Other", "8B2F", "F.25"),
        ("HP", "HP Laptop 15-fc0xxx", "other", "F.25"),
        ("HP", "HP Laptop 15-fc0xxx", "8B2F", "F.26"),
    ] {
        assert!(!profile_matches(manufacturer, model, board, bios));
    }
}

#[test]
fn unsupported_requires_complete_identity_not_missing_metadata() {
    assert!(verify_profile("HP", "HP Laptop 15-fc0xxx", "8B2F", "F.25").is_ok());
    assert!(matches!(
        verify_profile("Other", "Other", "board", "version"),
        Err(ProviderError::Unsupported(_))
    ));
    for (manufacturer, model, board, bios) in [
        ("", "Other", "board", "version"),
        ("Other", " ", "board", "version"),
        ("Other", "Other", "", "version"),
        ("Other", "Other", "board", ""),
    ] {
        assert!(matches!(
            verify_profile(manufacturer, model, board, bios),
            Err(ProviderError::Unavailable(_))
        ));
    }
}

#[test]
fn truncated_or_oversized_phase_reply_is_rejected() {
    for len in [0, 1, 3, 5] {
        let mut reply = reply(0);
        reply.data.resize(len, 0);
        assert!(HpProvider::parse_mode(&reply).is_err());
    }
}

#[test]
fn unmarked_multiple_values_are_not_a_measured_current_value() {
    assert_eq!(selected_value("Enable,Disable"), "");
    assert_eq!(selected_value("Enable,*Disable"), "Disable");
    assert_eq!(selected_value("Enable"), "Enable");
    assert_eq!(selected_value("*Enable,*Disable"), "");
}

#[test]
fn only_explicit_safe_bios_metadata_permits_edits() {
    assert!(
        setting_edit_block_reason(
            Some(false),
            Some(0),
            Some(true),
            Some(false),
            Some(&[]),
            "Enable"
        )
        .is_none()
    );
    for (read_only, security, visible, physical, prerequisites, current) in [
        (
            None,
            Some(0),
            Some(true),
            Some(false),
            Some(vec![]),
            "Enable",
        ),
        (
            Some(false),
            None,
            Some(true),
            Some(false),
            Some(vec![]),
            "Enable",
        ),
        (
            Some(false),
            Some(0),
            None,
            Some(false),
            Some(vec![]),
            "Enable",
        ),
        (
            Some(false),
            Some(0),
            Some(true),
            None,
            Some(vec![]),
            "Enable",
        ),
        (
            Some(false),
            Some(0),
            Some(true),
            Some(true),
            Some(vec![]),
            "Enable",
        ),
        (
            Some(false),
            Some(0),
            Some(true),
            Some(false),
            None,
            "Enable",
        ),
        (
            Some(false),
            Some(0),
            Some(true),
            Some(false),
            Some(vec!["requirement".into()]),
            "Enable",
        ),
        (
            Some(true),
            Some(0),
            Some(true),
            Some(false),
            Some(vec![]),
            "Enable",
        ),
        (
            Some(false),
            Some(1),
            Some(true),
            Some(false),
            Some(vec![]),
            "Enable",
        ),
        (
            Some(false),
            Some(0),
            Some(false),
            Some(false),
            Some(vec![]),
            "Enable",
        ),
        (
            Some(false),
            Some(0),
            Some(true),
            Some(false),
            Some(vec![]),
            " ",
        ),
    ] {
        assert!(
            setting_edit_block_reason(
                read_only,
                security,
                visible,
                physical,
                prerequisites.as_deref(),
                current
            )
            .is_some()
        );
    }
}

#[test]
fn only_unambiguous_setup_password_metadata_establishes_authentication() {
    use winbattery_core::bios::BiosAuthentication as Auth;
    let setup = |set| (Some("Setup Password".into()), set);
    let other = |set| (Some("Power-On Password".into()), Some(set));
    assert_eq!(
        authentication_state([setup(Some(false))].into_iter()),
        Auth::NotRequired
    );
    assert_eq!(
        authentication_state([other(false), setup(Some(true))].into_iter()),
        Auth::Required
    );
    for rows in [
        vec![],
        vec![setup(None)],
        vec![other(false)],
        vec![setup(Some(false)), other(true)],
        vec![setup(Some(true)); 2],
    ] {
        assert_eq!(authentication_state(rows.into_iter()), Auth::Unknown);
    }
}
