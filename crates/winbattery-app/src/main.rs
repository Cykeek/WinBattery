#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!(
    "WinBattery targets Windows only: the window, tray and service protocol are Windows-native."
);

mod appicons;
mod assets;
mod bios_controls;
mod bios_input;
mod bootstrap;
mod client;
mod home_presentation;
mod log;
mod motion;
mod notification_view;
mod notifications;
mod prefs;
mod reply_order;
mod settings;
mod single;
mod startup_loading;
mod startup_snapshot;
mod telemetry_collection;
mod tokens;
mod tray;
mod tray_icon;
mod unsupported_device;
mod window_controls;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

use assets::Assets;
use bootstrap::Startup;
use gpui::prelude::*;
use gpui::{
    Application, Bounds, Context, Div, ElementId, FocusHandle, FontWeight, IntoElement, Pixels,
    Render, ScrollHandle, SharedString, Stateful, Window, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowOptions, div, img, px, rgba,
    size,
};
use home_presentation::{HomePresentation, HomeValues, health_values};
use prefs::{ExitBehavior, UiScale};
use settings::SettingsTab;
use winbattery_core::charging::ChargeFlow;
use winbattery_core::conflict::{ConflictResolution, ConflictState};
use winbattery_core::devlog::Level;
use winbattery_core::error_codes::{DiagnosticCode as Code, DiagnosticError};
use winbattery_core::ipc::{MutationOutcome, RecordState, Request, Response, StatusSnapshot};
use winbattery_core::policy::EffectiveMode;
use winbattery_core::rate::RateSeries;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BiosAuthState {
    Idle,
    Busy,
    Success,
    Rejected,
    Unconfirmed,
}

#[derive(Clone, Copy)]
struct Palette {
    bg: u32,
    surface: u32,
    surface_hover: u32,
    border: u32,
    text: u32,
    muted: u32,
    accent: u32,
    accent_hover: u32,
    accent_text: u32,
    success: u32,
    warning: u32,
    danger: u32,
    focus_ring: Option<u32>,
}

fn palette(dark: bool) -> Palette {
    let default_accent = if dark { 0x60CDFFFF } else { 0x0067C0FF };
    let accent = system_accent().unwrap_or(default_accent);
    let accent_hover = lighten(accent, 0.18);
    let accent_text = if luminance(accent) > 0.55 {
        0x000000FF
    } else {
        0xFFFFFFFF
    };

    if dark {
        Palette {
            bg: 0x202020FF,
            surface: 0x2B2B2BFF,
            surface_hover: 0x363636FF,
            border: 0xFFFFFF1A,
            text: 0xFFFFFFFF,
            muted: 0xB8B8B8FF,
            accent,
            accent_hover,
            accent_text,
            success: 0x6CCB5FFF,
            warning: 0xFCE100FF,
            danger: 0xFF99A4FF,
            focus_ring: None,
        }
    } else {
        Palette {
            bg: 0xF3F3F3FF,
            surface: 0xFFFFFFFF,
            surface_hover: 0xFFFFFFFF,
            border: 0x00000014,
            text: 0x1B1B1BFF,
            muted: 0x5D5D5DFF,
            accent,
            accent_hover,
            accent_text,
            success: 0x0F7B0FFF,
            warning: 0x9D5D00FF,
            danger: 0xC42B1CFF,
            focus_ring: None,
        }
    }
}

fn system_accent() -> Option<u32> {
    use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, GetSysColor};

    let color = unsafe { GetSysColor(COLOR_HIGHLIGHT) };
    if color == 0 {
        return None;
    }
    let red = (color & 0xFF) as u32;
    let green = ((color >> 8) & 0xFF) as u32;
    let blue = ((color >> 16) & 0xFF) as u32;
    Some((red << 24) | (green << 16) | (blue << 8) | 0xFF)
}

fn luminance(color: u32) -> f32 {
    let red = ((color >> 24) & 0xFF) as f32 / 255.0;
    let green = ((color >> 16) & 0xFF) as f32 / 255.0;
    let blue = ((color >> 8) & 0xFF) as f32 / 255.0;
    0.299 * red + 0.587 * green + 0.114 * blue
}

fn lighten(color: u32, amount: f32) -> u32 {
    let red = ((color >> 24) & 0xFF) as f32;
    let green = ((color >> 16) & 0xFF) as f32;
    let blue = ((color >> 8) & 0xFF) as f32;
    let alpha = color & 0xFF;
    let red = (red + (255.0 - red) * amount) as u32;
    let green = (green + (255.0 - green) * amount) as u32;
    let blue = (blue + (255.0 - blue) * amount) as u32;
    (red << 24) | (green << 16) | (blue << 8) | alpha
}

struct WinBattery {
    unsupported: unsupported_device::Gate,
    page: Page,
    settings_tab: SettingsTab,
    bios_password: zeroize::Zeroizing<String>,
    bios_input_focus: FocusHandle,
    bios_auth_submit_focus: FocusHandle,
    bios_auth_close_focus: FocusHandle,
    bios_auth_error: Option<String>,
    bios_auth_open: bool,
    bios_auth_state: BiosAuthState,
    bios_auth_epoch: u64,
    bios_auth_focus_pending: bool,

    bios_rows: Vec<winbattery_core::bios::BiosControl>,
    status: Option<StatusSnapshot>,
    error: Option<DiagnosticError>,
    replies: reply_order::ReplyOrder,
    mutation: Option<MutationOutcome>,

    busy: bool,

    startup: Startup,
    loading: startup_loading::State,
    home_values: HomeValues,
    startup_events: Option<std::sync::mpsc::Receiver<startup_loading::Stage>>,
    service_started_at: Option<SystemTime>,

    preferences: prefs::AppPrefs,

    focus: FocusHandle,
    focus_seeded: bool,
    keyboard_focus: bool,

    rate_hover: Option<f32>,

    graph_hover: Option<usize>,

    scroll: ScrollHandle,
    notifications: notifications::Center,
    notification_focus: FocusHandle,
    notification_return_focus: Option<FocusHandle>,
    notification_hovered: bool,
    notification_hovered_cards: Vec<u64>,
    notification_focused: bool,
    notification_window_active: bool,
    notification_task: gpui::Task<()>,
    notification_subscriptions: Vec<gpui::Subscription>,
    notification_exits: Vec<notification_view::NoticeExit>,
    notification_positions: Vec<(u64, Rc<RefCell<notification_view::NoticePresentation>>)>,
}

impl WinBattery {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let page = match std::env::var("BG_START_PAGE").as_deref() {
            Ok("settings") => Page::Settings,
            _ => Page::Home,
        };

        let settings_tab = std::env::var("BG_SETTINGS_TAB")
            .ok()
            .as_deref()
            .and_then(SettingsTab::from_env)
            .unwrap_or(SettingsTab::General);

        let mut app = Self {
            unsupported: unsupported_device::Gate::default(),
            page,
            settings_tab,
            bios_password: Default::default(),
            bios_input_focus: cx.focus_handle().tab_stop(true),
            bios_auth_submit_focus: cx.focus_handle().tab_stop(true),
            bios_auth_close_focus: cx.focus_handle().tab_stop(true),
            bios_auth_error: None,
            bios_auth_open: false,
            bios_auth_state: BiosAuthState::Idle,
            bios_auth_epoch: 0,
            bios_auth_focus_pending: false,
            bios_rows: Vec::new(),
            status: None,
            error: None,
            replies: reply_order::ReplyOrder::default(),
            mutation: None,
            busy: true,
            startup: Startup::Starting,
            loading: startup_loading::State::new(),
            home_values: HomeValues::default(),
            startup_events: None,
            service_started_at: None,
            preferences: prefs::load(),
            focus: cx.focus_handle(),
            focus_seeded: false,
            keyboard_focus: false,
            rate_hover: None,
            graph_hover: None,
            scroll: ScrollHandle::new(),
            notifications: notifications::Center::default(),
            notification_focus: cx.focus_handle(),
            notification_return_focus: None,
            notification_hovered: false,
            notification_hovered_cards: Vec::new(),
            notification_focused: false,
            notification_window_active: window.is_window_active(),
            notification_task: gpui::Task::ready(()),
            notification_subscriptions: Vec::new(),
            notification_exits: Vec::new(),
            notification_positions: Vec::new(),
        };
        app.notifications
            .set_paused(!window.is_window_active(), Instant::now());
        app.notification_subscriptions = vec![
            cx.on_focus_in(&app.notification_focus, window, |this, _, cx| {
                this.notification_focused = true;
                this.notifications.set_paused(true, Instant::now());
                cx.notify();
            }),
            cx.on_focus_out(&app.notification_focus, window, |this, _, window, cx| {
                this.notification_focused = false;
                this.notifications.set_paused(
                    this.notification_hovered
                        || !this.notification_hovered_cards.is_empty()
                        || !window.is_window_active(),
                    Instant::now(),
                );
                cx.notify();
            }),
            cx.observe_window_activation(window, |this, window, cx| {
                this.notification_window_active = window.is_window_active();
                if !window.is_window_active() {
                    this.bios_password = Default::default();
                }
                this.notifications.set_paused(
                    this.notification_hovered
                        || !this.notification_hovered_cards.is_empty()
                        || this.notification_focused
                        || !window.is_window_active(),
                    Instant::now(),
                );
                cx.notify();
            }),
        ];
        app.notification_task = cx.spawn(async |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(100))
                    .await;
                if this
                    .update(cx, |this, cx| {
                        let now = Instant::now();
                        if this.loading.running() {
                            this.drain_startup_events();
                            cx.notify();
                        }
                        let was_blocked = this.unsupported.blocked();
                        this.unsupported
                            .sync(this.status.as_ref(), winbattery_core::now_ms());
                        if this.unsupported.expired(now) {
                            crate::log::info(
                                "app.unsupported_exit",
                                "unsupported-device countdown completed; exiting app only",
                            );
                            tray::exit();
                            return;
                        }
                        if this.unsupported.blocked() || was_blocked {
                            cx.notify();
                        }
                        let hovered = this.notification_hovered_cards.len();
                        this.notification_hovered_cards.retain(|id| {
                            this.notifications
                                .items()
                                .iter()
                                .any(|notice| notice.id == *id)
                        });
                        if hovered != this.notification_hovered_cards.len() {
                            this.notifications.set_paused(
                                this.notification_hovered
                                    || !this.notification_hovered_cards.is_empty()
                                    || this.notification_focused
                                    || !this.notification_window_active,
                                Instant::now(),
                            );
                            cx.notify();
                        }
                        let before = this.notifications.items().to_vec();
                        if this.notifications.tick(Instant::now()) {
                            for notice in before {
                                if !this
                                    .notifications
                                    .items()
                                    .iter()
                                    .any(|item| item.id == notice.id)
                                {
                                    this.record_notification_exit(notice, Instant::now());
                                }
                            }
                            cx.notify();
                        }
                        let old = this.notification_exits.len();
                        this.notification_exits.retain(|exit| exit.active());
                        if old != this.notification_exits.len() {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        tray::set_keep_running(app.preferences.exit_behavior == ExitBehavior::Tray);
        if let Some(hwnd) = native_hwnd(window)
            && let Err(error) = window_controls::install(hwnd, app.preferences.ui_scale)
        {
            app.preference_notice(Some(format!(
                "Interface scale could not be applied: {error}"
            )));
            crate::log::warn(
                "app.ui_scale_failed",
                "window adapter could not be installed",
            );
        }
        if client::private_capture() {
            if let Ok(stop) = std::env::var("BG_CONFIRM_STOP")
                .unwrap_or_default()
                .parse::<u8>()
            {
                app.limit_confirmation(stop);
            } else if std::env::var("BG_CONFIRM_RESTORE").is_ok() {
                app.restore_confirmation();
            }
        }
        app.ensure_service(cx);
        app.start_polling(cx);
        crate::log::detailed(
            Level::Info,
            "app.ready",
            "window created and polling started",
            None,
            None,
            None,
            serde_json::json!({
                "exit_behavior": format!("{:?}", app.preferences.exit_behavior),
                "ui_scale": app.preferences.ui_scale.percent(),
                "private_capture": client::private_capture(),
            }),
        );
        app
    }

    fn push_service_notice(
        &mut self,
        body: String,
        detail: Option<String>,
        severity: notifications::Severity,
    ) {
        let now = Instant::now();
        let body_for_log = body.clone();
        let severity_name = format!("{severity:?}");
        let (_, removed) = self
            .notifications
            .replace_service_status(body, detail, severity, now);
        let removed_count = removed.len();
        crate::log::detailed(
            if severity == notifications::Severity::Error {
                Level::Warn
            } else {
                Level::Info
            },
            "notification.service_status",
            body_for_log,
            None,
            None,
            None,
            serde_json::json!({"severity": severity_name, "replaced_count": removed_count}),
        );
        if removed.is_empty() {
            return;
        }
        let removed_ids: Vec<u64> = removed.iter().map(|notice| notice.id).collect();
        for notice in removed {
            self.record_notification_exit(notice, now);
        }
        self.notification_hovered_cards
            .retain(|id| !removed_ids.contains(id));
        self.notifications.set_paused(
            self.notification_hovered
                || !self.notification_hovered_cards.is_empty()
                || self.notification_focused
                || !self.notification_window_active,
            now,
        );
    }

    fn apply_status(&mut self, result: Result<Response, DiagnosticError>) {
        let was_online = self.status.is_some();
        let failure = match result {
            Ok(Response::Status(status)) => {
                if let Err(error) = client::require_protocol(status.protocol_version) {
                    self.status = None;
                    self.error = Some(error.clone());
                    Some(error.code)
                } else {
                    if matches!(
                        status.bios_authentication,
                        winbattery_core::bios::BiosAuthentication::Authenticated
                            | winbattery_core::bios::BiosAuthentication::NotRequired
                    ) && bios_controls::inventory_confirmed(&status)
                    {
                        self.bios_auth_error = None;
                    }
                    bios_controls::update_settings_rows(&mut self.bios_rows, &status);
                    self.status = Some(*status);
                    self.error = None;
                    None
                }
            }
            Ok(Response::Error { message, code }) => {
                self.error = Some(DiagnosticError::new(
                    code.unwrap_or(Code::Internal),
                    message,
                ));
                self.status = None;
                Some(code.unwrap_or(Code::Internal))
            }
            Ok(_) => {
                self.error = Some(DiagnosticError::new(
                    Code::MissingStatus,
                    "The service returned no status snapshot.",
                ));
                self.status = None;
                Some(Code::MissingStatus)
            }
            Err(error) => {
                self.error = Some(error.clone());
                self.status = None;
                Some(error.code)
            }
        };
        if self.status.as_ref().is_none_or(|status| {
            charging_rate_segments(status, winbattery_core::now_ms()).is_empty()
        }) {
            self.rate_hover = None;
        }
        let online = self.status.is_some();
        self.unsupported
            .sync(self.status.as_ref(), winbattery_core::now_ms());
        if let Some(status) = &self.status {
            for (topic, body, action) in notifications::status_conditions(status) {
                self.sync_popup(topic, body, action);
            }
        }
        if online != was_online && self.startup == Startup::Ready {
            let detail = if online {
                None
            } else {
                self.error.as_ref().map(ToString::to_string)
            };
            self.push_service_notice(
                notifications::service_message(failure),
                detail,
                if online {
                    notifications::Severity::Success
                } else {
                    notifications::Severity::Error
                },
            );
        }
        if online != was_online || failure.is_some() {
            let now = winbattery_core::now_ms();
            let status = self.status.as_ref();
            let state = status.and_then(|status| status.state.as_ref());
            crate::log::detailed(
                if failure.is_some() {
                    Level::Warn
                } else {
                    Level::Info
                },
                "app.status_transition",
                if online {
                    "service online"
                } else {
                    "service offline"
                },
                failure.map(|code| format!("{code:?}")),
                None,
                Some(if online { "online" } else { "offline" }),
                serde_json::json!({
                    "was_online": was_online,
                    "startup": format!("{:?}", self.startup),
                    "protocol_version": status.map(|status| status.protocol_version),
                    "percent": state.map(|state| state.percent),
                    "ac_online": state.map(|state| state.ac_online),
                    "charging_flag": state.map(|state| state.charging),
                    "flow": status.map(|status| format!("{:?}", status.charging.flow)),
                    "reading_current": status.map(|status| status.reading_is_current(now)),
                    "runtime_visible": status.map(|status| !status.app_usage.rows.is_empty()),
                    "remaining_seconds": state.and_then(|state| state.remaining_seconds),
                    "error": self.error.as_ref().map(ToString::to_string),
                    "error_code": self.error.as_ref().map(|error| format!("{:?}", error.code)),
                }),
            );
        }
    }

    fn apply_action(
        &mut self,
        epoch: u64,
        result: Result<Response, DiagnosticError>,
        request: &Request,
    ) {
        if matches!(request, Request::SetTelemetryCollection { .. }) {
            self.apply_telemetry_action(epoch, result, request);
            return;
        }
        if matches!(request, Request::AuthenticateBios { .. }) {
            match result {
                Ok(Response::Ok) => {
                    self.bios_auth_state = BiosAuthState::Success;
                    self.bios_auth_error = None;
                }
                Ok(Response::Error {
                    code: Some(Code::BiosEditRejected),
                    ..
                }) => {
                    self.bios_auth_state = BiosAuthState::Rejected;
                    self.bios_auth_error = Some("BIOS authentication was not accepted.".into());
                    self.bios_password = Default::default();
                    self.bios_auth_focus_pending = true;
                }
                _ => {
                    self.bios_auth_state = BiosAuthState::Unconfirmed;
                    self.bios_auth_error = Some(
                        "Authentication was not confirmed. Check BIOS status before trying again."
                            .into(),
                    );
                }
            }
            self.replies.finish_action(epoch, None);
            return;
        }
        let mutating = client::is_mutation(request);
        let mut severity = notifications::Severity::Success;
        let mut detail = None;
        let mut not_attempted = false;
        let error = match result {
            Ok(Response::Mutation(mut outcome)) if mutating => {
                let failed = mutation_feedback(&outcome).1 == notifications::Severity::Error
                    || !mutation_confirmed(&outcome, request);
                let error = failed.then(|| {
                    DiagnosticError::new(
                        outcome.code.unwrap_or(Code::OutcomeUnknown),
                        outcome.message.clone(),
                    )
                });
                if failed && outcome.code.is_none() {
                    outcome.code = Some(Code::OutcomeUnknown);
                }
                self.mutation = Some(outcome);
                error
            }
            Ok(Response::Error { message, code }) => {
                let code = code.unwrap_or(Code::Internal);
                if mutating {
                    let outcome = bios_controls::rejected_outcome(code, message.clone());
                    not_attempted =
                        outcome.firmware == winbattery_core::ipc::MutationStep::NotAttempted;
                    self.mutation = Some(outcome);
                }
                Some(DiagnosticError::new(code, message))
            }
            Err(error) => {
                if mutating {
                    let mut outcome = bios_controls::unknown_outcome(error.message.clone());
                    outcome.code = Some(error.code);
                    self.mutation = Some(outcome);
                }
                Some(error)
            }
            Ok(Response::Exported { path }) if matches!(request, Request::ExportDiagnostics) => {
                detail = Some(format!("Diagnostics exported to {path}"));
                severity = notifications::Severity::Info;
                None
            }
            Ok(_) => Some(DiagnosticError::new(
                if mutating {
                    Code::MissingMutation
                } else {
                    Code::InvalidResponse
                },
                "Outcome unknown: the service returned no expected result. Wait for the status update before deciding what to do; do not retry automatically.",
            )),
        };
        if mutating
            && error
                .as_ref()
                .is_some_and(|error| error.code == Code::MissingMutation)
        {
            let mut outcome =
                bios_controls::unknown_outcome(error.as_ref().unwrap().message.clone());
            outcome.code = Some(Code::MissingMutation);
            self.mutation = Some(outcome);
        }
        let code = error.as_ref().map(|error| error.code);
        let stop = match request {
            Request::SetBand { stop } if !code.is_some_and(notifications::uncertain) => Some(*stop),
            _ => None,
        };
        if let Some(error) = &error {
            if not_attempted && error.code == Code::WriteUncertain {
                detail = Some("This request was not attempted. A prior firmware change remains unconfirmed; check the updated status before recovery.".into());
            } else if notifications::uncertain(error.code) {
                detail = Some("Outcome unknown. Wait for the status update before retrying; the change may already have applied.".into());
            }
        }
        self.notifications.push(
            "Action Status".into(),
            notifications::process_message(code, stop),
            detail,
            if error.is_some() {
                notifications::Severity::Error
            } else {
                severity
            },
            Some(if error.is_some() {
                notifications::NoticeAction::CopyError
            } else {
                notifications::NoticeAction::Acknowledge
            }),
            Instant::now(),
        );
        crate::log::detailed_with_op(
            if error.is_some() {
                Level::Error
            } else {
                Level::Info
            },
            "app.action_result",
            error
                .as_ref()
                .map(|error| error.message.clone())
                .unwrap_or_else(|| "action succeeded".to_string()),
            winbattery_core::devlog::LogContext {
                code: error.as_ref().map(|error| format!("{:?}", error.code)),
                op: Some(format!("epoch-{epoch}")),
                dur_ms: None,
                outcome: Some(if error.is_some() { "error" } else { "ok" }.to_string()),
                fields: serde_json::json!({
                "request": client::request_name(request),
                "mutation": mutating,
                "uncertain": code.is_some_and(notifications::uncertain),
                "completed": self.mutation.as_ref().map(|outcome| outcome.completed),
                "persistence": self.mutation.as_ref().map(|outcome| format!("{:?}", outcome.persistence)),
                "firmware": self.mutation.as_ref().map(|outcome| format!("{:?}", outcome.firmware)),
                "read_back": self.mutation.as_ref().map(|outcome| format!("{:?}", outcome.read_back)),
                "mutation_code": self.mutation.as_ref().and_then(|outcome| outcome.code).map(|code| format!("{code:?}")),
                }),
            },
        );
        self.replies
            .finish_action(epoch, error.map(|error| error.to_string()));
    }

    fn dispatch(&mut self, request: Request, cx: &mut Context<Self>, then_refresh: bool) {
        if self.unsupported.blocked() || !self.loading.ready {
            return;
        }
        if self.busy {
            crate::log::debug(
                "app.action_refused_busy",
                format!(
                    "request {} refused while another request is busy",
                    client::request_name(&request)
                ),
            );
            return;
        }
        let mutating = client::is_mutation(&request);
        if mutating
            && !self
                .status
                .as_ref()
                .is_some_and(|status| client::require_protocol(status.protocol_version).is_ok())
        {
            crate::log::warn(
                "app.action_refused_no_status",
                format!(
                    "mutation {} refused: no compatible service status",
                    client::request_name(&request)
                ),
            );
            self.replies.action_error = Some(format!(
                "{}: No compatible service status. Controls stay disabled until a compatible status arrives.",
                Code::MissingStatus
            ));
            self.notifications.push(
                "Action Status".into(),
                notifications::process_message(Some(Code::MissingStatus), None),
                Some(
                    "No compatible service status. Controls stay disabled until a compatible status arrives."
                        .into(),
                ),
                notifications::Severity::Warning,
                Some(notifications::NoticeAction::CopyError),
                Instant::now(),
            );
            cx.notify();
            return;
        }
        let epoch = self.replies.begin();
        crate::log::debug(
            "app.action_dispatched",
            format!("request {} dispatched", client::request_name(&request)),
        );
        self.busy = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let (result, request) = cx
                .background_executor()
                .spawn(async move { (client::request(&request), request) })
                .await;

            let refresh_after = this
                .update(cx, |this, cx| {
                    if !this.replies.accepts(epoch) {
                        return false;
                    }
                    this.apply_action(epoch, result, &request);
                    this.busy = false;
                    if this.bios_auth_state == BiosAuthState::Success {
                        this.schedule_bios_auth_close(cx);
                    }
                    cx.notify();
                    then_refresh && Self::refresh_after_action(&request, this.bios_auth_state)
                })
                .unwrap_or(false);

            if refresh_after {
                let _ = this.update(cx, |this, cx| this.refresh(cx));
            }
        })
        .detach();
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if !self.loading.ready {
            return;
        }
        let epoch = self.replies.begin();
        self.busy = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async {
                    let response = client::request(&Request::GetStatus);
                    let started = (!client::private_capture())
                        .then(bootstrap::service_started_at)
                        .flatten();
                    (response, started)
                })
                .await;

            let _ = this.update(cx, |this, cx| {
                if !this.replies.accepts(epoch) {
                    crate::log::debug(
                        "app.reply_stale",
                        format!("refresh reply epoch {epoch} rejected as stale"),
                    );
                    return;
                }
                this.service_started_at = result.1;
                this.apply_status(result.0);
                this.busy = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn refresh_after_action(request: &Request, state: BiosAuthState) -> bool {
        !matches!(request, Request::AuthenticateBios { .. }) || state == BiosAuthState::Success
    }

    fn send(&mut self, request: Request, cx: &mut Context<Self>) {
        self.dispatch(request, cx, true);
    }

    fn schedule_bios_auth_close(&mut self, cx: &mut Context<Self>) {
        let opened = self.bios_auth_epoch;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            this.update(cx, |this, cx| {
                if this.bios_auth_epoch == opened && this.bios_auth_state == BiosAuthState::Success
                {
                    this.close_bios_auth(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn set_band(&mut self, stop: u8, cx: &mut Context<Self>) {
        if winbattery_core::band::ChargeBand::new(stop, 5).is_err()
            || self.startup != Startup::Ready
            || !band_change_allowed(self.status.as_ref(), self.busy, winbattery_core::now_ms())
        {
            return;
        }
        self.send(Request::SetBand { stop }, cx);
    }

    fn request_stop(&mut self, stop: u8, cx: &mut Context<Self>) {
        if self.startup != Startup::Ready
            || !band_change_allowed(self.status.as_ref(), self.busy, winbattery_core::now_ms())
        {
            return;
        }
        let status = self.status.as_ref();
        let percent = status
            .and_then(|status| status.state.as_ref())
            .filter(|state| state.percent_known)
            .map(|state| state.percent);
        let current = status.map(|status| status.band_stop);
        match percent {
            Some(percent) if percent > stop && current != Some(stop) => {
                self.limit_confirmation(stop);
                cx.notify();
            }
            _ => {
                self.sync_popup(notifications::Topic::Decision, None, None);
                self.set_band(stop, cx);
            }
        }
    }

    fn limit_confirmation(&mut self, stop: u8) {
        self.sync_popup(notifications::Topic::Decision, Some(format!("Set the limit to {stop}%? The pack rests at its current level until it drains below {}% on battery.", stop.saturating_sub(5))), Some(notifications::NoticeAction::SetLimit(stop)));
    }

    fn restore_confirmation(&mut self) {
        self.sync_popup(
            notifications::Topic::Decision,
            Some("Return charge control to HP firmware? The service must save Battery Limit as disabled first. If the firmware step fails after that, the limit stays off.".into()),
            Some(notifications::NoticeAction::Restore),
        );
    }

    fn retry_firmware(&mut self, cx: &mut Context<Self>) {
        if self.startup == Startup::Ready
            && !self.busy
            && self
                .status
                .as_ref()
                .is_some_and(bios_controls::retry_available)
        {
            self.send(
                Request::ResolveConflict {
                    resolution: ConflictResolution::Retry,
                },
                cx,
            );
        }
    }

    fn resolve(&mut self, resolution: ConflictResolution, cx: &mut Context<Self>) {
        if self.startup == Startup::Ready
            && !self.busy
            && self
                .status
                .as_ref()
                .is_some_and(bios_controls::conflict_actionable)
        {
            self.send(Request::ResolveConflict { resolution }, cx);
        }
    }

    fn restore(&mut self, cx: &mut Context<Self>) {
        if self.busy
            || self.startup != Startup::Ready
            || bios_controls::restore_block(self.status.as_ref()).is_some()
        {
            return;
        }
        self.send(Request::RestoreAuto, cx);
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        self.dispatch(Request::ExportDiagnostics, cx, false);
    }

    fn preference_notice(&mut self, error: Option<String>) {
        self.sync_popup(
            notifications::Topic::Preferences,
            error,
            Some(notifications::NoticeAction::Acknowledge),
        );
    }

    fn set_exit_behavior(&mut self, behavior: ExitBehavior, cx: &mut Context<Self>) {
        self.preferences.exit_behavior = behavior;
        let saved = prefs::save(&self.preferences);
        self.preference_notice((!saved).then(|| {
            "App preferences could not be saved. This change applies only until the app closes."
                .to_string()
        }));
        crate::log::detailed(
            if saved { Level::Info } else { Level::Warn },
            "app.exit_behavior",
            "title-bar close behaviour updated",
            None,
            None,
            Some(if saved { "saved" } else { "not_saved" }),
            serde_json::json!({"behavior": format!("{behavior:?}"), "saved": saved}),
        );
        tray::set_keep_running(behavior == ExitBehavior::Tray);
        cx.notify();
    }

    fn set_ui_scale(&mut self, scale: UiScale, window: &Window, cx: &mut Context<Self>) {
        let applied = native_hwnd(window)
            .ok_or_else(|| "Window handle unavailable".to_string())
            .and_then(|hwnd| {
                window_controls::request_scale(hwnd, scale).map_err(|error| error.to_string())
            });
        if let Err(error) = applied {
            self.preference_notice(Some(format!(
                "Interface scale could not be applied: {error}"
            )));
            crate::log::warn("app.ui_scale_failed", "interface scale request failed");
            cx.notify();
            return;
        }
        self.preferences.ui_scale = scale;
        let saved = prefs::save(&self.preferences);
        self.preference_notice((!saved).then(|| {
            "App preferences could not be saved. This change applies only until the app closes."
                .to_string()
        }));
        self.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
        crate::log::detailed(
            Level::Info,
            "app.ui_scale",
            "interface scale selected",
            None,
            None,
            Some(if saved { "saved" } else { "not_saved" }),
            serde_json::json!({"percent":scale.percent(),"saved":saved}),
        );
        cx.notify();
    }

    fn ensure_service(&mut self, cx: &mut Context<Self>) {
        let Some(attempt) = self.loading.begin(Instant::now()) else {
            return;
        };
        let epoch = self.replies.begin();
        self.startup = Startup::Starting;
        self.busy = true;
        self.status = None;
        self.error = None;
        self.unsupported.sync(None, winbattery_core::now_ms());
        let (sender, receiver) = std::sync::mpsc::channel();
        self.startup_events = Some(receiver);
        crate::log::detailed(
            Level::Info,
            "app.startup_attempt",
            "startup attempt began",
            None,
            None,
            Some("starting"),
            serde_json::json!({"attempt":attempt}),
        );
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (outcome, snapshot) = cx
                .background_executor()
                .spawn(async move {
                    let progress = |stage| {
                        let _ = sender.send(stage);
                    };
                    let outcome = if client::private_capture() {
                        progress(startup_loading::Stage::Starting);
                        match client::request_ping_probe() {
                            Ok(Response::Pong) => {
                                progress(startup_loading::Stage::ReadingStatus);
                                Startup::Ready
                            }
                            Err(error) => Startup::Failed(error),
                            _ => Startup::Failed(DiagnosticError::new(
                                Code::InvalidResponse,
                                "The service returned no Pong.",
                            )),
                        }
                    } else {
                        bootstrap::ensure_service(progress)
                    };
                    let snapshot = (outcome == Startup::Ready).then(|| {
                        startup_loading::first_status(client::request(&Request::GetStatus))
                    });
                    (outcome, snapshot)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.loading.accepts(attempt) || !this.replies.accepts(epoch) {
                    return;
                }
                this.drain_startup_events();
                this.startup_events = None;
                let failure = match snapshot {
                    Some(Ok(status)) => {
                        this.apply_status(Ok(Response::Status(Box::new(status))));
                        None
                    }
                    Some(Err(error)) => Some(error),
                    None => match &outcome {
                        Startup::Failed(error)
                        | Startup::Stopped(error)
                        | Startup::Unresponsive(error) => Some(error.clone()),
                        _ => Some(DiagnosticError::new(
                            Code::MissingStatus,
                            "The first service status is unavailable.",
                        )),
                    },
                };
                this.loading
                    .finish(attempt, failure.clone(), Instant::now());
                this.startup = if let Some(error) = &failure {
                    if outcome == Startup::Ready {
                        Startup::Failed(error.clone())
                    } else {
                        outcome
                    }
                } else {
                    Startup::Ready
                };
                this.error = failure.clone();
                this.busy = false;
                crate::log::detailed(
                    if failure.is_some() {
                        Level::Error
                    } else {
                        Level::Info
                    },
                    "app.bootstrap_outcome",
                    "startup attempt completed",
                    failure.as_ref().map(|error| format!("{:?}", error.code)),
                    Some(this.loading.elapsed(Instant::now()).as_millis() as u64),
                    Some(if failure.is_some() { "failed" } else { "ready" }),
                    serde_json::json!({
                        "attempt": attempt,
                        "percent": this.loading.percent(),
                        "ready": this.loading.ready,
                    }),
                );
                this.focus_seeded = false;
                cx.notify();
            });
        })
        .detach();
    }

    fn drain_startup_events(&mut self) {
        if let Some(receiver) = &self.startup_events {
            for stage in receiver.try_iter() {
                self.loading.advance_current(stage);
            }
        }
    }

    fn start_polling(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let epoch = match this.update(cx, |this, _| {
                    (!this.busy && this.loading.ready).then(|| this.replies.begin())
                }) {
                    Ok(Some(epoch)) => epoch,
                    Ok(None) => continue,
                    Err(_) => break,
                };
                let result = cx
                    .background_executor()
                    .spawn(async {
                        let response = client::request(&Request::GetStatus);
                        let started = (!client::private_capture())
                            .then(bootstrap::service_started_at)
                            .flatten();
                        (response, started)
                    })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        if this.replies.accepts(epoch) {
                            this.service_started_at = result.1;
                            this.apply_status(result.0);
                            cx.notify();
                        } else {
                            crate::log::debug(
                                "app.reply_stale",
                                format!("poll reply epoch {epoch} rejected as stale"),
                            );
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn sidebar(&self, m: &Metrics, p: Palette, cx: &mut Context<Self>) -> Div {
        let uptime = self
            .service_started_at
            .and_then(|started| started.elapsed().ok());
        let service_live = self.status.is_some() && self.startup == Startup::Ready;
        let running = uptime.map(format_uptime).unwrap_or_else(|| "—".to_string());
        let service_label = if service_live {
            "Running since"
        } else {
            "Service offline"
        };
        let logo = div()
            .w(px(42.0))
            .h(px(42.0))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(12.0))
            .bg(rgba(p.accent))
            .child(icon("icons/battery-charging-02.svg", 24.0));
        let brand = if m.rail {
            div()
                .w_full()
                .h(px(62.0))
                .flex()
                .items_center()
                .justify_center()
                .child(logo)
        } else {
            div()
                .flex()
                .items_center()
                .px(px(10.0))
                .py(px(10.0))
                .child(logo)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .pl(px(12.0))
                        .child(txt("WinBattery", 18, p.text).font_weight(FontWeight::MEDIUM))
                        .child(body_text("A Home of battery tweaks", 12, p.muted)),
                )
        };
        let status_dot = div()
            .w(px(10.0))
            .h(px(10.0))
            .rounded_full()
            .bg(rgba(if service_live {
                tokens::ACCENT_PRIMARY
            } else {
                p.muted
            }))
            .when(service_live, |dot| {
                dot.shadow(vec![gpui::BoxShadow {
                    color: rgba((tokens::ACCENT_PRIMARY & 0xFFFFFF00) | 0x40).into(),
                    offset: gpui::point(px(0.0), px(0.0)),
                    blur_radius: px(20.0),
                    spread_radius: px(2.0),
                }])
            });
        let footer = if m.rail {
            div()
                .w_full()
                .h(px(38.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.0))
                .border_1()
                .border_color(rgba(p.border))
                .bg(rgba(p.surface_hover))
                .child(status_dot)
        } else {
            div()
                .flex()
                .items_center()
                .gap_3()
                .px(px(12.0))
                .py(px(13.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(rgba(p.border))
                .bg(rgba(p.surface_hover))
                .child(status_dot)
                .child(txt(service_label, 13, p.text))
                .when(service_live, |this| {
                    this.child(mono_text(running, 13, p.muted))
                })
        };
        div()
            .w(px(m.sidebar))
            .flex_shrink_0()
            .h_full()
            .p(px(10.0))
            .flex()
            .child(
                div()
                    .w_full()
                    .h_full()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .p(px(10.0))
                    .bg(rgba(p.surface))
                    .border_1()
                    .border_color(rgba(p.border))
                    .rounded(px(18.0))
                    .child(brand)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .pt(px(if m.rail { tokens::SPACING_17 } else { 15.0 }))
                            .flex_1()
                            .child(asset_nav_item(
                                "Home",
                                "icons/home-03.svg",
                                Page::Home,
                                self.page == Page::Home,
                                m.rail,
                                p,
                                cx,
                            ))
                            .child(asset_nav_item(
                                "Settings",
                                "icons/settings-01.svg",
                                Page::Settings,
                                self.page == Page::Settings,
                                m.rail,
                                p,
                                cx,
                            )),
                    )
                    .child(footer),
            )
    }

    fn titlebar(&self, p: Palette, m: &Metrics) -> Div {
        div()
            .flex_shrink_0()
            .w_full()
            .h(px(m.caption_height))
            .flex()
            .items_center()
            .px(px(m.caption_pad))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(m.caption_gap))
                    .child(caption_button(
                        "icons/window-minimize.svg",
                        WindowControlArea::Min,
                        p,
                        m,
                    ))
                    .child(caption_button(
                        "icons/window-maximize.svg",
                        WindowControlArea::Max,
                        p,
                        m,
                    ))
                    .child(caption_button(
                        "icons/window-close.svg",
                        WindowControlArea::Close,
                        p,
                        m,
                    )),
            )
    }

    fn home(
        &mut self,
        m: &Metrics,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let Some(status) = self
            .status
            .as_ref()
            .filter(|_| self.startup == Startup::Ready)
        else {
            return div()
                .flex()
                .flex_col()
                .gap(px(m.gap))
                .w_full()
                .child(page_title("Home", "Battery charge control", p))
                .child(self.offline(p, cx));
        };

        let mut metrics = Metrics::new(m.sidebar + m.content + m.gutter * 2.0, m.height);
        let content = div().flex().flex_col().gap(px(m.gap)).w_full();
        let m = &mut metrics;
        let footer_height = measured_height(
            card_footer("Charging Speed", p, m),
            m.lower_card_width() - (m.card_pad() + 1.0) * 2.0,
            window,
            cx,
        );
        m.rate_chart =
            (m.card_height - (m.card_pad() + 1.0) * 2.0 - m.body_gap() - footer_height).max(1.0);
        m.graph_chart = (m.rate_chart - m.footer_meta() as f32 * 1.2 - m.lerp(6.0, 10.4)).max(1.0);
        let entrance = self.loading.entrance(Instant::now());
        let visual = self.home_values.sample(status, entrance);
        let health = health_card(status, &visual, p, m, window, cx);
        let stats = stats_card(status, &visual, self.busy, p, m, cx);
        let rate = charging_rate_card(status, &visual, self.rate_hover, p, m, cx);
        let graph = battery_graph_card(status, &visual, self.graph_hover, p, m, cx);
        let runtime = app_usage_card(status, &visual, p, m, cx);
        if m.stacked {
            return content.children([stats, health, runtime, rate, graph].into_iter().map(
                |card| {
                    div()
                        .w_full()
                        .h(px(m.card_height))
                        .flex_shrink_0()
                        .child(card)
                },
            ));
        }
        content
            .child(
                div()
                    .flex()
                    .gap(px(m.gap))
                    .w_full()
                    .flex_shrink_0()
                    .h(px(m.card_height))
                    .child(
                        div()
                            .w(px(m.health_width))
                            .flex_shrink_0()
                            .h_full()
                            .child(health),
                    )
                    .child(div().flex_1().min_w_0().h_full().child(stats)),
            )
            .child(
                div()
                    .flex()
                    .gap(px(m.gap))
                    .w_full()
                    .flex_shrink_0()
                    .h(px(m.card_height))
                    .child(
                        div()
                            .w(px(m.app_usage_width()))
                            .flex_shrink_0()
                            .h_full()
                            .child(runtime),
                    )
                    .child(div().flex_1().min_w_0().h_full().child(rate))
                    .child(div().flex_1().min_w_0().h_full().child(graph)),
            )
    }

    fn offline(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let (title, body, retry) = match &self.startup {
            Startup::Starting => (
                "Starting the service",
                "Installing and starting WinBattery. The window reports only what the service answers."
                    .to_string(),
                false,
            ),
            Startup::Stopped(reason) => ("Service not running", reason.to_string(), true),
            Startup::Failed(reason) => ("Service setup needs attention", reason.to_string(), true),
            Startup::Unresponsive(reason) => ("Service not responding", reason.to_string(), true),
            Startup::Ready if self.error.as_ref().is_some_and(|error| !notifications::service_unresponsive(error.code)) => (
                "Service response needs attention",
                "A compatible, verified status snapshot is unavailable.".into(),
                true,
            ),
            Startup::Ready => (
                "Service not responding",
                "The service is installed but did not answer in time.".to_string(),
                true,
            ),
        };

        card(p).child(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(txt(title, 18, p.text).font_weight(FontWeight::SEMIBOLD))
                .child(txt(body, 12, p.muted))
                .when_some(
                    self.error
                        .clone()
                        .filter(|_| self.startup != Startup::Starting),
                    |this, error| this.child(txt(error.to_string(), 11, p.danger)),
                )
                .when(retry, |this| {
                    this.child(div().flex().child(primary_button(
                        "Retry",
                        p,
                        cx,
                        self.busy,
                        |this, cx| {
                            this.ensure_service(cx);
                        },
                    )))
                }),
        )
    }
}

impl Render for WinBattery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = match std::env::var("BG_APPEARANCE").as_deref() {
            Ok("dark") => true,
            Ok("light") => false,
            _ => matches!(
                window.appearance(),
                WindowAppearance::Dark | WindowAppearance::VibrantDark
            ),
        };
        let mut p = palette(dark);
        p.focus_ring = self.keyboard_focus.then_some(p.text);
        let page = self.page;
        if page != Page::Settings
            || self.settings_tab != SettingsTab::Charging
            || !self.can_authenticate_bios()
        {
            self.bios_password = Default::default();
        }

        let scale = window.scale_factor();
        let (root_w, root_h) = match client_size(window) {
            Some((w, h)) => (w / scale, h / scale),
            None => {
                let viewport = window.viewport_size();
                (f32::from(viewport.width), f32::from(viewport.height))
            }
        };
        let m = Metrics::new(root_w, root_h);
        if !self.focus_seeded {
            self.focus_seeded = true;
            let focus = self.focus.clone();
            cx.defer_in(window, move |_this, window, _cx| window.focus(&focus));
        }
        if self.bios_auth_focus_pending {
            self.bios_auth_focus_pending = false;
            let focus = self.bios_input_focus.clone();
            cx.defer_in(window, move |_this, window, _cx| window.focus(&focus));
        }
        TAB_STOP.store(0, Ordering::Relaxed);
        if self.unsupported.blocked() {
            self.loading.end_handoff();
            self.loading.release_snapshot(window);
            let now = Instant::now();
            if self.unsupported.shown(now) {
                let focus = self.focus.clone();
                cx.defer_in(window, move |_this, window, _cx| window.focus(&focus));
                crate::log::info(
                    "app.unsupported_overlay",
                    "unsupported device; closing app in 5 seconds",
                );
            }
            return unsupported_device::overlay(
                root_w,
                root_h,
                p,
                self.unsupported.seconds(now),
                &self.focus,
                window,
                cx,
            );
        }
        startup_loading::tick(self, dark, window, cx);
        if self.loading.show_loading() {
            return startup_loading::view(root_w, root_h, p, self, window, cx)
                .bg(rgba(home_palette(p).bg));
        }
        let home_overflow = page == Page::Home && m.stacked;
        let palette = home_palette(p);

        let home = div()
            .w(px(root_w))
            .h(px(root_h))
            .relative()
            .flex()
            .child({
                let entity = cx.entity();
                gpui::canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        hide_focus_on_pointer::<gpui::MouseDownEvent>(window, entity.clone());
                        hide_focus_on_pointer::<gpui::MouseMoveEvent>(window, entity.clone());
                        hide_focus_on_pointer::<gpui::ScrollWheelEvent>(window, entity);
                    },
                )
                .absolute()
            })
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, _: &gpui::KeyDownEvent, _, cx| {
                if !this.keyboard_focus {
                    this.keyboard_focus = true;
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "tab" => {
                        let previous = window.focused(cx);
                        let entering = !this.notification_focus.contains_focused(window, cx);
                        if event.keystroke.modifiers.shift {
                            window.focus_prev();
                        } else {
                            window.focus_next();
                        }
                        if entering && this.notification_focus.contains_focused(window, cx) {
                            this.notification_return_focus = previous;
                        }
                    }
                    "f8" if !this.notifications.items().is_empty() => {
                        if !this.notification_focus.contains_focused(window, cx) {
                            this.notification_return_focus = window.focused(cx);
                        }
                        window.focus(&this.notification_focus);
                        window.focus_next();
                    }
                    "escape" if this.notification_focus.contains_focused(window, cx) => {
                        if let Some(id) = this.notifications.items().last().map(|notice| notice.id)
                        {
                            this.dismiss_notification(id, window, cx);
                        }
                    }
                    _ => {}
                }
            }))
            .bg(rgba(palette.bg))
            .line_height(gpui::relative(1.2))
            .text_color(rgba(p.text))
            .font_family(tokens::FONT_TEXT)
            .child(self.sidebar(&m, palette, cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(self.titlebar(palette, &m))
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.0))
                            .relative()
                            .child(
                                div()
                                    .id("main-scroll")
                                    .w_full()
                                    .h_full()
                                    .when(page == Page::Settings || home_overflow, |this| {
                                        this.track_scroll(&self.scroll).overflow_y_scroll()
                                    })
                                    .flex()
                                    .flex_col()
                                    .items_start()
                                    .py(px(m.gutter))
                                    .child(
                                        div()
                                            .flex_shrink_0()
                                            .w(px(m.content))
                                            .mx(px(m.gutter))
                                            .child(match page {
                                                Page::Home => self
                                                    .home(&m, palette, window, cx)
                                                    .into_any_element(),
                                                Page::Settings => self
                                                    .settings(&m, palette, window, cx)
                                                    .into_any_element(),
                                            }),
                                    ),
                            )
                            .when(page == Page::Settings || home_overflow, |this| {
                                this.children(scroll_thumb(&self.scroll, palette))
                            }),
                    ),
            )
            .child(self.notification_overlay(root_w, root_h, palette, window, cx))
            .child(self.bios_auth_overlay(palette, cx));
        startup_loading::handoff(self, home, root_w, root_h, p, window, cx)
    }
}

static TAB_STOP: AtomicIsize = AtomicIsize::new(0);

fn next_tab() -> isize {
    TAB_STOP.fetch_add(1, Ordering::Relaxed)
}

type Action = Rc<dyn Fn(&mut WinBattery, &mut Context<WinBattery>)>;

fn hide_focus_on_pointer<E: gpui::MouseEvent>(
    window: &mut Window,
    entity: gpui::Entity<WinBattery>,
) {
    window.on_mouse_event(move |_: &E, phase, _, cx| {
        if phase == gpui::DispatchPhase::Capture && entity.read(cx).keyboard_focus {
            entity.update(cx, |this, cx| {
                this.keyboard_focus = false;
                cx.notify();
            });
        }
    });
}

fn focus_ring(button: Stateful<Div>, p: Palette) -> Stateful<Div> {
    button.when_some(p.focus_ring, |button, color| {
        button.focus(move |style| style.border_color(rgba(color)))
    })
}

fn activate(button: Stateful<Div>, cx: &mut Context<WinBattery>, action: Action) -> Stateful<Div> {
    activate_in_window(button, cx, move |app, _, cx| action(app, cx))
}

fn activate_in_window(
    button: Stateful<Div>,
    cx: &mut Context<WinBattery>,
    action: impl Fn(&mut WinBattery, &mut Window, &mut Context<WinBattery>) + 'static,
) -> Stateful<Div> {
    button.on_click(cx.listener(move |this, _, window, cx| action(this, window, cx)))
}

struct Metrics {
    stacked: bool,
    height: f32,
    sidebar: f32,
    rail: bool,
    gutter: f32,
    content: f32,
    gap: f32,
    health_width: f32,
    card_height: f32,
    rate_chart: f32,
    graph_chart: f32,
    chart_plot_left: f32,
    axis_width: f32,
    caption_height: f32,
    caption_button: f32,
    caption_glyph: f32,
    caption_pad: f32,
    caption_gap: f32,
    caption_radius: f32,
}

impl Metrics {
    fn new(width: f32, height: f32) -> Self {
        let width = width.max(1.0);
        let height = height.max(1.0);

        let stacked = width < 980.0;
        if stacked {
            let mut metrics = Self::new(980.0, 560.0);
            metrics.stacked = true;
            metrics.height = height;
            metrics.content = (width - metrics.sidebar - metrics.gutter * 2.0).max(1.0);
            metrics.health_width = metrics.content;
            metrics.card_height = 267.0;
            return metrics;
        }
        Self::grid(width, height)
    }

    fn grid(width: f32, height: f32) -> Self {
        let expanded_sidebar = 320.0;
        let rail = width - expanded_sidebar - 20.0 < 874.0;
        let sidebar = if rail { 86.0 } else { expanded_sidebar };
        let gutter = 10.0;
        let content = (width - sidebar - gutter * 2.0).max(1.0);
        let span = ((content - 874.0) / (1580.0 - 874.0)).clamp(0.0, 1.0);
        let gap = 6.0 + 6.0 * span;
        let health_width = 177.35 + (380.0 - 177.35) * span;

        let density =
            (((height - gutter * 2.0 - gap) / 2.0 - 220.0) / (394.4 - 220.0)).clamp(0.0, 1.0);
        let caption_button = 30.0 + 8.0 * density;
        let caption_glyph = 14.0 + 4.0 * density;
        let caption_pad = 8.0 + 4.0 * density;
        let caption_gap = 6.0 + 4.0 * density;
        let caption_radius = 6.0 + 2.0 * density;
        let titlebar = caption_button + caption_pad * 2.0;

        let card_height = ((height - titlebar - gutter * 2.0 - gap) / 2.0)
            .min(267.0 + (394.4 - 267.0) * span)
            .max(1.0);
        let card_pad = Self::lerp_for(card_height, 14.0, 20.0);
        let body_gap = Self::lerp_for(card_height, 8.0, 17.0);
        let footer_title = Self::type_for(card_height, 14, 16);
        let footer_meta = Self::type_for(card_height, 10, 12);
        let footer_h = footer_title as f32 * 1.2;
        let chart_h = (card_height - (card_pad + 1.0) * 2.0 - body_gap - footer_h).max(1.0);
        let day_label_h = footer_meta as f32 * 1.2 + Self::lerp_for(card_height, 6.0, 10.4);
        Self {
            stacked: false,
            height,
            sidebar,
            rail,
            gutter,
            content,
            gap,
            health_width,
            card_height,
            rate_chart: chart_h,
            graph_chart: (chart_h - day_label_h).max(1.0),
            chart_plot_left: Self::lerp_for(card_height, 26.0, 28.0),
            axis_width: Self::lerp_for(card_height, 22.0, 23.0),
            caption_height: titlebar,
            caption_button,
            caption_glyph,
            caption_pad,
            caption_gap,
            caption_radius,
        }
    }

    fn lerp(&self, compact: f32, full: f32) -> f32 {
        Self::lerp_for(self.card_height, compact, full)
    }

    fn type_lerp(&self, compact: u32, full: u32) -> u32 {
        Self::type_for(self.card_height, compact, full)
    }

    fn lerp_for(height: f32, compact: f32, full: f32) -> f32 {
        let t = ((height - 220.0) / (394.4 - 220.0)).clamp(0.0, 1.0);
        compact + (full - compact) * t
    }

    fn type_for(height: f32, compact: u32, full: u32) -> u32 {
        let t = ((height - 220.0) / (394.4 - 220.0)).clamp(0.0, 1.0);
        (compact as f32 + (full as f32 - compact as f32) * t).round() as u32
    }

    fn card_pad(&self) -> f32 {
        self.lerp(14.0, 20.0)
    }

    fn card_radius(&self) -> f32 {
        self.lerp(12.0, 18.0)
    }

    fn body_gap(&self) -> f32 {
        self.lerp(8.0, 17.0)
    }

    fn footer_gap(&self) -> f32 {
        self.lerp(4.0, 7.0)
    }

    fn footer_title(&self) -> u32 {
        self.type_lerp(14, 16)
    }

    fn footer_meta(&self) -> u32 {
        self.type_lerp(10, 12)
    }

    fn display_size(&self) -> u32 {
        self.type_lerp(30, 38)
    }

    fn label_size(&self) -> u32 {
        self.type_lerp(11, 13)
    }

    fn meta_size(&self) -> u32 {
        self.type_lerp(10, 12)
    }

    fn chart_label_size(&self) -> u32 {
        self.type_lerp(9, 12)
    }

    fn pill_pad_x(&self) -> f32 {
        self.lerp(10.0, 18.0)
    }

    fn pill_pad_y(&self) -> f32 {
        self.lerp(5.0, 10.0)
    }

    fn pill_text(&self) -> u32 {
        self.type_lerp(10, 12)
    }

    fn preset_pad_x(&self) -> f32 {
        self.lerp(12.0, 18.0)
    }

    fn preset_pad_y(&self) -> f32 {
        self.lerp(6.0, 10.0)
    }

    fn preset_text(&self) -> u32 {
        self.type_lerp(10, 12)
    }

    fn bar_width(&self) -> f32 {
        self.lerp(12.0, 22.0)
    }

    fn hover_pill_width(&self, label: &str) -> f32 {
        label.chars().count() as f32 * self.pill_text() as f32 * 0.66
            + self.pill_pad_x() * 2.0
            + 2.0
    }

    fn lower_card_width(&self) -> f32 {
        if self.stacked {
            self.content
        } else {
            (self.content - self.gap * 2.0) * (530.0 / 1556.0)
        }
    }

    fn app_usage_width(&self) -> f32 {
        if self.stacked {
            self.content
        } else {
            (self.content - self.gap * 2.0) * (496.0 / 1556.0)
        }
    }
}

fn measured_height(
    element: Div,
    width: f32,
    window: &mut Window,
    cx: &mut Context<WinBattery>,
) -> f32 {
    let mut element = div()
        .w(px(width))
        .font_family(tokens::FONT_TEXT)
        .line_height(gpui::relative(1.2))
        .child(element)
        .into_any_element();
    f32::from(
        element
            .layout_as_root(
                size(
                    gpui::AvailableSpace::Definite(px(width)),
                    gpui::AvailableSpace::MaxContent,
                ),
                window,
                cx,
            )
            .height,
    )
}

fn format_uptime(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 3600 {
        format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60)
    } else {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    }
}

fn mono_text(value: impl Into<SharedString>, size: u32, color: u32) -> Div {
    txt(value, size, color)
        .font_family(tokens::FONT_NUMBER)
        .whitespace_nowrap()
        .line_height(px(size as f32 * 1.2))
}

fn icon(path: &'static str, size: f32) -> gpui::Img {
    img(path).w(px(size)).h(px(size)).flex_shrink_0()
}

fn caption_button(
    path: &'static str,
    area: WindowControlArea,
    p: Palette,
    m: &Metrics,
) -> Stateful<Div> {
    div()
        .id(ElementId::Name(path.into()))
        .flex_shrink_0()
        .w(px(m.caption_button))
        .h(px(m.caption_button))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(m.caption_radius))
        .window_control_area(area)
        .hover(move |s| s.bg(rgba(p.surface_hover)))
        .active(move |s| s.bg(rgba(p.border)))
        .on_click(move |_, window, _cx| caption_command(window, area))
        .child(
            gpui::svg()
                .path(path)
                .w(px(m.caption_glyph))
                .h(px(m.caption_glyph))
                .flex_shrink_0()
                .text_color(rgba(tokens::TEXT_SECONDARY_ACCESSIBLE)),
        )
}

fn caption_command(window: &mut Window, area: WindowControlArea) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        IsZoomed, PostMessageW, SC_MAXIMIZE, SC_RESTORE, WM_CLOSE, WM_SYSCOMMAND,
    };
    match area {
        WindowControlArea::Drag => {}
        WindowControlArea::Min => window.minimize_window(),
        WindowControlArea::Max => {
            if let Some(hwnd) = native_hwnd(window) {
                let command = if unsafe { IsZoomed(hwnd) }.as_bool() {
                    SC_RESTORE
                } else {
                    SC_MAXIMIZE
                };
                unsafe {
                    let _ = PostMessageW(
                        Some(hwnd),
                        WM_SYSCOMMAND,
                        WPARAM(command as usize),
                        LPARAM(0),
                    );
                }
            }
        }
        WindowControlArea::Close => {
            if let Some(hwnd) = native_hwnd(window) {
                unsafe {
                    let _ =
                        PostMessageW(Some(hwnd), WM_CLOSE, WPARAM::default(), LPARAM::default());
                }
            }
        }
    }
}

fn home_palette(mut p: Palette) -> Palette {
    if p.bg == 0x202020FF {
        p.bg = tokens::BG_APP;
        p.surface = tokens::SURFACE_CARD;
        p.surface_hover = tokens::SURFACE_HOVERED;
        p.border = tokens::BORDER_SUBTLE;
        p.muted = tokens::TEXT_SECONDARY_ACCESSIBLE;
        p.accent = tokens::ACCENT_PRIMARY;
        p.accent_text = tokens::TEXT_PRIMARY;
    }
    p
}

fn home_card(p: Palette, m: &Metrics) -> Div {
    div()
        .w_full()
        .h_full()
        .bg(rgba(p.surface))
        .border_1()
        .border_color(rgba(p.border))
        .rounded(px(m.card_radius()))
        .overflow_hidden()
        .p(px(m.card_pad()))
}

fn home_pill(label: impl Into<SharedString>, color: u32, p: Palette, m: &Metrics) -> Div {
    let text = if color == p.accent {
        p.accent_text
    } else if color == p.surface {
        p.muted
    } else {
        p.text
    };
    div()
        .flex()
        .items_center()
        .justify_center()
        .px(px(m.pill_pad_x()))
        .py(px(m.pill_pad_y()))
        .rounded_full()
        .border_1()
        .border_color(rgba(p.border))
        .bg(rgba(color))
        .child(mono_text(label, m.pill_text(), text))
}

fn home_badge(label: impl Into<SharedString>, p: Palette, m: &Metrics) -> Div {
    div()
        .flex_shrink_0()
        .px(px(m.lerp(6.0, 10.0)))
        .py(px(m.lerp(3.0, 7.0)))
        .rounded(px(m.lerp(6.0, 8.0)))
        .border_1()
        .border_color(rgba(p.border))
        .child(mono_text(label, m.type_lerp(9, 10), p.muted))
}

fn asset_nav_item(
    label: &'static str,
    path: &'static str,
    page: Page,
    active: bool,
    rail: bool,
    p: Palette,
    cx: &mut Context<WinBattery>,
) -> Stateful<Div> {
    let selected = p.surface_hover;
    let button = div()
        .id(ElementId::Name(label.into()))
        .tab_index(next_tab())
        .w_full()
        .flex()
        .items_center()
        .rounded(px(8.0))
        .border_1()
        .border_color(rgba(if active { p.border } else { 0x00000000 }))
        .cursor_pointer()
        .map(|button| focus_ring(button, p))
        .active(move |style| style.bg(rgba(p.border)))
        .when(active, |this| {
            this.bg(rgba(selected)).text_color(rgba(p.text))
        })
        .when(!active, |this| {
            this.text_color(rgba(p.muted))
                .hover(|style| style.bg(rgba(selected)))
        })
        .when(rail, |this| {
            this.h(px(44.0)).justify_center().child(
                gpui::svg()
                    .path(path)
                    .w(px(18.0))
                    .h(px(18.0))
                    .flex_shrink_0()
                    .text_color(rgba(if active { p.text } else { p.muted })),
            )
        })
        .when(!rail, |this| {
            this.gap(px(12.0))
                .px(px(12.0))
                .py(px(13.0))
                .child(
                    gpui::svg()
                        .path(path)
                        .w(px(18.0))
                        .h(px(18.0))
                        .flex_shrink_0()
                        .text_color(rgba(if active { p.text } else { p.muted })),
                )
                .child(
                    txt(label, 16, if active { p.text } else { p.muted }).font_weight(if active {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::LIGHT
                    }),
                )
        });
    activate(
        button,
        cx,
        Rc::new(move |this, cx| {
            if this.page != page {
                this.page = page;
                this.rate_hover = None;
                this.graph_hover = None;
                this.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
            }
            cx.notify();
        }),
    )
}

fn health_gauge_size(m: &Metrics, footer_height: f32) -> (f32, f32) {
    let available =
        (m.card_height - (m.card_pad() + 1.0) * 2.0 - m.body_gap() - footer_height).max(1.0);
    let gauge_h =
        ((m.health_width - (m.card_pad() + 1.0) * 2.0).max(1.0) * (178.799 / 342.0)).min(available);
    let gauge_w = gauge_h / (178.799 / 342.0);
    (gauge_w, gauge_h)
}

fn health_color(percent: u32) -> u32 {
    let (anchor, scale): (u32, f32) = match percent.min(100) {
        value @ 0..=20 => (0xDA0000FF, 0.9 + value as f32 / 100.0),
        value @ 21..=50 => (0xCE9700FF, 0.9 + (value - 21) as f32 / 290.0),
        value @ 51..=80 => (0xCE9700FF, 1.0 + (value - 50) as f32 / 300.0),
        value => (0x0060CEFF, 0.85 + (value - 81) as f32 * 0.15 / 19.0),
    };
    [24, 16, 8].into_iter().fold(0xFF, |color, shift| {
        color
            | (((((anchor >> shift) & 0xFF) as f32 * scale)
                .round()
                .min(255.0) as u32)
                << shift)
    })
}

fn health_segments(percent: u32) -> usize {
    (percent.min(100) as f32 * 37.0 / 100.0).round() as usize
}

fn app_display_name(name: &str) -> String {
    if name
        .get(name.len().saturating_sub(4)..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".exe"))
    {
        name[..name.len() - 4].to_string()
    } else {
        name.to_string()
    }
}

fn monogram(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

fn app_chip(
    row: &winbattery_core::appusage::AppUsageRow,
    size: f32,
    p: Palette,
    m: &Metrics,
    cx: &mut Context<WinBattery>,
) -> impl IntoElement {
    let radius = m.lerp(4.0, 8.0);
    let base = div()
        .flex_shrink_0()
        .w(px(size))
        .h(px(size))
        .flex()
        .items_center()
        .justify_center();
    match appicons::icon_for(&row.exe_path, cx) {
        Some(icon) => base
            .rounded(px(radius))
            .overflow_hidden()
            .child(img(icon).w(px(size)).h(px(size)))
            .into_any_element(),
        None => base
            .rounded(px(radius))
            .bg(rgba(p.bg))
            .child(txt(monogram(&row.name), m.type_lerp(9, 11), p.muted))
            .into_any_element(),
    }
}

fn app_usage_percent(row: &winbattery_core::appusage::AppUsageRow) -> String {
    format!("{:.0}%", row.share * 100.0)
}

fn app_usage_caption(current: bool) -> &'static str {
    if current {
        "Collecting app activity"
    } else {
        "Battery reading unavailable"
    }
}

fn app_usage_card(
    status: &StatusSnapshot,
    visual: &HomePresentation,
    p: Palette,
    m: &Metrics,
    cx: &mut Context<WinBattery>,
) -> Div {
    let now = winbattery_core::now_ms();
    let usage = &status.app_usage;
    let current = status.reading_is_current(now);
    let row_gap = m.lerp(4.0, 0.0);
    let bar = m.lerp(3.0, 12.0);
    let chip = m.lerp(14.0, 24.0);
    let mut body = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .gap(px(row_gap));
    if usage.rows.is_empty() {
        body = body.items_center().justify_center().child(
            mono_text(app_usage_caption(current), m.meta_size(), p.muted)
                .opacity(visual.entrance.fraction(motion::DETAILS)),
        );
    } else {
        for (index, row) in usage.rows.iter().enumerate() {
            let frac = visual.usage[index];
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .py(px(m.lerp(0.0, 7.0)))
                    .gap(px(m.lerp(2.0, 5.0)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .opacity(visual.usage_progress[index])
                            .gap(px(m.lerp(6.0, 8.0)))
                            .child(app_chip(row, chip, p, m, cx))
                            .child(
                                div().flex_1().min_w_0().overflow_hidden().child(
                                    txt(app_display_name(&row.name), m.type_lerp(10, 13), p.text)
                                        .whitespace_nowrap(),
                                ),
                            )
                            .child(div().flex_shrink_0().child(mono_text(
                                row.name.clone(),
                                m.type_lerp(9, 12),
                                p.muted,
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(m.lerp(6.0, 12.0)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(bar))
                                    .rounded_full()
                                    .bg(rgba(p.border))
                                    .child(
                                        div()
                                            .h_full()
                                            .rounded_full()
                                            .bg(rgba(p.accent))
                                            .w(gpui::relative(frac)),
                                    ),
                            )
                            .child({
                                let settled = visual.usage_progress[index] >= 1.0;
                                div()
                                    .flex_shrink_0()
                                    .relative()
                                    .child(
                                        mono_text(
                                            app_usage_percent(row),
                                            m.type_lerp(9, 13),
                                            p.muted,
                                        )
                                        .opacity(if settled { 1.0 } else { 0.0 }),
                                    )
                                    .when(!settled, |label| {
                                        label.child(div().absolute().right_0().top_0().child(
                                            mono_text(
                                                format!("{:.0}%", frac * 100.0),
                                                m.type_lerp(9, 13),
                                                p.muted,
                                            ),
                                        ))
                                    })
                            }),
                    ),
            );
        }
    }
    let title = m.footer_title();
    home_card(p, m)
        .flex()
        .flex_col()
        .gap(px(m.body_gap()))
        .child(body)
        .child(
            div()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .gap(px(m.footer_gap()))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(m.lerp(6.0, 7.0)))
                        .child(
                            div().flex_shrink_0().child(
                                txt("App Usage", title, p.text)
                                    .line_height(px(title as f32 * 1.2))
                                    .font_weight(FontWeight::MEDIUM),
                            ),
                        )
                        .when(!usage.rows.is_empty(), |line| {
                            line.child(home_badge("Estimated", p, m))
                        }),
                ),
        )
}

fn health_card(
    status: &StatusSnapshot,
    visual: &HomePresentation,
    p: Palette,
    m: &Metrics,
    window: &mut Window,
    cx: &mut Context<WinBattery>,
) -> Div {
    let (percent, cycles) = health_values(status, winbattery_core::now_ms());
    let drawn_percent = if visual.entrance.fraction(motion::HEALTH) >= 1.0 {
        percent
    } else {
        visual.health.map(|value| value.round() as u32)
    };
    let footer_height = measured_height(
        card_footer("Health", p, m),
        m.health_width - (m.card_pad() + 1.0) * 2.0,
        window,
        cx,
    );
    let (gauge_w, gauge_h) = health_gauge_size(m, footer_height);
    let centre_gap = m.lerp(2.5, 7.0);
    let center_height = m.type_lerp(12, 18) as f32 * 1.2
        + m.type_lerp(10, 16) as f32 * 1.2
        + m.type_lerp(9, 10) as f32 * 1.2
        + centre_gap * 2.0;
    let center_top = (gauge_h * (114.21 / 178.799)).min((gauge_h - center_height).max(0.0));
    home_card(p, m).child(
        div()
            .flex()
            .flex_col()
            .gap(px(m.body_gap()))
            .h_full()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .relative()
                    .child(
                        div()
                            .w(px(gauge_w))
                            .h(px(gauge_h))
                            .relative()
                            .child(
                                gpui::svg()
                                    .path("health/37.svg")
                                    .w_full()
                                    .h_full()
                                    .text_color(rgba(p.border)),
                            )
                            .when_some(percent, |gauge, percent| {
                                gauge.child(
                                    gpui::svg()
                                        .path(format!(
                                            "health/{}.svg",
                                            health_segments(drawn_percent.unwrap_or(percent))
                                        ))
                                        .absolute()
                                        .inset_0()
                                        .w_full()
                                        .h_full()
                                        .text_color(rgba(health_color(percent))),
                                )
                            })
                            .child(
                                div()
                                    .absolute()
                                    .top(px(center_top))
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(centre_gap))
                                    .child(
                                        mono_text(
                                            drawn_percent
                                                .map(|value| format!("{value}%"))
                                                .unwrap_or_else(|| "—".into()),
                                            m.type_lerp(12, 18),
                                            p.text,
                                        )
                                        .font_weight(FontWeight::MEDIUM),
                                    )
                                    .child(mono_text(
                                        cycles
                                            .map(|target| {
                                                if visual.entrance.fraction(motion::HEALTH) >= 1.0 {
                                                    target
                                                } else {
                                                    visual.cycles.unwrap_or(0.0).round() as u32
                                                }
                                            })
                                            .map(|value| value.to_string())
                                            .unwrap_or_else(|| "—".into()),
                                        m.type_lerp(10, 16),
                                        p.muted,
                                    ))
                                    .child(mono_text(
                                        "Charging cycles",
                                        m.type_lerp(9, 10),
                                        p.muted,
                                    )),
                            ),
                    ),
            )
            .child(card_footer("Health", p, m)),
    )
}

fn stats_card(
    status: &StatusSnapshot,
    visual: &HomePresentation,
    busy: bool,
    p: Palette,
    m: &Metrics,
    cx: &mut Context<WinBattery>,
) -> Div {
    let accent = p.accent;
    let fresh_percent = visual.battery;
    let label = fresh_percent
        .map(|v| format!("{v:.0}%"))
        .unwrap_or_else(|| "—".to_string());
    let badge = home_status_label(status, winbattery_core::now_ms());
    let fill = fresh_percent.unwrap_or(0.0).min(100.0) / 100.0;
    let limit = status.band_stop.min(100) as f32 / 100.0;
    let bar_area = m.lerp(24.0, 50.0);
    let bar_h = m.lerp(12.0, 20.0);
    let bar_top = (bar_area - bar_h) / 2.0;
    home_card(p, m).child(
        div()
            .flex()
            .flex_col()
            .gap(px(m.body_gap()))
            .h_full()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .pb(px(m.lerp(4.0, 22.0)))
                            .child(
                                mono_text(label, m.display_size(), p.text)
                                    .flex_1()
                                    .font_weight(FontWeight::SEMIBOLD),
                            )
                            .child(
                                home_badge(badge, p, m)
                                    .opacity(visual.entrance.fraction(motion::DETAILS)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .pb(px(m.lerp(2.0, 12.0)))
                            .child(mono_text("0%", m.meta_size(), p.muted))
                            .child(mono_text("100%", m.meta_size(), p.muted)),
                    )
                    .child(
                        div().relative().h(px(bar_area)).child(
                            div()
                                .absolute()
                                .top(px(bar_top))
                                .left(px(0.0))
                                .right(px(0.0))
                                .h(px(bar_h))
                                .rounded_full()
                                .bg(rgba(p.border))
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative(fill))
                                        .rounded_full()
                                        .bg(rgba(accent)),
                                )
                                .child(
                                    div()
                                        .absolute()
                                        .left(gpui::relative(limit))
                                        .top(px(-bar_top))
                                        .h(px(bar_area))
                                        .w(px(2.0))
                                        .bg(rgba(tokens::LIMIT_MARKER)),
                                ),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_center()
                            .pt(px(m.lerp(2.0, 12.0)))
                            .child(
                                mono_text(
                                    battery_power_label(status, winbattery_core::now_ms()),
                                    m.meta_size(),
                                    p.muted,
                                )
                                .opacity(visual.entrance.fraction(motion::DETAILS)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .when(m.stacked, |this| this.flex_wrap().gap_2())
                            .items_center()
                            .pt(px(m.lerp(4.0, 12.0)))
                            .child(
                                div().flex_1().child(
                                    txt("Charge Limit", m.label_size(), p.text)
                                        .font_weight(FontWeight::MEDIUM),
                                ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .gap(px(2.0))
                                    .p(px(m.lerp(3.0, 5.0)))
                                    .rounded_full()
                                    .bg(rgba(p.border))
                                    .children([80u8, 85, 90, 95].into_iter().map(|value| {
                                        home_preset(
                                            value,
                                            value == status.band_stop,
                                            p,
                                            m,
                                            cx,
                                            !band_change_allowed(
                                                Some(status),
                                                busy,
                                                winbattery_core::now_ms(),
                                            ),
                                        )
                                    })),
                            ),
                    ),
            )
            .child(card_footer("Battery", p, m)),
    )
}

fn home_preset(
    value: u8,
    selected: bool,
    p: Palette,
    m: &Metrics,
    cx: &mut Context<WinBattery>,
    disabled: bool,
) -> Stateful<Div> {
    let accent = p.accent;
    let size = m.preset_text();
    let button = div()
        .id(ElementId::named_usize("home-preset", value as usize))
        .tab_index(next_tab())
        .flex_shrink_0()
        .whitespace_nowrap()
        .px(px(m.preset_pad_x()))
        .py(px(m.preset_pad_y()))
        .rounded_full()
        .border_1()
        .border_color(rgba(if selected { accent } else { p.border }))
        .font_family(tokens::FONT_NUMBER)
        .text_size(px(size as f32))
        .line_height(px(size as f32 * 1.2))
        .child(format!("{value}%"));
    let button = if selected {
        button.bg(rgba(accent)).text_color(rgba(p.accent_text))
    } else {
        button.text_color(rgba(p.muted))
    };
    if disabled {
        return button.opacity(0.6);
    }
    activate(
        button
            .cursor_pointer()
            .map(|button| focus_ring(button, p))
            .hover(move |s| {
                s.bg(rgba(if selected {
                    lighten(accent, 0.1)
                } else {
                    p.surface_hover
                }))
            })
            .active(move |s| s.opacity(0.75)),
        cx,
        Rc::new(move |this, cx| this.request_stop(value, cx)),
    )
}

fn band_change_allowed(status: Option<&StatusSnapshot>, busy: bool, now: u64) -> bool {
    !busy
        && status.is_some_and(|status| {
            status.reading_is_current(now) && bios_controls::write_block(status).is_none()
        })
}

fn home_status_label(status: &StatusSnapshot, now: u64) -> &'static str {
    let percent = status
        .state
        .as_ref()
        .filter(|state| state.percent_known)
        .map(|state| state.percent);
    let current = status.reading_is_current(now) && status.charging.at_ms == status.updated_at_ms;
    if !current || percent.is_none() {
        return "Unknown";
    }
    if matches!(status.conflict, ConflictState::Degraded { .. }) {
        return "Degraded";
    }
    if matches!(status.conflict, ConflictState::OverrideSuspected { .. }) {
        return "Checking firmware";
    }
    let monitor = bios_controls::write_block(status).is_some();
    let label = home_charge_label(
        percent,
        status.band_stop,
        current,
        monitor,
        status.charging.flow,
        status.charging.contradicted,
    );
    if matches!(label, "Charged" | "Charged over limit")
        && !status
            .state
            .as_ref()
            .is_some_and(|state| state.mode == winbattery_core::charge::ChargeMode::Inhibit)
    {
        "Not charging"
    } else {
        label
    }
}
fn home_charge_label(
    percent: Option<u8>,
    stop: u8,
    current: bool,
    monitor: bool,
    flow: ChargeFlow,
    contradicted: bool,
) -> &'static str {
    let Some(percent) = percent.filter(|_| current) else {
        return "Unknown";
    };
    if contradicted {
        return "Still charging";
    }
    if monitor {
        return "Monitoring";
    }
    match flow {
        ChargeFlow::Held if percent <= stop => "Charged",
        ChargeFlow::Held => "Charged over limit",
        ChargeFlow::Charging => "Charging",
        ChargeFlow::Discharging => "On battery",
        ChargeFlow::Idle => "Not charging",
        ChargeFlow::Unknown => "Unknown",
    }
}

fn battery_power_label(status: &StatusSnapshot, now: u64) -> String {
    let Some(state) = status
        .state
        .as_ref()
        .filter(|_| status.reading_is_current(now))
    else {
        return "Unknown power . — W".into();
    };
    let source = if state.ac_online {
        "on AC"
    } else {
        "on battery"
    };
    let watts = match state.charge_rate_mw.filter(|value| *value != i32::MIN) {
        Some(0) => "0 W".into(),
        Some(value) => format!("{:.1} W", f64::from(value) / 1000.0),
        None => "— W".into(),
    };
    format!("{source} . {watts}")
}

fn card_footer(title: &'static str, p: Palette, m: &Metrics) -> Div {
    let title_size = m.footer_title();
    div().flex().flex_col().flex_shrink_0().child(
        txt(title, title_size, p.text)
            .line_height(px(title_size as f32 * 1.2))
            .font_weight(FontWeight::MEDIUM),
    )
}

fn chart_grid(height: f32, labels: &[&str], lines: &[f32], p: Palette, m: &Metrics) -> Div {
    div()
        .relative()
        .w_full()
        .h(px(height))
        .flex_shrink_0()
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .bottom_0()
                .w(px(m.axis_width))
                .flex()
                .flex_col()
                .justify_between()
                .children(
                    labels
                        .iter()
                        .map(|s| mono_text((*s).to_string(), m.chart_label_size(), p.muted)),
                ),
        )
        .children(lines.iter().map(|y| {
            div()
                .absolute()
                .left(px(m.chart_plot_left))
                .right_0()
                .top(px((height - 1.0) * y))
                .h(px(1.0))
                .child(img("icons/grid-line.svg").w_full().h_full())
        }))
}

fn rate_segments(series: &RateSeries, now: u64) -> Vec<Vec<(f32, f32)>> {
    let window = series.window_ms.clamp(1, winbattery_core::rate::WINDOW_MS);
    let Some(newest) = series.points.last().filter(|point| {
        point.at_ms <= now && now - point.at_ms <= winbattery_core::charging::GAP_MS
    }) else {
        return Vec::new();
    };
    let start = newest.at_ms.saturating_sub(window);
    let mut segments: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut previous = None;
    for point in series.points.iter().take(winbattery_core::rate::MAX_POINTS) {
        if point.at_ms < start || point.at_ms > newest.at_ms || !point.percent_per_hour.is_finite()
        {
            previous = None;
            continue;
        }
        if previous.is_some_and(|at| point.at_ms <= at) {
            continue;
        }
        if previous.is_none_or(|at| point.at_ms - at > series.step_ms.clamp(1, 15_000) * 3) {
            segments.push(Vec::new());
        }
        if let Some(segment) = segments.last_mut() {
            segment.push((
                (point.at_ms - start) as f32 / window as f32,
                point.percent_per_hour,
            ));
        }
        previous = Some(point.at_ms);
    }
    segments
}

fn charging_rate_segments(status: &StatusSnapshot, now: u64) -> Vec<Vec<(f32, f32)>> {
    if status.reading_is_current(now)
        && status.charging.flow == ChargeFlow::Charging
        && status.charging.at_ms == status.updated_at_ms
    {
        rate_segments(&status.rate, now)
            .into_iter()
            .filter(|segment| segment.len() >= 2)
            .collect()
    } else {
        Vec::new()
    }
}

fn charging_rate_empty_state(status: &StatusSnapshot, now: u64) -> &'static str {
    if !status.reading_is_current(now) || status.charging.at_ms != status.updated_at_ms {
        "Rate unavailable"
    } else if status.charging.flow == ChargeFlow::Charging {
        "Analyzing Data"
    } else {
        "no charge detected"
    }
}

fn nearest_rate_point(points: &[(f32, f32)], x: f32) -> Option<(f32, f32)> {
    if !x.is_finite() {
        return None;
    }
    points
        .iter()
        .copied()
        .filter(|(at, value)| at.is_finite() && value.is_finite())
        .min_by(|(a, _), (b, _)| (a - x).abs().total_cmp(&(b - x).abs()))
        .filter(|(at, _)| (at - x).abs() <= 0.035)
}

fn charging_rate_card(
    status: &StatusSnapshot,
    visual: &HomePresentation,
    hover_x: Option<f32>,
    p: Palette,
    m: &Metrics,
    cx: &mut Context<WinBattery>,
) -> Div {
    let now = winbattery_core::now_ms();
    let segments = charging_rate_segments(status, now);
    let reveal = visual.entrance.fraction(motion::RATE);
    let points: Vec<(f32, f32)> = segments.iter().flatten().copied().collect();
    let hovered = hover_x.and_then(|x| nearest_rate_point(&points, x));
    let negative = segments.iter().flatten().any(|(_, v)| *v < 0.0);
    let peak = segments
        .iter()
        .flatten()
        .fold(100.0f32, |peak, (_, value)| peak.max(value.abs()));
    let low = if negative { -peak } else { 0.0 };
    let top = format!("{peak:.0}");
    let middle = format!("{:.0}", (peak + low) / 2.0);
    let bottom = format!("{low:.0}");
    let height = m.rate_chart;
    let inner = (m.lower_card_width() - (m.card_pad() + 1.0) * 2.0).max(1.0);
    let plot_left = m.chart_plot_left;
    let plot_width = (inner - plot_left).max(1.0);
    let plot_bounds: Rc<RefCell<Option<Bounds<Pixels>>>> = Rc::new(RefCell::new(None));
    let bounds_for_paint = plot_bounds.clone();
    let bounds_for_hover = plot_bounds.clone();
    let mut chart = if points.is_empty() {
        div().relative().w_full().h(px(height)).flex_shrink_0()
    } else {
        chart_grid(height, &[&top, &middle, &bottom], &[0.0, 0.5, 1.0], p, m)
    };
    chart = chart.child(
        div()
            .absolute()
            .left(px(plot_left))
            .right_0()
            .top_0()
            .bottom_0()
            .child(
                gpui::canvas(
                    move |bounds, _, _| {
                        *bounds_for_paint.borrow_mut() = Some(bounds);
                    },
                    move |bounds, _, window, _| {
                        let position = |x: f32, value: f32| {
                            bounds.origin
                                + gpui::point(
                                    bounds.size.width * x,
                                    bounds.size.height
                                        * (1.0 - ((value - low) / (peak - low)).clamp(0.0, 1.0)),
                                )
                        };
                        let zero = (1.0 - (0.0 - low) / (peak - low)).clamp(0.0, 1.0);
                        let mask = gpui::ContentMask {
                            bounds: Bounds {
                                origin: bounds.origin,
                                size: gpui::size(bounds.size.width * reveal, bounds.size.height),
                            },
                        };
                        window.with_content_mask((reveal < 1.0).then_some(mask), |window| {
                            for segment in &segments {
                                if segment.len() < 2 {
                                    continue;
                                }
                                let mut area = gpui::PathBuilder::fill();
                                let mut line = gpui::PathBuilder::stroke(px(1.0))
                                    .dash_array(&[px(5.0), px(5.0)]);
                                let (first_x, first_y) = segment[0];
                                area.move_to(
                                    bounds.origin
                                        + gpui::point(
                                            bounds.size.width * first_x,
                                            bounds.size.height * zero,
                                        ),
                                );
                                line.move_to(position(first_x, first_y));
                                for &(x, y) in segment {
                                    area.line_to(position(x, y));
                                    line.line_to(position(x, y));
                                }
                                let last_x = segment.last().map(|p| p.0).unwrap_or(first_x);
                                area.line_to(
                                    bounds.origin
                                        + gpui::point(
                                            bounds.size.width * last_x,
                                            bounds.size.height * zero,
                                        ),
                                );
                                area.close();
                                if let Ok(path) = area.build() {
                                    window.paint_path(path, rgba((p.accent & 0xFFFFFF00) | 0x0D));
                                }
                                if let Ok(path) = line.build() {
                                    window.paint_path(path, rgba(p.accent));
                                }
                            }
                        });
                    },
                )
                .w_full()
                .h_full(),
            ),
    );
    if let Some((x, value)) = hovered {
        let y = height * (1.0 - ((value - low) / (peak - low)).clamp(0.0, 1.0));
        let point_x = plot_left + x * plot_width;
        let label = format!("{value:.1}%/h");
        let pill_width = m.hover_pill_width(&label);
        let pill_left = if point_x + 12.0 + pill_width <= inner {
            point_x + 12.0
        } else {
            (point_x - 12.0 - pill_width).max(0.0)
        };
        chart = chart
            .child(
                div()
                    .absolute()
                    .left(px(point_x))
                    .top_0()
                    .bottom_0()
                    .w(px(1.0))
                    .bg(rgba(p.accent)),
            )
            .child(
                div()
                    .absolute()
                    .left(px(point_x - 5.0))
                    .top(px(y - 5.0))
                    .w(px(10.0))
                    .h(px(10.0))
                    .rounded_full()
                    .bg(rgba(p.accent))
                    .shadow(vec![gpui::BoxShadow {
                        color: rgba((p.accent & 0xFFFFFF00) | 0x40).into(),
                        offset: gpui::point(px(0.0), px(0.0)),
                        blur_radius: px(20.0),
                        spread_radius: px(2.0),
                    }]),
            )
            .child(
                div()
                    .absolute()
                    .left(px(pill_left))
                    .top(px((y - 18.0).clamp(0.0, height - 38.0)))
                    .child(home_pill(label, p.surface_hover, p, m)),
            );
    } else if points.is_empty() {
        chart = chart.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    mono_text(
                        charging_rate_empty_state(status, now),
                        m.meta_size(),
                        p.muted,
                    )
                    .opacity(visual.entrance.fraction(motion::DETAILS)),
                ),
        );
    }
    let chart = chart
        .id("rate-chart-hover")
        .on_mouse_move(
            cx.listener(move |this, event: &gpui::MouseMoveEvent, _, cx| {
                let Some(bounds) = bounds_for_hover.borrow().as_ref().cloned() else {
                    return;
                };
                let width = f32::from(bounds.size.width);
                if width <= 0.0 {
                    return;
                }
                let x = f32::from(event.position.x - bounds.origin.x) / width;
                let next = nearest_rate_point(&points, x).map(|(x, _)| x);
                if this.rate_hover != next {
                    this.rate_hover = next;
                    cx.notify();
                }
            }),
        )
        .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
            if !*hovered && this.rate_hover.take().is_some() {
                cx.notify();
            }
        }));
    home_card(p, m).child(
        div()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(m.body_gap()))
            .child(div().flex_1().min_h_0().child(chart))
            .child(card_footer("Charging Speed", p, m)),
    )
}

fn weekday(day: &str) -> &'static str {
    let mut parts = day.split('-').map(str::parse::<i32>);
    let (Some(Ok(mut year)), Some(Ok(month)), Some(Ok(date))) =
        (parts.next(), parts.next(), parts.next())
    else {
        return "—";
    };
    if parts.next().is_some()
        || !(1970..=9999).contains(&year)
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&date)
    {
        return "—";
    }
    if month < 3 {
        year -= 1;
    }
    let offsets = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let index =
        (year + year / 4 - year / 100 + year / 400 + offsets[(month - 1) as usize] + date) % 7;
    ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][index as usize]
}

fn full_weekday(day: &str) -> &'static str {
    match weekday(day) {
        "Sun" => "sunday",
        "Mon" => "monday",
        "Tue" => "tuesday",
        "Wed" => "wednesday",
        "Thu" => "thursday",
        "Fri" => "friday",
        "Sat" => "saturday",
        _ => "—",
    }
}

fn graph_column(plot: f32, bar: f32, count: usize, index: usize) -> (f32, f32, f32) {
    if count <= 1 {
        return (plot / 2.0, 0.0, plot);
    }
    let step = (plot - bar).max(0.0) / (count - 1) as f32;
    let center = bar / 2.0 + step * index as f32;
    let left = if index == 0 { 0.0 } else { center - step / 2.0 };
    let right = if index + 1 == count {
        plot
    } else {
        center + step / 2.0
    };
    (center, left, right)
}

fn clamped_pill_left(center: f32, pill_width: f32, inner: f32) -> f32 {
    (center - pill_width / 2.0).clamp(0.0, (inner - pill_width).max(0.0))
}

fn graph_bar_color(accent: u32, known: bool, hovered: Option<usize>, index: usize) -> u32 {
    if known && hovered.is_none_or(|active| active == index) {
        accent
    } else {
        (accent & 0xFFFFFF00) | 0x0D
    }
}

fn battery_graph_card(
    status: &StatusSnapshot,
    visual: &HomePresentation,
    hovered: Option<usize>,
    p: Palette,
    m: &Metrics,
    cx: &mut Context<WinBattery>,
) -> Div {
    let history = &status.history[status.history.len().saturating_sub(7)..];
    let trusted = status.record.state == RecordState::Sealed;
    let active = hovered.filter(|index| {
        history
            .get(*index)
            .is_some_and(|day| trusted && day.samples > 0)
    });
    let has_known = history.iter().any(|day| trusted && day.samples > 0);
    let height = if has_known {
        m.graph_chart
    } else {
        m.rate_chart
    };
    let inner = (m.lower_card_width() - (m.card_pad() + 1.0) * 2.0).max(1.0);
    let plot_left = m.chart_plot_left;
    let plot = (inner - plot_left).max(1.0);
    let bar_w = m.bar_width();
    let mut chart = if has_known {
        chart_grid(height, &["100", "50", "0"], &[0.0, 0.5], p, m)
    } else {
        div().relative().w_full().h(px(height)).flex_shrink_0()
    };
    chart = chart.when(has_known, |chart| {
        chart.child(
            div()
                .absolute()
                .left(px(plot_left))
                .right_0()
                .top_0()
                .h(px(height))
                .children(history.iter().enumerate().map(|(index, day)| {
                    let known = trusted && day.samples > 0;
                    let bar_height = if known {
                        visual.routine[index] * height / 100.0
                    } else {
                        0.0
                    };
                    div()
                        .absolute()
                        .left(px(
                            graph_column(plot, bar_w, history.len(), index).0 - bar_w / 2.0
                        ))
                        .bottom_0()
                        .w(px(bar_w))
                        .h(px(bar_height))
                        .rounded_tl(px(5.0))
                        .rounded_tr(px(5.0))
                        .bg(rgba(graph_bar_color(p.accent, known, active, index)))
                }))
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .children(history.iter().enumerate().map(|(index, day)| {
                            let known = trusted && day.samples > 0;
                            let (_, left, right) = graph_column(plot, bar_w, history.len(), index);
                            div()
                                .id(ElementId::named_usize("graph-hover", index))
                                .absolute()
                                .left(px(left))
                                .w(px(right - left))
                                .h_full()
                                .on_hover(cx.listener(
                                    move |this, is_hovered: &bool, _window, cx| {
                                        if *is_hovered && known {
                                            if this.graph_hover != Some(index) {
                                                this.graph_hover = Some(index);
                                                cx.notify();
                                            }
                                        } else if this.graph_hover == Some(index) {
                                            this.graph_hover = None;
                                            cx.notify();
                                        }
                                    },
                                ))
                        })),
                ),
        )
    });
    if let Some(index) = active {
        let day = &history[index];
        let bar_height = visual.routine[index] * height / 100.0;
        let center = plot_left + graph_column(plot, bar_w, history.len(), index).0;
        let label = format!("{}% on {}", day.max.min(100), full_weekday(&day.day));
        let pill_width = m.hover_pill_width(&label);
        let left = clamped_pill_left(
            center + bar_w / 2.0 + m.lerp(10.0, 15.0) + pill_width / 2.0,
            pill_width,
            inner,
        );
        let pill_height = m.pill_text() as f32 * 1.2 + m.pill_pad_y() * 2.0 + 2.0;
        let top =
            (height - bar_height - pill_height / 2.0).clamp(0.0, (height - pill_height).max(0.0));
        chart = chart.child(
            div()
                .absolute()
                .left(px(left))
                .top(px(top))
                .w(px(pill_width))
                .flex()
                .justify_center()
                .child(home_pill(label, p.surface_hover, p, m).flex_shrink_0()),
        );
    }
    if !has_known {
        chart = chart.child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    mono_text(
                        if trusted || status.record.state == RecordState::Absent {
                            "Analyzing Data"
                        } else {
                            "Record unavailable"
                        },
                        m.meta_size(),
                        p.muted,
                    )
                    .opacity(visual.entrance.fraction(motion::DETAILS)),
                ),
        );
    }
    home_card(p, m).child(
        div()
            .h_full()
            .flex()
            .flex_col()
            .gap(px(m.body_gap()))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(chart)
                    .when(has_known, |body| {
                        body.child(
                            div()
                                .w_full()
                                .h(px(m.meta_size() as f32 * 1.2 + m.lerp(6.0, 10.4)))
                                .relative()
                                .pt(px(m.lerp(6.0, 10.4)))
                                .children(history.iter().enumerate().map(|(index, day)| {
                                    let center = plot_left
                                        + graph_column(plot, bar_w, history.len(), index).0;
                                    let width = m.meta_size() as f32 * 0.6 * 3.0;
                                    div()
                                        .absolute()
                                        .top(px(m.lerp(6.0, 10.4)))
                                        .left(px(center - width / 2.0))
                                        .w(px(width))
                                        .child(mono_text(weekday(&day.day), m.meta_size(), p.muted))
                                })),
                        )
                    }),
            )
            .child(card_footer("Routine", p, m)),
    )
}

fn mutation_feedback(outcome: &MutationOutcome) -> (&'static str, notifications::Severity, String) {
    let name = bios_controls::step_name;
    let failed = bios_controls::mutation_error(outcome).is_some();
    (
        if failed {
            "Change needs attention"
        } else {
            "Change completed"
        },
        if failed {
            notifications::Severity::Error
        } else {
            notifications::Severity::Success
        },
        format!(
            "Persistence: {} · Firmware: {} · Read-back: {}",
            name(outcome.persistence),
            name(outcome.firmware),
            name(outcome.read_back)
        ),
    )
}

fn mutation_confirmed(outcome: &MutationOutcome, request: &Request) -> bool {
    use winbattery_core::ipc::MutationStep;
    if bios_controls::mutation_error(outcome).is_some() {
        return false;
    }
    if outcome.firmware == MutationStep::Succeeded && outcome.read_back != MutationStep::Succeeded {
        return false;
    }
    match request {
        Request::SetBand { .. }
        | Request::SetPolicy { .. }
        | Request::ResolveConflict {
            resolution: ConflictResolution::UseBios,
        } => outcome.persistence == MutationStep::Succeeded,
        Request::SetBiosSetting { .. } => outcome.read_back == MutationStep::Succeeded,
        Request::RestoreAuto => {
            outcome.persistence == MutationStep::Succeeded
                && outcome.firmware == MutationStep::Succeeded
                && outcome.read_back == MutationStep::Succeeded
        }
        Request::ApplyOnce
        | Request::ResolveConflict {
            resolution: ConflictResolution::Retry,
        } => true,
        _ => false,
    }
}

fn page_title(title: &'static str, subtitle: &'static str, p: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(txt(title, 22, p.text).font_weight(FontWeight::SEMIBOLD))
        .child(txt(subtitle, 12, p.muted))
}

fn card(p: Palette) -> Div {
    div()
        .w_full()
        .bg(rgba(p.surface))
        .border_1()
        .border_color(rgba(p.border))
        .rounded(px(12.0))
        .p(px(18.0))
}

fn txt(value: impl Into<SharedString>, size: u32, color: u32) -> Div {
    div()
        .text_size(px(size as f32))
        .text_color(rgba(color))
        .child(value.into())
}

fn primary_button(
    label: &'static str,
    p: Palette,
    cx: &mut Context<WinBattery>,
    disabled: bool,
    action: impl Fn(&mut WinBattery, &mut Context<WinBattery>) + 'static,
) -> Stateful<Div> {
    let button = div()
        .id(ElementId::Name(SharedString::from(format!(
            "primary-{label}"
        ))))
        .tab_index(next_tab())
        .px(px(13.0))
        .py(px(6.0))
        .rounded(px(tokens::RADIUS_8))
        .border_1()
        .border_color(rgba(0x00000000))
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .child(label);

    if disabled {
        return button
            .bg(rgba(p.surface_hover))
            .text_color(rgba(p.muted))
            .opacity(0.6);
    }

    activate(
        button
            .bg(rgba(p.accent))
            .text_color(rgba(p.accent_text))
            .cursor_pointer()
            .map(|button| focus_ring(button, p))
            .hover(move |style| style.bg(rgba(p.accent_hover))),
        cx,
        Rc::new(action),
    )
}

fn body_text(value: impl Into<SharedString>, size: u32, color: u32) -> Div {
    txt(value, size, color).font_family(crate::tokens::FONT_BODY)
}

fn effective_name(status: &StatusSnapshot) -> &'static str {
    if matches!(status.conflict, ConflictState::Degraded { .. }) {
        return "Degraded";
    }
    if !bios_controls::current_support(status, winbattery_core::now_ms()) {
        return "Unverified";
    }
    if matches!(status.conflict, ConflictState::OverrideSuspected { .. }) {
        return "Paused";
    }
    match status.effective {
        EffectiveMode::Enforce if bios_controls::write_block(status).is_some() => "Unverified",
        EffectiveMode::Enforce => "Enforcing",
        EffectiveMode::Monitor => "Monitoring",
    }
}

fn apply_frame(window: &Window) {
    use windows::Win32::Graphics::Dwm::{
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
        DwmSetWindowAttribute,
    };

    let Some(hwnd) = native_hwnd(window) else {
        return;
    };
    let dark = matches!(
        window.appearance(),
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    );

    unsafe {
        let dark_mode = windows::core::BOOL(dark as i32);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_mode as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&dark_mode) as u32,
        );

        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&corner) as u32,
        );
    }
}

fn client_size(window: &Window) -> Option<(f32, f32)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

    let hwnd = native_hwnd(window)?;
    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect).ok()? };
    let width = (rect.right - rect.left) as f32;
    let height = (rect.bottom - rect.top) as f32;
    (width > 0.0 && height > 0.0).then_some((width, height))
}

fn native_hwnd(window: &Window) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::RawWindowHandle;

    let handle = raw_window_handle::HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::Win32(win32) = handle.as_raw() else {
        return None;
    };
    Some(windows::Win32::Foundation::HWND(
        win32.hwnd.get() as *mut core::ffi::c_void
    ))
}

fn scroll_thumb_color(muted: u32) -> u32 {
    (muted & 0xFFFF_FF00) | 0x59
}

fn scroll_thumb(scroll: &ScrollHandle, p: Palette) -> Option<Div> {
    let max = f32::from(scroll.max_offset().height);
    if max <= 1.0 {
        return None;
    }
    let track = f32::from(scroll.bounds().size.height);
    if track <= 0.0 {
        return None;
    }

    let thumb_h = (track * track / (track + max)).max(28.0);
    let travel = (track - thumb_h).max(0.0);
    let progress = (-f32::from(scroll.offset().y) / max).clamp(0.0, 1.0);
    Some(
        div()
            .absolute()
            .top(px(progress * travel + 6.0))
            .right(px(6.0))
            .w(px(4.0))
            .h(px(thumb_h))
            .rounded(px(2.0))
            .bg(rgba(scroll_thumb_color(p.muted))),
    )
}

fn main() {
    crate::log::init();
    crate::log::install_panic_hook();
    crate::log::detailed(
        Level::Info,
        "app.start",
        "process starting",
        None,
        None,
        None,
        serde_json::json!({
            "exe": std::env::current_exe()
                .ok()
                .and_then(|path| path.file_name().map(|name| name.to_string_lossy().into_owned())),
            "version": env!("CARGO_PKG_VERSION"),
            "dev_logs": crate::log::enabled(),
        }),
    );

    unsafe {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
            SetThreadDpiAwarenessContext,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);

        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    if !single::claim() {
        crate::log::warn(
            "app.duplicate_instance",
            "another WinBattery window already owns this session; activating it and exiting",
        );
        tray::activate_existing();
        return;
    }

    if !bootstrap::elevated() {
        crate::log::info(
            "app.elevation_handoff",
            "not elevated; handing off to an elevated copy",
        );
        single::release();
        let started = bootstrap::ensure_elevated();
        crate::log::detailed(
            if started { Level::Info } else { Level::Warn },
            "app.elevation_handoff_result",
            if started {
                "elevated copy continues"
            } else {
                "elevated copy was not started or the prompt was declined"
            },
            None,
            None,
            Some(if started { "started" } else { "not_started" }),
            serde_json::Value::Null,
        );
        return;
    }

    crate::log::spawn_dev_console();
    crate::log::info("app.elevated", "running elevated; opening the window");

    Application::new()
        .with_assets(Assets)
        .run(|cx: &mut gpui::App| {
            assets::load_fonts(cx).expect("bundled fonts");

            let bounds = Bounds::centered(None, size(px(980.0), px(560.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(980.0), px(560.0))),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("WinBattery".into()),

                        appears_transparent: true,
                        traffic_light_position: None,
                    }),
                    window_background: WindowBackgroundAppearance::Opaque,
                    ..Default::default()
                },
                |window, cx| {
                    apply_frame(window);
                    if let Some(hwnd) = native_hwnd(window) {
                        tray::set_main_window(hwnd.0 as isize);
                    }

                    let view = cx.new(|cx| WinBattery::new(window, cx));
                    let weak = view.downgrade();
                    window.on_window_should_close(cx, move |window, cx| {
                        if weak.upgrade().is_some_and(|view| {
                            let gate = &view.read(cx).unsupported;
                            gate.refuses_close(Instant::now())
                        }) {
                            return false;
                        }
                        let _ = weak.update(cx, |view, cx| {
                            if view.loading.cancel_handoff() {
                                view.loading.release_snapshot(window);
                                crate::log::info(
                                    "app.startup_handoff_cancelled",
                                    "startup visual released before close; no replay",
                                );
                                cx.notify();
                            }
                        });
                        let hides = tray::close_hides_window();
                        crate::log::detailed(
                            Level::Info,
                            "app.close_requested",
                            if hides {
                                "close requested; hiding to tray"
                            } else {
                                "close requested; exiting"
                            },
                            None,
                            None,
                            None,
                            serde_json::json!({"hides_to_tray": hides}),
                        );
                        if hides {
                            tray::hide_main();
                            false
                        } else {
                            true
                        }
                    });

                    if std::env::var("BG_INSTANCE").is_err() {
                        tray::start(system_accent().unwrap_or(0x0067C0FF));
                    }
                    crate::log::info("app.window_open", "main window created");
                    view
                },
            )
            .expect("failed to open WinBattery window");
            cx.activate(true);
        });
    crate::log::flush();
}
#[cfg(test)]
#[path = "tests/main_palette.rs"]
mod palette_tests;

#[cfg(test)]
#[path = "tests/main_refresh.rs"]
mod refresh_tests;
