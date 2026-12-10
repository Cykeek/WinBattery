use gpui::{Context, Div, FontWeight, KeyDownEvent, div, prelude::*, px};
use winbattery_core::error_codes::{DiagnosticCode as Code, DiagnosticError};
use winbattery_core::ipc::{Request, Response, TelemetryCollection};

use crate::{
    Palette, WinBattery, bootstrap::Startup, card, client, focus_ring, next_tab, notifications,
    rgba, status_row, txt,
};

fn actionable(state: Option<&TelemetryCollection>, now: u64) -> bool {
    state.is_some_and(|state| {
        state.current(now) && matches!(state.runtime.as_deref(), Some("Running" | "Stopped"))
    })
}

pub(super) fn settings_card(app: &WinBattery, p: Palette, cx: &mut Context<WinBattery>) -> Div {
    let now = winbattery_core::now_ms();
    let state = app
        .status
        .as_ref()
        .and_then(|status| status.telemetry_collection.as_ref());
    let known = state.is_some_and(|state| state.current(now));
    let on = state.is_some_and(|state| state.matches(true, now));
    let disabled = app.busy
        || app.startup != Startup::Ready
        || !actionable(state, now)
        || !app
            .status
            .as_ref()
            .is_some_and(|status| client::require_protocol(status.protocol_version).is_ok());
    let control = div()
        .id("telemetry-collection-toggle")
        .flex()
        .items_center()
        .gap_2()
        .px(px(12.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(rgba(p.border))
        .child(
            div()
                .w(px(44.0))
                .h(px(24.0))
                .px(px(2.0))
                .flex()
                .items_center()
                .rounded_full()
                .bg(rgba(if on { p.accent } else { p.border }))
                .when(on, |this| this.justify_end())
                .child(div().size(px(20.0)).rounded_full().bg(rgba(if on {
                    p.accent_text
                } else {
                    p.text
                }))),
        )
        .child(txt(
            if !known {
                "Unavailable"
            } else if on {
                "On"
            } else if state.is_some_and(|state| state.matches(false, now)) {
                "Off"
            } else {
                "Not fully enabled"
            },
            12,
            p.text,
        ))
        .when(disabled, |this| this.opacity(0.5))
        .when(!disabled, |this| {
            this.tab_index(next_tab())
                .cursor_pointer()
                .map(|button| focus_ring(button, p))
                .hover(move |style| style.bg(rgba(p.surface_hover)))
                .active(|style| style.opacity(0.75))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_telemetry(cx)))
                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                    if crate::activation_key(&event.keystroke.key) {
                        this.toggle_telemetry(cx);
                    }
                }))
        });
    card(p).child(div().flex().flex_col().gap_2()
        .child(txt("Windows telemetry collection (DiagTrack)", 14, p.text).font_weight(FontWeight::MEDIUM))
        .child(txt("Changes Windows diagnostic collection system-wide. On: Automatic + Running. Off: Disabled + Stopped. Does not guarantee per-app energy records.", 11, p.muted))
        .child(status_row("Status", state.filter(|_| known).and_then(|state| state.runtime.clone()).unwrap_or_else(|| "Unavailable".into()), p))
        .child(status_row("Startup type", state.filter(|_| known).and_then(|state| state.startup.clone()).unwrap_or_else(|| "Unknown".into()), p))
        .child(control)
        .when(app.busy, |this| this.child(txt("Waiting for confirmed Windows state…", 11, p.muted)))
        .when(state.is_none(), |this| this.child(txt("Connect to a service build that supports telemetry control, then refresh.", 11, p.muted)))
        )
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
                "DiagTrack change not confirmed; refresh before retrying".into()
            }),
        )),
        Ok(Response::Error { message, code }) => Err(DiagnosticError::new(
            code.unwrap_or(Code::Internal),
            message,
        )),
        Err(error) => Err(error.clone()),
        _ => Err(DiagnosticError::new(
            Code::InvalidResponse,
            "DiagTrack outcome unknown; refresh before retrying",
        )),
    }
}

impl WinBattery {
    fn toggle_telemetry(&mut self, cx: &mut Context<Self>) {
        let now = winbattery_core::now_ms();
        let state = self
            .status
            .as_ref()
            .and_then(|status| status.telemetry_collection.as_ref());
        if self.busy || self.startup != Startup::Ready || !actionable(state, now) {
            return;
        }
        let enabled = !state.unwrap().matches(true, now);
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
