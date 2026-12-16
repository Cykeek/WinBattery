use gpui::Context;
use winbattery_core::error_codes::{DiagnosticCode as Code, DiagnosticError};
use winbattery_core::ipc::{Request, Response, TelemetryCollection};

use crate::{WinBattery, bootstrap::Startup, client, notifications};

fn actionable(state: Option<&TelemetryCollection>, now: u64) -> bool {
    state.is_some_and(|state| {
        state.current(now) && matches!(state.runtime.as_deref(), Some("Running" | "Stopped"))
    })
}

fn confirmed(
    result: &Result<Response, DiagnosticError>,
    enabled: bool,
    now: u64,
) -> Result<(), DiagnosticError> {
    match result {
        Ok(Response::TelemetryCollection { state, error: None }) if state.matches(enabled, now) => {
            Ok(())
        }
        Ok(Response::TelemetryCollection { error, .. }) => Err(DiagnosticError::new(
            Code::OutcomeUnknown,
            error.clone().unwrap_or_else(|| {
                "DiagTrack change not confirmed; wait for the next status update before retrying".into()
            }),
        )),
        Ok(Response::Error { message, code }) => Err(DiagnosticError::new(
            code.unwrap_or(Code::Internal),
            message,
        )),
        Err(error) => Err(error.clone()),
        _ => Err(DiagnosticError::new(
            Code::InvalidResponse,
            "DiagTrack outcome unknown; wait for the next status update before retrying",
        )),
    }
}

impl WinBattery {
    pub(super) fn can_set_telemetry(&self, now: u64) -> bool {
        !self.busy
            && self.startup == Startup::Ready
            && self.status.as_ref().is_some_and(|status| {
                client::require_protocol(status.protocol_version).is_ok()
                    && actionable(status.telemetry_collection.as_ref(), now)
            })
    }

    pub(super) fn set_telemetry(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let now = winbattery_core::now_ms();
        if !self.can_set_telemetry(now)
            || self
                .status
                .as_ref()
                .and_then(|status| status.telemetry_collection.as_ref())
                .is_some_and(|state| state.matches(enabled, now))
        {
            return;
        }
        self.send(Request::SetTelemetryCollection { enabled }, cx);
    }

    pub(super) fn apply_telemetry_action(
        &mut self,
        epoch: u64,
        result: Result<Response, DiagnosticError>,
        request: &Request,
    ) {
        let Request::SetTelemetryCollection { enabled } = request else {
            return;
        };
        let error = confirmed(&result, *enabled, winbattery_core::now_ms()).err();
        if let Ok(Response::TelemetryCollection { state, .. }) = &result {
            if let Some(status) = self.status.as_mut() {
                status.telemetry_collection = Some(state.clone());
            }
        } else if let Some(status) = self.status.as_mut() {
            status.telemetry_collection = None;
        }
        let message = error.as_ref().map(ToString::to_string).unwrap_or_else(|| {
            format!(
                "Windows telemetry collection {}. Windows state confirmed.",
                if *enabled { "enabled" } else { "disabled" }
            )
        });
        crate::log::detailed_with_op(
            if error.is_some() {
                winbattery_core::devlog::Level::Warn
            } else {
                winbattery_core::devlog::Level::Info
            },
            "app.telemetry_result",
            message.clone(),
            winbattery_core::devlog::LogContext {
                op: Some(format!("epoch-{epoch}")),
                outcome: Some(if error.is_some() { "error" } else { "ok" }.into()),
                fields: serde_json::json!({"enabled_requested": enabled}),
                ..Default::default()
            },
        );
        self.notifications.push(
            "Windows telemetry collection".into(),
            message,
            None,
            if error.is_some() {
                notifications::Severity::Error
            } else {
                notifications::Severity::Success
            },
            Some(if error.is_some() {
                notifications::NoticeAction::CopyError
            } else {
                notifications::NoticeAction::Acknowledge
            }),
            std::time::Instant::now(),
        );
        self.replies
            .finish_action(epoch, error.map(|error| error.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_rejects_unknown_stale_pending_and_false_success() {
        let mut state = TelemetryCollection {
            runtime: Some("Stopped".into()),
            startup: Some("Disabled".into()),
            measured_at_ms: 100,
            error: None,
        };
        assert!(!actionable(None, 100));
        assert!(actionable(Some(&state), 100));
        assert!(!actionable(Some(&state), 15_101));
        let response = |state| Ok(Response::TelemetryCollection { state, error: None });
        assert!(confirmed(&response(state.clone()), true, 100).is_err());
        assert!(confirmed(&response(state.clone()), false, 100).is_ok());
        state.runtime = Some("Starting".into());
        assert!(!actionable(Some(&state), 100));
        state.runtime = Some("Running".into());
        state.startup = Some("Automatic".into());
        assert!(confirmed(&response(state), true, 100).is_ok());
        assert!(confirmed(&Ok(Response::Ok), true, 100).is_err());
    }
}
