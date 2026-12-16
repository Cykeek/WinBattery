use gpui::Context;
use winbattery_core::bios::BiosControl;
use winbattery_core::conflict::ConflictState;
use winbattery_core::ipc::{MutationOutcome, MutationStep, Request, StatusSnapshot};
use winbattery_core::policy::{BiosPolicy, EffectiveMode};

use crate::{Startup, WinBattery};

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingEdit {
    id: String,
    expected_current: String,
    value: String,
}

fn edit_allowed(status: &StatusSnapshot, edit: &PendingEdit, busy: bool) -> bool {
    status
        .bios_controls
        .iter()
        .find(|control| control.id == edit.id)
        .is_some_and(|control| {
            control_block(status, control, busy).is_none()
                && control.current == edit.expected_current
                && control.possible.contains(&edit.value)
        })
}

pub(crate) fn mutation_error(outcome: &MutationOutcome) -> Option<String> {
    (!outcome.completed
        || outcome.code.is_some()
        || [outcome.persistence, outcome.firmware, outcome.read_back]
            .iter()
            .any(|step| matches!(step, MutationStep::Failed | MutationStep::Unknown)))
    .then(|| outcome.message.clone())
}

pub(crate) fn unknown_outcome(message: String) -> MutationOutcome {
    MutationOutcome {
        code: Some(winbattery_core::error_codes::DiagnosticCode::OutcomeUnknown),
        completed: false,
        persistence: MutationStep::Unknown,
        firmware: MutationStep::Unknown,
        read_back: MutationStep::Unknown,
        message,
    }
}

pub(crate) fn rejected_outcome(
    code: winbattery_core::error_codes::DiagnosticCode,
    message: String,
) -> MutationOutcome {
    use winbattery_core::error_codes::DiagnosticCode as Code;
    let mut outcome = unknown_outcome(message);
    outcome.code = Some(code);
    if !matches!(
        code,
        Code::WorkerTimeout | Code::WorkerDropped | Code::Internal
    ) {
        outcome.persistence = MutationStep::NotAttempted;
        outcome.firmware = MutationStep::NotAttempted;
        outcome.read_back = MutationStep::NotAttempted;
    }
    outcome
}

pub(super) fn step_name(step: MutationStep) -> &'static str {
    match step {
        MutationStep::NotAttempted => "Not attempted",
        MutationStep::Succeeded => "Succeeded",
        MutationStep::Failed => "Failed",
        MutationStep::Unknown => "Unknown",
    }
}

pub(crate) fn write_block(status: &StatusSnapshot) -> Option<String> {
    if status.provider.is_none() {
        Some("Unsupported provider: observation only; firmware writes unavailable.".into())
    } else if let Some(error) = &status.provider_error {
        Some(format!("Provider is not writable: {error}"))
    } else if status.policy == BiosPolicy::MonitorOnly {
        Some("Monitor only: firmware writes are disabled. To retry a failed restore, enable Battery Limit in Charging, then choose Restore in Diagnostics.".into())
    } else if matches!(status.conflict, ConflictState::Degraded { .. }) {
        Some("Degraded: firmware writes are disabled until the service recovers.".into())
    } else if matches!(status.conflict, ConflictState::OverrideSuspected { .. }) {
        Some("Enforcement paused while the service checks for a firmware override.".into())
    } else if status.effective == EffectiveMode::Monitor {
        Some("Observation only: the service is not enforcing charge control.".into())
    } else {
        None
    }
}

pub(super) fn current_support(status: &StatusSnapshot, now: u64) -> bool {
    let support = status.charge_support;
    status.provider.is_some()
        && support.state == winbattery_core::provider::SupportState::Supported
        && support.reported_at_ms > 0
        && support.reported_at_ms <= now
        && now - support.reported_at_ms <= winbattery_core::charging::GAP_MS
        && status.reading_is_current(now)
}

pub(crate) fn restore_block(status: Option<&StatusSnapshot>) -> Option<String> {
    match status {
        Some(status) => write_block(status).or_else(|| {
            (!current_support(status, winbattery_core::now_ms()))
                .then(|| "Waiting for current provider support and battery state.".into())
        }),
        None => Some("Service status unavailable; restore is disabled.".into()),
    }
}

pub(crate) fn retry_available(status: &StatusSnapshot) -> bool {
    status.provider_error.is_some() && current_support(status, winbattery_core::now_ms())
}

pub(super) fn retry_guidance(status: &StatusSnapshot) -> &'static str {
    if status.policy == BiosPolicy::MonitorOnly {
        "Retry checks firmware only. To retry a failed restore, enable Battery Limit in Charging, then choose Restore in Diagnostics."
    } else {
        "Retry checks firmware and can resume enforcement. It does not repeat BIOS edits."
    }
}

pub(super) fn conflict_actionable(status: &StatusSnapshot) -> bool {
    matches!(status.conflict, ConflictState::Degraded { .. })
        && current_support(status, winbattery_core::now_ms())
}

pub(super) fn inventory_confirmed(status: &StatusSnapshot) -> bool {
    let now = winbattery_core::now_ms();
    status.provider_error.is_none()
        && status.inventory_error.is_none()
        && status.bios_captured_at_ms > 0
        && status.bios_captured_at_ms <= now
        && now - status.bios_captured_at_ms < winbattery_core::bios::INVENTORY_TTL_MS
        && current_support(status, now)
}

pub(super) fn control_block(
    status: &StatusSnapshot,
    control: &BiosControl,
    busy: bool,
) -> Option<String> {
    restore_block(Some(status))
        .or_else(|| {
            status
                .inventory_error
                .as_ref()
                .map(|error| format!("Inventory unavailable: {error}"))
        })
        .or_else(|| control.blocked_reason.clone())
        .or_else(|| {
            (!inventory_confirmed(status))
                .then(|| "Waiting for current BIOS inventory before editing.".into())
        })
        .or_else(|| match status.bios_authentication {
            winbattery_core::bios::BiosAuthentication::Authenticated
            | winbattery_core::bios::BiosAuthentication::NotRequired => None,
            _ => Some("BIOS edit access unconfirmed.".into()),
        })
        .or_else(|| {
            control
                .current
                .trim()
                .is_empty()
                .then(|| "Current value is unknown; editing is disabled.".into())
        })
        .or_else(|| {
            control
                .possible
                .is_empty()
                .then(|| "Firmware supplied no enumerated choices.".into())
        })
        .or_else(|| busy.then(|| "A service request is in progress.".into()))
}

fn is_editable_setting(control: &BiosControl) -> bool {
    use winbattery_core::bios::BiosFeatureKind;
    matches!(
        control.blocked_reason.as_deref(),
        None | Some(winbattery_core::bios::AUTH_REQUIRED)
    ) && !matches!(
        winbattery_core::classify::classify_name(&control.name),
        BiosFeatureKind::ChargeStatus | BiosFeatureKind::DisplayOnly
    )
}

/// Settings that can be edited once the service is writable and authenticated.
/// `None` means the snapshot cannot establish eligibility (inventory read failed
/// or authentication metadata is unknown), so callers keep the previously
/// confirmed rows disabled instead of dropping them.
pub(super) fn editable_controls(status: &StatusSnapshot) -> Option<Vec<BiosControl>> {
    if status.inventory_error.is_some()
        || status.bios_captured_at_ms == 0
        || status.bios_authentication == winbattery_core::bios::BiosAuthentication::Unknown
    {
        return None;
    }
    Some(
        status
            .bios_controls
            .iter()
            .filter(|control| is_editable_setting(control))
            .cloned()
            .collect(),
    )
}

/// Replace the cached Settings rows only when the snapshot can establish
/// eligibility. Outages keep the previous rows visible and disabled.
pub(super) fn update_settings_rows(last: &mut Vec<BiosControl>, status: &StatusSnapshot) {
    if let Some(rows) = editable_controls(status) {
        *last = rows;
    }
}

pub(super) fn advanced_rows(controls: &[BiosControl]) -> Vec<&BiosControl> {
    controls
        .iter()
        .filter(|control| !control.name.eq_ignore_ascii_case("Battery Care"))
        .collect()
}

pub(super) fn charging_row(controls: &[BiosControl]) -> Option<&BiosControl> {
    controls
        .iter()
        .find(|control| control.name.eq_ignore_ascii_case("Battery Care"))
}

impl WinBattery {
    pub(super) fn request_bios_edit(&mut self, id: &str, value: &str, cx: &mut Context<Self>) {
        let Some(status) = self
            .status
            .as_ref()
            .filter(|_| self.startup == Startup::Ready)
        else {
            return;
        };
        let Some(control) = status.bios_controls.iter().find(|control| control.id == id) else {
            return;
        };
        if control_block(status, control, self.busy).is_some()
            || value == control.current
            || !control.possible.iter().any(|choice| choice == value)
        {
            return;
        }
        let body = format!(
            "Change {} from {} to {}? Only the service writes the firmware.",
            control.name, control.current, value
        );
        let edit = PendingEdit {
            id: id.into(),
            expected_current: control.current.clone(),
            value: value.into(),
        };
        self.sync_popup(
            crate::notifications::Topic::Decision,
            Some(body),
            Some(crate::notifications::NoticeAction::ConfirmBios(edit)),
        );
        cx.notify();
    }

    pub(crate) fn bios_edit_allowed(&self, edit: &PendingEdit) -> bool {
        self.status
            .as_ref()
            .filter(|_| self.startup == Startup::Ready)
            .is_some_and(|status| edit_allowed(status, edit, self.busy))
    }

    pub(crate) fn confirm_bios_edit(&mut self, edit: PendingEdit, cx: &mut Context<Self>) {
        if !self.bios_edit_allowed(&edit) {
            self.replies.action_error = Some(
                "Setting changed or is blocked. Check the updated status before editing.".into(),
            );
            self.notifications.push(
                "Change not sent".into(),
                "Setting changed or is blocked. Check the updated status before editing.".into(),
                None,
                crate::notifications::Severity::Warning,
                Some(crate::notifications::NoticeAction::Refresh),
                std::time::Instant::now(),
            );
            cx.notify();
            return;
        }
        self.send(
            Request::SetBiosSetting {
                id: edit.id,
                expected_current: edit.expected_current,
                value: edit.value,
            },
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_latched_refusal_does_not_make_this_request_unknown() {
        use winbattery_core::error_codes::DiagnosticCode as Code;
        let outcome =
            rejected_outcome(Code::WriteUncertain, "prior write remains uncertain".into());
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
        s.bios_controls[0].blocked_reason =
            Some("Setting is read-only, protected, or hidden".into());
        update_settings_rows(&mut cached, &s);
        assert!(advanced_rows(&cached).is_empty());
    }
}
