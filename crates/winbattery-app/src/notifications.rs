use std::collections::VecDeque;
use std::time::{Duration, Instant};

const MAX_VISIBLE: usize = 3;
const MAX_PENDING: usize = 16;
const CONFIRMATION_LIFETIME: Duration = Duration::from_millis(4000);
const SERVICE_ERROR_LIFETIME: Duration = Duration::from_secs(10);

/// Presentation severity; service status notices carry finite lifetimes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Severity {
    Success,
    Warning,
    Error,
    Info,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum NoticeAction {
    Acknowledge,
    CopyError,
    Cancel,
    SetLimit(u8),
    Restore,
    ConfirmBios(crate::bios_controls::PendingEdit),
    RetryService,
    Refresh,
    RetryFirmware,
    RetryConflict,
    UseBios,
    Settings,
}

impl NoticeAction {
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Acknowledge => "Marked as read",
            Self::CopyError => "Copy error to clipboard",
            Self::Cancel => "Cancel",
            Self::SetLimit(_) => "Set limit",
            Self::Restore => "Restore",
            Self::ConfirmBios(_) => "Confirm change",
            Self::RetryService | Self::RetryConflict | Self::RetryFirmware => "Retry",
            Self::Refresh => "Refresh status",
            Self::UseBios => "Use BIOS",
            Self::Settings => "Review in Settings",
        }
    }

    pub(crate) fn secondary(&self) -> Option<Self> {
        match self {
            Self::SetLimit(_) | Self::Restore | Self::ConfirmBios(_) => Some(Self::Cancel),
            Self::CopyError => Some(Self::Refresh),
            Self::RetryService => Some(Self::CopyError),
            Self::RetryConflict => Some(Self::UseBios),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Topic {
    Decision,
    Preferences,
    Conflict,
    History,
    Firmware,
    Inventory,
    Battery,
    Telemetry,
}

pub(crate) fn status_conditions(
    status: &winbattery_core::ipc::StatusSnapshot,
) -> Vec<(Topic, Option<String>, Option<NoticeAction>)> {
    use winbattery_core::conflict::{ConflictState, DegradedReason};
    let (conflict, action) = match &status.conflict {
        ConflictState::Degraded { reason, .. } => (Some(match reason {
            DegradedReason::WriteRejected => "Firmware ignored the change. The last write did not stick. WinBattery has stopped enforcing.",
            DegradedReason::BiosOverride => "Firmware is overriding the limit. Charging rose past your limit. WinBattery has paused.",
        }.into()), Some(NoticeAction::RetryConflict)),
        ConflictState::OverrideSuspected { percent, .. } => (Some(format!("Charging above the limit: battery is at {percent}% while inhibit is active. Watching for firmware interference.")), Some(NoticeAction::Settings)),
        _ => (None, None),
    };
    vec![
        (Topic::Conflict, conflict, action),
        (Topic::History, (status.record.incident_at_ms > 0).then(|| "History changed. The saved record was changed outside WinBattery. The old file was kept aside; only days after that change are shown.".into()), Some(NoticeAction::Settings)),
        (Topic::Firmware, status.provider_error.as_ref().map(|error| format!("Firmware outcome uncertain: {error}. {}", crate::bios_controls::retry_guidance(status))), Some(NoticeAction::RetryFirmware)),
        (Topic::Inventory, status.inventory_error.clone().map(|error| format!("BIOS inventory unavailable: {error}")), Some(NoticeAction::Refresh)),
        (Topic::Battery, status.last_error.clone(), Some(NoticeAction::Refresh)),
        (Topic::Telemetry, status.telemetry_collection.as_ref().and_then(|state| state.error.clone()), Some(NoticeAction::Refresh)),
    ]
}

pub(crate) fn process_message(
    code: Option<winbattery_core::error_codes::DiagnosticCode>,
    stop: Option<u8>,
) -> String {
    match (code, stop) {
        (Some(code), Some(_)) => {
            format!("Something went wrong. Battery limit can’t be applied. Error Code {code}")
        }
        (Some(code), None) => format!("Something went wrong. Error code {code}"),
        (None, Some(stop)) => format!("Battery Limit is now updated to {stop}%"),
        (None, None) => "Your action has been successfully applied".into(),
    }
}

pub(crate) fn uncertain(code: winbattery_core::error_codes::DiagnosticCode) -> bool {
    use winbattery_core::error_codes::DiagnosticCode as Code;
    matches!(
        code,
        Code::RequestTimeout
            | Code::ConnectionLost
            | Code::WorkerTimeout
            | Code::WorkerDropped
            | Code::InvalidResponse
            | Code::MissingMutation
            | Code::WriteUncertain
            | Code::ReadBackUnavailable
            | Code::OutcomeUnknown
            | Code::BiosWriteUncertain
            | Code::BiosReadBackUnavailable
            | Code::BiosReadBackMismatch
            | Code::Internal
    )
}

pub(crate) fn service_message(
    code: Option<winbattery_core::error_codes::DiagnosticCode>,
) -> String {
    match code {
        None => "Winbattery Services is running".into(),
        Some(code) if service_unresponsive(code) => "Service not responding".into(),
        Some(code) => process_message(Some(code), None),
    }
}

pub(crate) fn service_unresponsive(code: winbattery_core::error_codes::DiagnosticCode) -> bool {
    use winbattery_core::error_codes::DiagnosticCode as Code;
    matches!(
        code,
        Code::PipeUnavailable
            | Code::RequestTimeout
            | Code::ConnectionLost
            | Code::WorkerTimeout
            | Code::WorkerDropped
    )
}

impl Notice {
    pub(crate) fn clipboard_text(&self) -> String {
        format!(
            "WinBattery\n{}\nCheck the latest status and inspect Settings → Last change before retrying. A change may already have applied. See ERROR_CODES.md for troubleshooting.",
            self.body
        )
    }
}

/// One explicit event, independent of other events with identical text.
#[derive(Clone, Debug)]
pub(crate) struct Notice {
    pub(crate) id: u64,
    pub(crate) title: String,
    pub(crate) body: String,
    pub(crate) detail: Option<String>,
    pub(crate) severity: Severity,
    pub(crate) action: Option<NoticeAction>,
    pub(crate) created_at: Instant,
    remaining: Option<Duration>,
    updated_at: Instant,
    service_status: bool,
    topic: Option<Topic>,
}

/// Three visible notices and at most sixteen pending notices.
#[derive(Debug, Default)]
pub(crate) struct Center {
    visible: Vec<Notice>,
    pending: VecDeque<Notice>,
    last_id: u64,
    paused: bool,
    conditions: Vec<(Topic, String, Option<NoticeAction>)>,
}

impl Center {
    /// Returns a unique ID, or zero if all slots are persistent or IDs are exhausted.
    /// Oldest visible transient is replaced first, then oldest pending transient.
    pub(crate) fn push(
        &mut self,
        title: String,
        body: String,
        detail: Option<String>,
        severity: Severity,
        action: Option<NoticeAction>,
        now: Instant,
    ) -> u64 {
        let persistent = matches!(severity, Severity::Warning | Severity::Error)
            || action
                .as_ref()
                .is_some_and(|action| !matches!(action, NoticeAction::Acknowledge));
        self.push_notice(
            Notice {
                id: 0,
                title,
                body,
                detail,
                severity,
                action,
                created_at: now,
                remaining: (!persistent).then_some(CONFIRMATION_LIFETIME),
                updated_at: now,
                service_status: false,
                topic: None,
            },
            now,
        )
    }

    pub(crate) fn replace_service_status(
        &mut self,
        body: String,
        detail: Option<String>,
        severity: Severity,
        now: Instant,
    ) -> (u64, Vec<Notice>) {
        if self.last_id == u64::MAX {
            return (0, Vec::new());
        }
        self.tick(now);
        let mut removed = Vec::new();
        let mut index = self.visible.len();
        while index > 0 {
            index -= 1;
            if self.visible[index].service_status {
                removed.push(self.visible.remove(index));
            }
        }
        removed.reverse();
        self.pending.retain(|notice| !notice.service_status);
        let lifetime = match severity {
            Severity::Success | Severity::Info => CONFIRMATION_LIFETIME,
            Severity::Warning | Severity::Error => SERVICE_ERROR_LIFETIME,
        };
        let id = self.push_notice(
            Notice {
                id: 0,
                title: "Action Status".into(),
                body,
                detail,
                severity,
                action: Some(if severity == Severity::Error {
                    NoticeAction::RetryService
                } else {
                    NoticeAction::Acknowledge
                }),
                created_at: now,
                remaining: Some(lifetime),
                updated_at: now,
                service_status: true,
                topic: None,
            },
            now,
        );
        (id, removed)
    }

    pub(crate) fn sync_condition(
        &mut self,
        topic: Topic,
        body: Option<String>,
        action: Option<NoticeAction>,
        now: Instant,
    ) -> Vec<Notice> {
        if self
            .conditions
            .iter()
            .any(|(key, previous, previous_action)| {
                *key == topic && body.as_ref() == Some(previous) && action == *previous_action
            })
        {
            return Vec::new();
        }
        self.conditions.retain(|(key, _, _)| *key != topic);
        let mut removed = Vec::new();
        self.visible.retain(|notice| {
            if notice.topic == Some(topic) {
                removed.push(notice.clone());
                false
            } else {
                true
            }
        });
        self.pending.retain(|notice| notice.topic != Some(topic));
        if let Some(body) = body {
            let id = self.push(
                match topic {
                    Topic::Decision => "Confirm change",
                    Topic::Preferences => "App preferences",
                    _ => "Needs attention",
                }
                .into(),
                body.clone(),
                None,
                Severity::Warning,
                action.clone(),
                now,
            );
            if id != 0 {
                if let Some(notice) = self
                    .visible
                    .iter_mut()
                    .chain(self.pending.iter_mut())
                    .find(|notice| notice.id == id)
                {
                    notice.topic = Some(topic);
                }
                self.conditions.push((topic, body, action));
            }
        }
        self.tick(now);
        removed
    }

    fn push_notice(&mut self, mut notice: Notice, now: Instant) -> u64 {
        let Some(id) = self.last_id.checked_add(1) else {
            return 0;
        };
        self.tick(now);
        if self.visible.len() == MAX_VISIBLE {
            if let Some(index) = self
                .visible
                .iter()
                .position(|notice| notice.remaining.is_some())
            {
                self.visible.remove(index);
            } else if self.pending.len() == MAX_PENDING {
                let Some(index) = self
                    .pending
                    .iter()
                    .position(|notice| notice.remaining.is_some())
                else {
                    return 0;
                };
                self.pending.remove(index);
            }
        }
        notice.id = id;
        if self.visible.len() < MAX_VISIBLE {
            self.visible.push(notice);
        } else {
            // ponytail: bounded model rejects overflow; Settings owns durable details.
            self.pending.push_back(notice);
        }
        self.last_id = id;
        id
    }

    /// Visible notices only, in display order.
    pub(crate) fn items(&self) -> &[Notice] {
        &self.visible
    }

    /// Number awaiting a visible slot; their expiration clocks have not started.
    pub(crate) fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Removes an exact visible or pending ID; call `tick(now)` to fill a freed slot.
    pub(crate) fn dismiss(&mut self, id: u64) -> bool {
        let removed = if let Some(index) = self.visible.iter().position(|notice| notice.id == id) {
            self.visible.remove(index)
        } else if let Some(index) = self.pending.iter().position(|notice| notice.id == id) {
            self.pending.remove(index).unwrap()
        } else {
            return false;
        };
        // User actions can recur immediately; polled conditions stay acknowledged.
        if let Some(topic @ (Topic::Decision | Topic::Preferences)) = removed.topic {
            self.conditions.retain(|(key, _, _)| *key != topic);
        }
        true
    }

    /// Parent combines hover, keyboard focus and hidden-window state into one pause.
    pub(crate) fn set_paused(&mut self, paused: bool, now: Instant) {
        self.tick(now);
        self.paused = paused;
    }

    /// Advances visible lifetimes, promotes pending FIFO and reports display changes.
    pub(crate) fn tick(&mut self, now: Instant) -> bool {
        let previous_len = self.visible.len();
        self.visible.retain_mut(|notice| {
            if !self.paused {
                if let Some(remaining) = &mut notice.remaining {
                    *remaining =
                        remaining.saturating_sub(now.saturating_duration_since(notice.updated_at));
                }
            }
            notice.updated_at = notice.updated_at.max(now);
            notice.remaining != Some(Duration::ZERO)
        });
        let mut changed = self.visible.len() != previous_len;
        while self.visible.len() < MAX_VISIBLE {
            let Some(mut notice) = self.pending.pop_front() else {
                break;
            };
            notice.updated_at = now;
            self.visible.push(notice);
            changed = true;
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn figma_templates_keep_exact_copy_and_dynamic_values() {
        use winbattery_core::error_codes::DiagnosticCode as Code;
        assert_eq!(
            process_message(None, Some(85)),
            "Battery Limit is now updated to 85%"
        );
        assert_eq!(
            process_message(None, None),
            "Your action has been successfully applied"
        );
        assert_eq!(
            process_message(Some(Code::SettingsSave), Some(80)),
            "Something went wrong. Battery limit can’t be applied. Error Code 0x501"
        );
        assert_eq!(
            process_message(Some(Code::ReadBackUnavailable), None),
            "Something went wrong. Error code 0x503"
        );
        assert!(uncertain(Code::ReadBackUnavailable));
        assert!(!uncertain(Code::SettingsSave));
        let mut center = Center::default();
        center.push(
            "Action Status".into(),
            process_message(Some(Code::SettingsSave), None),
            Some("secret test path".into()),
            Severity::Error,
            Some(NoticeAction::CopyError),
            Instant::now(),
        );
        let copied = center.items()[0].clipboard_text();
        assert!(copied.contains("0x501"));
        assert!(!copied.contains("secret test path"));
        assert_eq!(service_message(None), "Winbattery Services is running");
        assert_eq!(
            service_message(Some(Code::RequestTimeout)),
            "Service not responding"
        );
        assert_eq!(
            service_message(Some(Code::ProtocolMismatch)),
            "Something went wrong. Error code 0x301"
        );
        assert_eq!(
            service_message(Some(Code::MissingStatus)),
            "Something went wrong. Error code 0x303"
        );
    }

    fn push(
        center: &mut Center,
        severity: Severity,
        action: Option<NoticeAction>,
        now: Instant,
    ) -> u64 {
        center.push(
            "Event".into(),
            "Measured result".into(),
            None,
            severity,
            action,
            now,
        )
    }

    fn at(start: Instant, milliseconds: u64) -> Instant {
        start + Duration::from_millis(milliseconds)
    }

    fn fill_alerts(center: &mut Center, now: Instant) -> Vec<u64> {
        (0..MAX_VISIBLE)
            .map(|_| push(center, Severity::Warning, None, now))
            .collect()
    }

    #[test]
    fn decision_survives_timeout_cancel_and_replaced_ids_cannot_submit() {
        let now = Instant::now();
        let mut center = Center::default();
        center.sync_condition(
            Topic::Decision,
            Some("Set 80%?".into()),
            Some(NoticeAction::SetLimit(80)),
            now,
        );
        let first = center.items()[0].id;
        center.tick(at(now, 60_000));
        assert_eq!(center.items()[0].id, first);
        center.sync_condition(
            Topic::Decision,
            Some("Set 85%?".into()),
            Some(NoticeAction::SetLimit(85)),
            at(now, 60_000),
        );
        assert!(!center.dismiss(first));
        let second = center.items()[0].id;
        assert_eq!(center.items()[0].action, Some(NoticeAction::SetLimit(85)));
        assert!(center.dismiss(second));
        assert!(!center.dismiss(second));
        assert!(center.items().is_empty());
    }

    #[test]
    fn condition_poll_deduplicates_after_dismissal_until_changed_or_cleared() {
        let now = Instant::now();
        let mut center = Center::default();
        for _ in 0..5 {
            center.sync_condition(
                Topic::History,
                Some("History changed".into()),
                Some(NoticeAction::Settings),
                now,
            );
        }
        assert_eq!(center.items().len(), 1);
        let first = center.items()[0].id;
        center.dismiss(first);
        center.sync_condition(
            Topic::History,
            Some("History changed".into()),
            Some(NoticeAction::Settings),
            now,
        );
        assert!(center.items().is_empty());
        center.sync_condition(Topic::History, None, None, now);
        center.sync_condition(
            Topic::History,
            Some("History changed".into()),
            Some(NoticeAction::Settings),
            now,
        );
        assert_ne!(center.items()[0].id, first);
        center.sync_condition(
            Topic::History,
            Some("New incident".into()),
            Some(NoticeAction::Settings),
            now,
        );
        assert_eq!(center.items().len(), 1);
        assert_eq!(center.items()[0].body, "New incident");
    }

    #[test]
    fn settings_save_failures_stay_visible_until_dismissed_or_saved() {
        let now = Instant::now();
        let mut center = Center::default();
        let fail = |center: &mut Center| {
            center.sync_condition(
                Topic::Preferences,
                Some("Not saved".into()),
                Some(NoticeAction::Acknowledge),
                now,
            );
        };
        fail(&mut center);
        fail(&mut center);
        assert_eq!(center.items().len(), 1);
        assert!(center.dismiss(center.items()[0].id));
        fail(&mut center);
        assert_eq!(center.items().len(), 1);
        center.sync_condition(Topic::Preferences, None, None, now);
        assert!(center.items().is_empty());
    }

    #[test]
    fn cancel_queued_decision_allows_same_choice_again() {
        let now = Instant::now();
        let mut center = Center::default();
        fill_alerts(&mut center, now);
        center.sync_condition(
            Topic::Decision,
            Some("Set limit?".into()),
            Some(NoticeAction::SetLimit(80)),
            now,
        );
        let id = center.pending[0].id;
        assert!(center.dismiss(id));
        center.sync_condition(
            Topic::Decision,
            Some("Set limit?".into()),
            Some(NoticeAction::SetLimit(80)),
            now,
        );
        assert_eq!(center.pending_count(), 1);
        assert_ne!(center.pending[0].id, id);
        center.sync_condition(Topic::Decision, None, None, now);
        assert_eq!(center.pending_count(), 0);
    }

    #[test]
    fn success_info_and_read_only_details_expire_at_exactly_4000ms() {
        let now = Instant::now();
        for severity in [Severity::Success, Severity::Info] {
            for action in [None, Some(NoticeAction::Acknowledge)] {
                let mut center = Center::default();
                push(&mut center, severity, action, now);
                assert!(!center.tick(at(now, 3999)));
                assert_eq!(center.items().len(), 1);
                assert!(center.tick(now + CONFIRMATION_LIFETIME));
                assert!(center.items().is_empty());
                assert!(!center.tick(at(now, 4001)));
            }
        }
    }

    #[test]
    fn warnings_errors_and_required_actions_are_persistent() {
        let now = Instant::now();
        for severity in [
            Severity::Success,
            Severity::Info,
            Severity::Warning,
            Severity::Error,
        ] {
            for action in [
                None,
                Some(NoticeAction::CopyError),
                Some(NoticeAction::Acknowledge),
            ] {
                if matches!(severity, Severity::Success | Severity::Info)
                    && matches!(action, None | Some(NoticeAction::Acknowledge))
                {
                    continue;
                }
                let mut center = Center::default();
                let id = push(&mut center, severity, action, now);
                assert!(!center.tick(at(now, 3_600_000)));
                assert_eq!(center.items()[0].id, id);
                assert!(center.dismiss(id));
            }
        }
    }

    #[test]
    fn service_status_notices_expire_and_recovery_replaces_the_stale_error() {
        let now = Instant::now();
        let mut center = Center::default();
        let condition = push(&mut center, Severity::Warning, None, now);
        let (error, removed) = center.replace_service_status(
            "Service not responding".into(),
            Some("0x201: The service did not answer".into()),
            Severity::Error,
            at(now, 100),
        );
        assert!(removed.is_empty());
        assert_eq!(center.items().len(), 2);
        assert!(!center.tick(at(now, 10_099)));
        let (success, removed) = center.replace_service_status(
            service_message(None),
            None,
            Severity::Success,
            at(now, 10_099),
        );
        assert_eq!(
            removed.iter().map(|notice| notice.id).collect::<Vec<_>>(),
            [error]
        );
        assert_eq!(
            center
                .items()
                .iter()
                .map(|notice| notice.id)
                .collect::<Vec<_>>(),
            [condition, success]
        );
        assert!(!center.dismiss(error));
        assert!(!center.tick(at(now, 14_098)));
        assert!(center.tick(at(now, 14_099)));
        assert_eq!(
            center
                .items()
                .iter()
                .map(|notice| notice.id)
                .collect::<Vec<_>>(),
            [condition]
        );
    }

    #[test]
    fn service_error_keeps_its_budget_while_interaction_pauses_the_center() {
        let now = Instant::now();
        let mut center = Center::default();
        let (error, _) = center.replace_service_status(
            "Service not responding".into(),
            None,
            Severity::Error,
            now,
        );
        center.set_paused(true, at(now, 2_000));
        assert!(!center.tick(at(now, 60_000)));
        center.set_paused(false, at(now, 60_000));
        assert!(!center.tick(at(now, 67_999)));
        assert_eq!(center.items()[0].id, error);
        assert!(center.tick(at(now, 68_000)));
        assert!(center.items().is_empty());
    }

    #[test]
    fn hover_focus_pause_and_repeated_pause_preserve_remaining_time() {
        let now = Instant::now();
        let mut center = Center::default();
        push(&mut center, Severity::Success, None, now);
        center.set_paused(true, at(now, 1500));
        assert!(!center.tick(at(now, 10_000)));
        center.set_paused(true, at(now, 20_000));
        center.set_paused(false, at(now, 30_000));
        assert!(!center.tick(at(now, 32_499)));
        assert_eq!(center.items().len(), 1);
        assert!(center.tick(at(now, 32_500)));
        assert!(center.items().is_empty());
    }

    #[test]
    fn notices_pushed_while_hidden_receive_the_full_budget_after_resume() {
        let now = Instant::now();
        let mut center = Center::default();
        center.set_paused(true, now);
        push(&mut center, Severity::Info, None, at(now, 100));
        assert!(!center.tick(at(now, 10_000)));
        center.set_paused(false, at(now, 20_000));
        assert!(!center.tick(at(now, 23_999)));
        assert!(center.tick(at(now, 24_000)));
    }

    #[test]
    fn repeated_resume_does_not_reset_or_discard_elapsed_time() {
        let now = Instant::now();
        let mut center = Center::default();
        push(&mut center, Severity::Success, None, now);
        center.set_paused(false, at(now, 1000));
        center.set_paused(false, at(now, 3000));
        assert!(!center.tick(at(now, 3999)));
        assert!(center.tick(at(now, 4000)));
    }

    #[test]
    fn duplicate_text_is_a_new_event_with_independent_deadline_and_metadata() {
        let now = Instant::now();
        let mut center = Center::default();
        let first = center.push(
            "Saved".into(),
            "Read back".into(),
            Some("Evidence".into()),
            Severity::Info,
            Some(NoticeAction::Acknowledge),
            now,
        );
        let second = center.push(
            "Saved".into(),
            "Read back".into(),
            Some("Evidence".into()),
            Severity::Info,
            Some(NoticeAction::Acknowledge),
            at(now, 1000),
        );
        assert_ne!(first, second);
        let notice = &center.items()[0];
        assert_eq!(notice.title, "Saved");
        assert_eq!(notice.body, "Read back");
        assert_eq!(notice.detail.as_deref(), Some("Evidence"));
        assert_eq!(notice.severity, Severity::Info);
        assert_eq!(notice.action, Some(NoticeAction::Acknowledge));
        assert_eq!(notice.created_at, now);
        assert!(center.tick(at(now, 4000)));
        assert_eq!(center.items().len(), 1);
        assert_eq!(center.items()[0].id, second);
        assert_eq!(center.items()[0].created_at, at(now, 1000));
        assert!(!center.tick(at(now, 4999)));
        assert!(center.tick(at(now, 5000)));
    }

    #[test]
    fn stale_dismissal_ids_cannot_remove_a_new_event() {
        let now = Instant::now();
        let mut center = Center::default();
        let first = push(&mut center, Severity::Success, None, now);
        assert!(center.dismiss(first));
        let second = push(&mut center, Severity::Success, None, now);
        for stale in [first, 0, u64::MAX] {
            assert!(!center.dismiss(stale));
            assert_eq!(center.items()[0].id, second);
        }
        assert!(center.dismiss(second));
        assert!(!center.dismiss(second));
    }

    #[test]
    fn fourth_notice_evicts_oldest_visible_transient_not_alerts() {
        let now = Instant::now();
        let mut center = Center::default();
        let warning = push(&mut center, Severity::Warning, None, now);
        let transient = push(&mut center, Severity::Success, None, now);
        let error = push(&mut center, Severity::Error, None, now);
        let latest = push(&mut center, Severity::Info, None, now);
        assert_eq!(
            center
                .items()
                .iter()
                .map(|notice| notice.id)
                .collect::<Vec<_>>(),
            [warning, error, latest]
        );
        assert!(!center.dismiss(transient));
        assert_eq!(center.pending_count(), 0);
    }

    #[test]
    fn queued_confirmation_does_not_age_before_promotion() {
        let now = Instant::now();
        let mut center = Center::default();
        let alerts = fill_alerts(&mut center, now);
        let queued = push(&mut center, Severity::Success, None, at(now, 100));
        assert_eq!(center.items().len(), MAX_VISIBLE);
        assert_eq!(center.pending_count(), 1);
        assert!(!center.tick(at(now, 3_600_000)));
        assert!(center.dismiss(alerts[0]));
        assert!(center.tick(at(now, 3_600_000)));
        assert_eq!(center.items()[2].id, queued);
        assert_eq!(center.items()[2].created_at, at(now, 100));
        assert_eq!(center.pending_count(), 0);
        assert!(!center.tick(at(now, 3_603_999)));
        assert!(center.tick(at(now, 3_604_000)));
        assert_eq!(center.items().len(), 2);
    }

    #[test]
    fn dismiss_to_tick_gap_does_not_charge_hidden_time_to_pending_notice() {
        let now = Instant::now();
        let mut center = Center::default();
        let alerts = fill_alerts(&mut center, now);
        let queued = push(&mut center, Severity::Info, None, now);
        assert!(center.dismiss(alerts[0]));
        assert_eq!(center.items().len(), 2);
        assert!(center.tick(at(now, 60_000)));
        assert_eq!(center.items()[2].id, queued);
        assert!(!center.tick(at(now, 63_999)));
        assert!(center.tick(at(now, 64_000)));
    }

    #[test]
    fn expiry_promotes_fifo_without_charging_prior_elapsed_time() {
        let now = Instant::now();
        let mut center = Center::default();
        let alerts = fill_alerts(&mut center, now);
        let first = push(&mut center, Severity::Success, None, now);
        let second = push(&mut center, Severity::Info, None, now);
        assert!(center.dismiss(alerts[0]));
        assert!(center.tick(now));
        assert_eq!(center.items()[2].id, first);
        assert!(center.tick(at(now, 60_000)));
        assert_eq!(center.items()[2].id, second);
        assert!(!center.tick(at(now, 63_999)));
        assert!(center.tick(at(now, 64_000)));
    }

    #[test]
    fn queued_dismissal_does_not_remove_or_promote_visible_items() {
        let now = Instant::now();
        let mut center = Center::default();
        let alerts = fill_alerts(&mut center, now);
        let queued = push(&mut center, Severity::Success, None, now);
        let next = push(&mut center, Severity::Error, None, now);
        assert!(center.dismiss(queued));
        assert!(!center.dismiss(queued));
        assert_eq!(center.pending_count(), 1);
        assert_eq!(
            center
                .items()
                .iter()
                .map(|notice| notice.id)
                .collect::<Vec<_>>(),
            alerts
        );
        assert!(center.dismiss(alerts[0]));
        assert!(center.tick(now));
        assert_eq!(center.items()[2].id, next);
    }

    #[test]
    fn pending_overflow_evicts_transient_not_accepted_alerts() {
        let now = Instant::now();
        let mut center = Center::default();
        let mut alerts = fill_alerts(&mut center, now);
        let transient = push(&mut center, Severity::Info, None, now);
        for _ in 1..MAX_PENDING {
            alerts.push(push(&mut center, Severity::Error, None, now));
        }
        let newest = push(&mut center, Severity::Warning, None, now);
        assert_ne!(newest, 0);
        assert_eq!(center.items().len(), MAX_VISIBLE);
        assert_eq!(center.pending_count(), MAX_PENDING);
        assert!(!center.dismiss(transient));
        for id in alerts.into_iter().chain([newest]) {
            assert!(center.dismiss(id));
        }
        assert_eq!(center.pending_count(), 0);
        assert!(center.items().is_empty());
    }

    #[test]
    fn all_persistent_overflow_rejects_new_events_without_dropping_alerts() {
        let now = Instant::now();
        let mut center = Center::default();
        let mut alerts = fill_alerts(&mut center, now);
        for _ in 0..MAX_PENDING {
            alerts.push(push(&mut center, Severity::Error, None, now));
        }
        assert_eq!(push(&mut center, Severity::Warning, None, now), 0);
        assert_eq!(push(&mut center, Severity::Success, None, now), 0);
        assert_eq!(center.items().len(), MAX_VISIBLE);
        assert_eq!(center.pending_count(), MAX_PENDING);
        for id in alerts {
            assert!(center.dismiss(id));
        }
        assert!(!center.tick(now));
        assert!(center.items().is_empty());
        assert_eq!(center.pending_count(), 0);
    }

    #[test]
    fn id_exhaustion_rejects_without_reusing_or_evicting_an_event() {
        let now = Instant::now();
        let mut center = Center::default();
        let first = push(&mut center, Severity::Success, None, now);
        center.last_id = u64::MAX;
        assert_eq!(push(&mut center, Severity::Warning, None, now), 0);
        assert_eq!(center.items().len(), 1);
        assert_eq!(center.items()[0].id, first);
    }
}
