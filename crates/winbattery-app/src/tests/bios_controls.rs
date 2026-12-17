use super::*;

#[test]
fn explicit_latched_refusal_does_not_make_this_request_unknown() {
    use winbattery_core::error_codes::DiagnosticCode as Code;
    let outcome = rejected_outcome(Code::WriteUncertain, "prior write remains uncertain".into());
    assert_eq!(outcome.code, Some(Code::WriteUncertain));
    assert_eq!(outcome.persistence, MutationStep::NotAttempted);
    assert_eq!(outcome.firmware, MutationStep::NotAttempted);
    assert_eq!(outcome.read_back, MutationStep::NotAttempted);
    assert_eq!(
        rejected_outcome(Code::WorkerTimeout, "reply late".into()).firmware,
        MutationStep::Unknown
    );
}

#[test]
fn partial_or_unknown_mutation_is_never_successful() {
    for step in [MutationStep::Failed, MutationStep::Unknown] {
        for position in 0..3 {
            let mut steps = [MutationStep::Succeeded; 3];
            steps[position] = step;
            let outcome = MutationOutcome {
                code: None,
                completed: true,
                persistence: steps[0],
                firmware: steps[1],
                read_back: steps[2],
                message: "Partial change".into(),
            };
            assert_eq!(mutation_error(&outcome).as_deref(), Some("Partial change"));
        }
    }
    let outcome = MutationOutcome {
        code: None,
        completed: true,
        persistence: MutationStep::NotAttempted,
        firmware: MutationStep::Succeeded,
        read_back: MutationStep::Succeeded,
        message: "Read back".into(),
    };
    assert_eq!(mutation_error(&outcome), None);
    let incomplete = MutationOutcome {
        code: None,
        completed: false,
        persistence: MutationStep::Succeeded,
        firmware: MutationStep::NotAttempted,
        read_back: MutationStep::NotAttempted,
        message: "Saved, application read failed".into(),
    };
    assert_eq!(
        mutation_error(&incomplete).as_deref(),
        Some("Saved, application read failed")
    );
}

fn status() -> StatusSnapshot {
    let now = winbattery_core::now_ms();
    serde_json::from_value(serde_json::json!({
            "protocol_version": winbattery_core::ipc::PROTOCOL_VERSION, "service_version": "test", "provider": "fixture",
            "charge_support":{"state":"supported","reported_at_ms":now},
            "bios_captured_at_ms":now,"bios_authentication":"not_required",
            "state":{"mode":"auto","percent":80,"percent_known":true,"ac_online":true,"charging":false,"discharging":false,"charge_rate_mw":0,"remaining_mwh":48000,"full_charge_mwh":60000,"windows_code":2,"bios":null,"read_at_ms":now},
            "band_stop": 80, "band_resume": 75, "policy": "always",
            "effective": "enforce", "conflict": {"state": "clear"}, "bios_features": [],
            "last_error": null, "updated_at_ms": now
        }))
        .unwrap()
}

#[test]
fn fresh_battery_does_not_refresh_bios_inventory() {
    let mut s = status();
    for stamp in [
        0,
        s.updated_at_ms + 60_000,
        s.updated_at_ms - winbattery_core::bios::INVENTORY_TTL_MS,
    ] {
        s.bios_captured_at_ms = stamp;
        assert!(!inventory_confirmed(&s));
    }
}

#[test]
fn stale_sample_cannot_authorize_a_settings_write() {
    let mut snapshot = status();
    assert!(current_support(&snapshot, snapshot.updated_at_ms));
    assert!(!current_support(&snapshot, snapshot.updated_at_ms + 15_001));
    snapshot.updated_at_ms = 1;
    assert!(restore_block(Some(&snapshot)).is_some());
    snapshot.provider_error = Some("uncertain write".into());
    assert!(!retry_available(&snapshot));
}

#[test]
fn cached_inventory_is_not_a_read_back_and_only_explicit_recovery_is_available() {
    let mut s = status();
    assert!(inventory_confirmed(&s));
    s.inventory_error = Some("inventory read failed".into());
    assert!(!inventory_confirmed(&s));
    s.inventory_error = None;
    s.provider_error = Some("unconfirmed write".into());
    assert!(!inventory_confirmed(&s));
    assert!(retry_available(&s));
    assert!(!conflict_actionable(&s));
    s.conflict = ConflictState::Degraded {
        since_ms: s.updated_at_ms,
        reason: winbattery_core::conflict::DegradedReason::BiosOverride,
    };
    assert!(conflict_actionable(&s));
    assert!(restore_block(Some(&s)).is_some());
    s.charge_support.reported_at_ms = 0;
    assert!(!conflict_actionable(&s));
    assert!(!retry_available(&s));
}

#[test]
fn restore_requires_a_writable_service_snapshot() {
    assert!(restore_block(None).is_some());
    let mut snapshot = status();
    assert!(restore_block(Some(&snapshot)).is_none());
    snapshot.provider = None;
    assert!(restore_block(Some(&snapshot)).is_some());
    snapshot.provider = Some("fixture".into());
    snapshot.policy = BiosPolicy::MonitorOnly;
    assert!(restore_block(Some(&snapshot)).is_some());
    snapshot.policy = BiosPolicy::Always;
    snapshot.provider_error = Some("unconfirmed write".into());
    assert!(restore_block(Some(&snapshot)).is_some());
    snapshot.provider_error = None;
    snapshot.effective = EffectiveMode::Monitor;
    assert!(restore_block(Some(&snapshot)).is_some());
}

#[test]
fn confirmation_rechecks_original_bios_value_choices_and_busy() {
    let mut status = status();
    status.bios_controls.push(BiosControl {
        id: "battery-care".into(),
        name: "Battery Care".into(),
        current: "On".into(),
        possible: vec!["On".into(), "Off".into()],
        blocked_reason: None,
        recommendation: None,
    });
    let edit = PendingEdit {
        id: "battery-care".into(),
        expected_current: "On".into(),
        value: "Off".into(),
    };
    assert!(edit_allowed(&status, &edit, false));
    assert!(!edit_allowed(&status, &edit, true));
    status.bios_controls[0].current = "Off".into();
    assert!(!edit_allowed(&status, &edit, false));
    status.bios_controls[0].current = "On".into();
    status.bios_controls[0].possible.pop();
    assert!(!edit_allowed(&status, &edit, false));
    status.bios_controls.clear();
    assert!(!edit_allowed(&status, &edit, false));
}

#[test]
fn bios_edits_require_writable_provider_policy_inventory_and_idle_state() {
    let mut status = status();
    let mut control = BiosControl {
        id: "fixture".into(),
        name: "Fixture".into(),
        current: "A".into(),
        possible: vec!["A".into(), "B".into()],
        blocked_reason: None,
        recommendation: None,
    };
    assert_eq!(control_block(&status, &control, false), None);
    assert!(control_block(&status, &control, true).is_some());
    status.policy = BiosPolicy::MonitorOnly;
    assert!(
        control_block(&status, &control, false)
            .unwrap()
            .contains("Monitor only")
    );
    status.policy = BiosPolicy::Always;
    status.provider_error = Some("Unsupported profile".into());
    assert!(
        control_block(&status, &control, false)
            .unwrap()
            .contains("Unsupported profile")
    );
    status.provider_error = None;
    status.inventory_error = Some("Read failed".into());
    assert!(
        control_block(&status, &control, false)
            .unwrap()
            .contains("Read failed")
    );
    status.inventory_error = None;
    control.blocked_reason = Some("Physical presence required".into());
    assert_eq!(
        control_block(&status, &control, false).as_deref(),
        Some("Physical presence required")
    );
    control.blocked_reason = None;
    control.current.clear();
    assert!(control_block(&status, &control, false).is_some());
    control.current = "A".into();
    control.possible.clear();
    assert!(control_block(&status, &control, false).is_some());
    status.provider = None;
    assert!(write_block(&status).unwrap().contains("observation only"));
}

#[test]
fn settings_list_only_editable_bios_controls_through_outages() {
    use winbattery_core::bios::BiosAuthentication as Auth;
    let control = |name: &str, blocked_reason: Option<&str>| BiosControl {
        id: name.into(),
        name: name.into(),
        current: "Enable".into(),
        possible: vec!["Disable".into(), "Enable".into()],
        blocked_reason: blocked_reason.map(str::to_owned),
        recommendation: None,
    };
    let mut s = status();
    s.bios_authentication = Auth::Required;
    s.bios_controls = vec![
        control(
            "Adaptive Battery Extender",
            Some(winbattery_core::bios::AUTH_REQUIRED),
        ),
        control(
            "Battery Remaining Time",
            Some("Setting is read-only, protected, or hidden"),
        ),
        control(
            "Adaptive Battery Extender Status",
            Some("Setting is read-only, protected, or hidden"),
        ),
        control("Battery Care", Some(winbattery_core::bios::AUTH_REQUIRED)),
    ];
    let rows = editable_controls(&s).unwrap();
    assert_eq!(
        advanced_rows(&rows)
            .iter()
            .map(|c| c.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Adaptive Battery Extender"]
    );
    assert_eq!(charging_row(&rows).unwrap().name, "Battery Care");
    s.bios_authentication = Auth::Authenticated;
    s.bios_controls[0].blocked_reason = None;
    s.bios_controls[3].blocked_reason = None;
    let rows = editable_controls(&s).unwrap();
    assert_eq!(advanced_rows(&rows).len(), 1);
    assert_eq!(charging_row(&rows).unwrap().name, "Battery Care");
    s.bios_controls[3].blocked_reason =
        Some("Physical-presence requirement is enabled or unknown".into());
    let rows = editable_controls(&s).unwrap();
    assert!(charging_row(&rows).is_none());
    let mut cached = rows;
    s.inventory_error = Some("temporary read failure".into());
    assert!(editable_controls(&s).is_none());
    update_settings_rows(&mut cached, &s);
    assert_eq!(advanced_rows(&cached).len(), 1);
    assert!(charging_row(&cached).is_none());
    s.inventory_error = None;
    s.bios_authentication = Auth::Unknown;
    assert!(editable_controls(&s).is_none());
    update_settings_rows(&mut cached, &s);
    assert_eq!(advanced_rows(&cached).len(), 1);
    s.bios_authentication = Auth::NotRequired;
    s.bios_captured_at_ms = 0;
    assert!(editable_controls(&s).is_none());
    update_settings_rows(&mut cached, &s);
    assert_eq!(advanced_rows(&cached).len(), 1);
    s.bios_captured_at_ms = 1;
    s.bios_controls[0].blocked_reason = Some("Setting is read-only, protected, or hidden".into());
    update_settings_rows(&mut cached, &s);
    assert!(advanced_rows(&cached).is_empty());
}
