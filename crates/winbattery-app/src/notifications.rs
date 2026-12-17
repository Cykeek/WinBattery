use std::collections::VecDeque;
use std::time::{Duration, Instant};

const MAX_VISIBLE: usize = 3;
const MAX_PENDING: usize = 16;
const CONFIRMATION_LIFETIME: Duration = Duration::from_millis(4000);
const SERVICE_ERROR_LIFETIME: Duration = Duration::from_secs(10);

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

#[derive(Debug, Default)]
pub(crate) struct Center {
    visible: Vec<Notice>,
    pending: VecDeque<Notice>,
    last_id: u64,
    paused: bool,
    conditions: Vec<(Topic, String, Option<NoticeAction>)>,
}

impl Center {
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
            self.pending.push_back(notice);
        }
        self.last_id = id;
        id
    }

    pub(crate) fn items(&self) -> &[Notice] {
        &self.visible
    }

    pub(crate) fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub(crate) fn dismiss(&mut self, id: u64) -> bool {
        let removed = if let Some(index) = self.visible.iter().position(|notice| notice.id == id) {
            self.visible.remove(index)
        } else if let Some(index) = self.pending.iter().position(|notice| notice.id == id) {
            self.pending.remove(index).unwrap()
        } else {
            return false;
        };

        if let Some(topic @ (Topic::Decision | Topic::Preferences)) = removed.topic {
            self.conditions.retain(|(key, _, _)| *key != topic);
        }
        true
    }

    pub(crate) fn set_paused(&mut self, paused: bool, now: Instant) {
        self.tick(now);
        self.paused = paused;
    }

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
#[path = "tests/notifications.rs"]
mod tests;
