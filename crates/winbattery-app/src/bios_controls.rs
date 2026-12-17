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
#[path = "tests/bios_controls.rs"]
mod tests;
