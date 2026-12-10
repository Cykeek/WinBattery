use std::rc::Rc;

use gpui::prelude::*;
use gpui::{Context, Div, ElementId, FontWeight, SharedString, Stateful, div, px, rgba};
use winbattery_core::bios::BiosControl;
use winbattery_core::conflict::ConflictState;
use winbattery_core::ipc::{MutationOutcome, MutationStep, Request, StatusSnapshot};
use winbattery_core::policy::{BiosPolicy, EffectiveMode};

use crate::{Palette, Startup, WinBattery, activate, card, next_tab, txt};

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

fn step_name(step: MutationStep) -> &'static str {
    match step {
        MutationStep::NotAttempted => "Not attempted",
        MutationStep::Succeeded => "Succeeded",
        MutationStep::Failed => "Failed",
        MutationStep::Unknown => "Unknown",
    }
}

pub(crate) fn outcome_card(outcome: &MutationOutcome, p: Palette) -> Div {
    card(p).child(
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(txt("Last change", 14, p.text).font_weight(FontWeight::MEDIUM))
            .when_some(outcome.code, |this, code| {
                this.child(txt(format!("Error code {code}"), 12, p.danger))
            })
            .child(txt(
                outcome.message.clone(),
                12,
                if mutation_error(outcome).is_some() {
                    p.danger
                } else {
                    p.text
                },
            ))
            .children(
                [
                    ("Persistence", outcome.persistence),
                    ("Firmware", outcome.firmware),
                    ("Read-back", outcome.read_back),
                ]
                .into_iter()
                .map(|(name, step)| txt(format!("{name}: {}", step_name(step)), 11, p.text)),
            ),
    )
}

pub(crate) fn write_block(status: &StatusSnapshot) -> Option<String> {
    if status.provider.is_none() {
        Some("Unsupported provider: observation only; firmware writes unavailable.".into())
    } else if let Some(error) = &status.provider_error {
        Some(format!("Provider is not writable: {error}"))
    } else if status.policy == BiosPolicy::MonitorOnly {
        Some("Monitor only: firmware writes are disabled.".into())
    } else if matches!(status.conflict, ConflictState::Degraded { .. }) {
        Some("Degraded: firmware writes are disabled until the service recovers.".into())
    } else if status.effective == EffectiveMode::Monitor {
        Some("Observation only: the service is not enforcing charge control.".into())
    } else {
        None
    }
}

pub(crate) fn restore_block(status: Option<&StatusSnapshot>) -> Option<String> {
    match status {
        Some(status) => write_block(status),
        None => Some("Service status unavailable; restore is disabled.".into()),
    }
}

pub(crate) fn pending_write_reason(status: &StatusSnapshot) -> Option<String> {
    status
        .provider_error
        .as_ref()
        .filter(|_| status.provider.is_some())
        .map(|error| format!("Firmware outcome uncertain: {error}"))
}

pub(crate) fn retry_available(status: &StatusSnapshot) -> bool {
    pending_write_reason(status).is_some()
}

fn control_block(status: &StatusSnapshot, control: &BiosControl, busy: bool) -> Option<String> {
    write_block(status)
        .or_else(|| {
            status
                .inventory_error
                .as_ref()
                .map(|error| format!("Inventory unavailable: {error}"))
        })
        .or_else(|| control.blocked_reason.clone())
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

impl WinBattery {
    fn request_bios_edit(&mut self, id: &str, value: &str, cx: &mut Context<Self>) {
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
            self.replies.action_error =
                Some("Setting changed or is blocked. Refresh before editing.".into());
            self.notifications.push(
                "Change not sent".into(),
                "Setting changed or is blocked. Refresh before editing.".into(),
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

pub(crate) fn controls_card(
    app: &WinBattery,
    status: &StatusSnapshot,
    p: Palette,
    cx: &mut Context<WinBattery>,
) -> Div {
    let mut body = div().flex().flex_col().gap_3()
        .child(txt("BIOS settings", 14, p.text).font_weight(FontWeight::MEDIUM))
        .child(txt("Choices and recommendations come from the service. Changes require confirmation and firmware read-back.", 11, p.muted))
        .when_some(write_block(status), |this, reason| this.child(txt(reason, 11, p.warning)))
        .when(status.bios_controls.is_empty(), |this| this.child(txt("No BIOS settings available for editing.", 11, p.muted)));
    for control in &status.bios_controls {
        let blocked = control_block(status, control, app.busy);
        let mut row = div()
            .flex()
            .flex_col()
            .gap_2()
            .min_w_0()
            .child(txt(control.name.clone(), 13, p.text).font_weight(FontWeight::MEDIUM))
            .child(txt(
                format!(
                    "Current: {}",
                    if control.current.is_empty() {
                        "Unknown"
                    } else {
                        &control.current
                    }
                ),
                12,
                p.text,
            ))
            .child(match &control.recommendation {
                None => txt("No verified recommendation", 11, p.muted),
                Some(recommendation) => div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(txt(
                        format!("Verified recommendation: {}", recommendation.value),
                        12,
                        p.text,
                    ))
                    .child(txt(
                        format!("Applies to: {}", recommendation.applicability),
                        11,
                        p.muted,
                    ))
                    .child(txt(
                        format!("Reason: {}", recommendation.rationale),
                        11,
                        p.muted,
                    ))
                    .child(txt(
                        format!("Evidence: {}", recommendation.evidence),
                        11,
                        p.muted,
                    )),
            })
            .when_some(blocked.clone(), |this, reason| {
                this.child(txt(reason, 11, p.warning))
            });
        let choices = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(control.possible.iter().map(|value| {
                let id = control.id.clone();
                let choice = value.clone();
                control_button(
                    format!("bios-{}-{value}", control.id),
                    value.clone(),
                    blocked.is_some() || value == &control.current,
                    p,
                    cx,
                    move |this, cx| this.request_bios_edit(&id, &choice, cx),
                )
            }));
        row = row.child(choices);
        body = body.child(row);
    }
    card(p).child(body)
}

fn control_button(
    id: String,
    label: String,
    disabled: bool,
    p: Palette,
    cx: &mut Context<WinBattery>,
    action: impl Fn(&mut WinBattery, &mut Context<WinBattery>) + 'static,
) -> Stateful<Div> {
    let button = div()
        .id(ElementId::Name(SharedString::from(id)))
        .px(px(12.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(rgba(p.border))
        .bg(rgba(p.surface))
        .text_size(px(12.0))
        .text_color(rgba(p.text))
        .child(label);
    if disabled {
        return button.text_color(rgba(p.muted));
    }
    activate(
        button
            .tab_index(next_tab())
            .cursor_pointer()
            .map(|button| crate::focus_ring(button, p))
            .hover(move |style| style.bg(rgba(p.surface_hover)))
            .active(move |style| style.bg(rgba(p.surface_hover))),
        cx,
        Rc::new(action),
    )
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
        serde_json::from_value(serde_json::json!({
            "protocol_version": winbattery_core::ipc::PROTOCOL_VERSION, "service_version": "test", "provider": "fixture",
            "state": null, "band_stop": 80, "band_resume": 75, "policy": "always",
            "effective": "enforce", "conflict": {"state": "clear"}, "bios_features": [],
            "last_error": null, "updated_at_ms": 0
        }))
        .unwrap()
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
}
