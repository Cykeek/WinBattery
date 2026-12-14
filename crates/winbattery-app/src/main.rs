#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// The window is a Windows shell citizen (tray, DWM, elevation) and the pipe
// client speaks to a Windows service; there is no other host.
#[cfg(not(windows))]
compile_error!(
    "WinBattery targets Windows only: the window, tray and service protocol are Windows-native."
);

mod appicons;
mod assets;
mod bios_controls;
mod bootstrap;
mod client;
mod home_presentation;
mod log;
mod motion;
mod notification_view;
mod notifications;
mod prefs;
mod reply_order;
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
use winbattery_core::charging::{ChargeFlow, ChargingReport, Signal};
use winbattery_core::conflict::{ConflictResolution, ConflictState};
use winbattery_core::devlog::Level;
use winbattery_core::error_codes::{DiagnosticCode as Code, DiagnosticError};
use winbattery_core::ipc::{MutationOutcome, RecordState, Request, Response, StatusSnapshot};
use winbattery_core::policy::{BiosPolicy, EffectiveMode};
use winbattery_core::rate::RateSeries;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Settings,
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
            // Fully opaque: the client is composited without a backdrop, so
            // any alpha here let the desktop wallpaper show through the page.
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
    status: Option<StatusSnapshot>,
    error: Option<DiagnosticError>,
    replies: reply_order::ReplyOrder,
    mutation: Option<MutationOutcome>,
    /// True while a request is in flight; controls are disabled meanwhile so a
    /// slow service cannot queue up work behind a repeated click.
    busy: bool,
    /// How far the service lifecycle got before the window opened.
    startup: Startup,
    loading: startup_loading::State,
    home_values: HomeValues,
    startup_events: Option<std::sync::mpsc::Receiver<startup_loading::Stage>>,
    service_started_at: Option<SystemTime>,
    /// What the title-bar close button does; persisted in %LOCALAPPDATA%.
    preferences: prefs::AppPrefs,
    /// The window holds this while no control does: it is where Tab starts from,
    /// so the keyboard can reach the page without a preceding click.
    focus: FocusHandle,
    focus_seeded: bool,
    keyboard_focus: bool,
    /// The hovered point on the rate line, as a normalized x inside its plot.
    /// `None` means no pill: the value is a measurement, not a permanent badge.
    rate_hover: Option<f32>,
    /// The hovered day column in the battery graph, by index into the shown week.
    graph_hover: Option<usize>,
    /// Where the page is scrolled to, so the edge can show how much is left.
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
        // Capture-only seam: visual verification opens Settings directly so a
        // screenshot never depends on synthesising a click.
        let page = match std::env::var("BG_START_PAGE").as_deref() {
            Ok("settings") => Page::Settings,
            _ => Page::Home,
        };

        let mut app = Self {
            unsupported: unsupported_device::Gate::default(),
            page,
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
        // Capture-only seam: the segmented control cannot be clicked from a
        // script, so this runs its handler to prove the persist-and-apply path.
        if let Ok(value) = std::env::var("BG_SET_EXIT") {
            let behavior = match value.as_str() {
                "exit" => ExitBehavior::Exit,
                _ => ExitBehavior::Tray,
            };
            app.set_exit_behavior(behavior, cx);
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
                    self.status = Some(status);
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
                "Outcome unknown: the service returned no expected result. Refresh before deciding what to do; do not retry automatically.",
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
                detail = Some("This request was not attempted. A prior firmware change remains unconfirmed; refresh status before recovery.".into());
            } else if notifications::uncertain(error.code) {
                detail = Some("Outcome unknown. Refresh status before retrying; the change may already have applied.".into());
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

    /// Run `request` on the background executor, hand the result back on the UI
    /// thread, then refresh. The pipe is blocking, so calling it inline would
    /// freeze the window whenever the service is slow.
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
                "{}: No compatible service status. Refresh before changing settings.",
                Code::MissingStatus
            ));
            self.notifications.push(
                "Action Status".into(),
                notifications::process_message(Some(Code::MissingStatus), None),
                Some("No compatible service status. Refresh before changing settings.".into()),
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
            let result = cx
                .background_executor()
                .spawn({
                    let request = request.clone();
                    async move { client::request(&request) }
                })
                .await;

            let accepted = this
                .update(cx, |this, cx| {
                    if !this.replies.accepts(epoch) {
                        return false;
                    }
                    this.apply_action(epoch, result, &request);
                    this.busy = false;
                    cx.notify();
                    true
                })
                .unwrap_or(false);

            if accepted && then_refresh {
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

    fn send(&mut self, request: Request, cx: &mut Context<Self>) {
        self.dispatch(request, cx, true);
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

    /// A limit below the pack stops the charge here and cannot bring the pack
    /// down: the adapter keeps it where it is until the next battery session.
    /// That is worth one confirmation, because the pre-set reads as "settle at
    /// 80" and the pack will do no such thing.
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
        self.sync_popup(notifications::Topic::Decision, Some("Return charge control to HP firmware? Only the service writes the firmware and confirms the result.".into()), Some(notifications::NoticeAction::Restore));
    }

    fn set_policy(&mut self, policy: BiosPolicy, cx: &mut Context<Self>) {
        self.send(Request::SetPolicy { policy }, cx);
    }

    fn retry_firmware(&mut self, cx: &mut Context<Self>) {
        if self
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
        self.send(Request::ResolveConflict { resolution }, cx);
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
        let failed = error.is_some();
        self.notifications.push(
            "App preferences".into(),
            error.unwrap_or_else(|| "App preferences saved.".into()),
            None,
            if failed {
                notifications::Severity::Warning
            } else {
                notifications::Severity::Success
            },
            Some(notifications::NoticeAction::Acknowledge),
            Instant::now(),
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

    /// Install and start the service on the background executor, then tell the
    /// window what actually happened. The window must never claim a state the
    /// service has not reached.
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
                        this.apply_status(Ok(Response::Status(status)));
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
                        .child(mono_text("A Home of battery tweaks", 12, p.muted)),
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
                            .pt(px(17.0))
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

    /// The Figma titlebar (88:225): at the reference size 62 px high with
    /// 12 px padding, both scaled by Metrics at smaller window sizes. The
    /// spacer left of the controls is the drag area; each control is its own
    /// painted hitbox, so a press on it is never read as a window drag and
    /// the OS still reaches Snap, maximize and the window menu.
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

    /// The one card that must never be optimistic: it names the state the app
    /// actually reached, and the reason when that state is a failure.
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
                    // In a row, so the button hugs its label instead of
                    // stretching across the card.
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

    fn settings(&self, m: &Metrics, p: Palette, cx: &mut Context<Self>) -> Div {
        let mut cards: Vec<Div> = Vec::new();
        cards.push(telemetry_collection::settings_card(self, p, cx));

        cards.push(card(p).child(div().flex().flex_col().gap_3()
            .child(txt("Interface scale", 14, p.text).font_weight(FontWeight::MEDIUM))
            .child(txt("Independent of Windows scaling. 100% uses physical pixels.", 11, p.muted))
            .child(div().flex().flex_wrap().gap_2().children(UiScale::ALL.into_iter().map(|scale| {
                let selected = scale == self.preferences.ui_scale;
                let choose = move |this: &mut WinBattery, window: &mut Window, cx: &mut Context<WinBattery>| this.set_ui_scale(scale, window, cx);
                div().id(ElementId::Name(format!("scale-{}",scale.percent()).into()))
                    .tab_index(next_tab()).px(px(12.0)).py(px(6.0)).rounded(px(6.0)).border_1()
                    .border_color(rgba(if selected {p.accent} else {p.border}))
                    .text_size(px(12.0)).font_weight(FontWeight::MEDIUM).cursor_pointer()
                    .map(|button| focus_ring(button, p))
                    .active(|style| style.opacity(0.75))
                    .when(selected, |this| this.bg(rgba(p.accent)).text_color(rgba(p.accent_text)))
                    .when(!selected, |this| this.bg(rgba(p.surface)).text_color(rgba(p.text)).hover(move |style| style.bg(rgba(p.surface_hover))))
                    .child(format!("{}%", scale.percent()))
                    .on_click(cx.listener(move |this, _, window, cx| choose(this, window, cx)))
                    .on_key_down(cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                        if activation_key(&event.keystroke.key) { choose(this,window,cx); }
                    }))
            })))));

        let service_state = match &self.startup {
            Startup::Starting => "Starting",
            Startup::Stopped(_) => "Not running",
            Startup::Failed(_) => "Setup needs attention",
            Startup::Unresponsive(_) => "Not responding",
            Startup::Ready if self.status.is_some() => "Running",
            Startup::Ready
                if self
                    .error
                    .as_ref()
                    .is_some_and(|error| !notifications::service_unresponsive(error.code)) =>
            {
                "Response needs attention"
            }
            Startup::Ready => "Not responding",
        };

        cards.push(
            card(p).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(txt("Service", 14, p.text).font_weight(FontWeight::MEDIUM))
                    .child(status_row("Status", service_state.to_string(), p))
                    .when_some(self.status.as_ref(), |this, status| {
                        let codes = status.diagnostic_codes(winbattery_core::now_ms());
                        this.when(!codes.is_empty(), |this| {
                            this.child(status_row(
                                "Diagnostic codes",
                                codes
                                    .iter()
                                    .map(ToString::to_string)
                                    .collect::<Vec<_>>()
                                    .join(", "),
                                p,
                            ))
                        })
                    })
                    .when_some(self.error.clone(), |this, error| {
                        this.child(status_row("Last error", error.to_string(), p))
                    })
                    .child(div().flex().items_center().gap_2().pt(px(4.0)).child(
                        secondary_button("Refresh now", p, cx, self.busy, |this, cx| {
                            this.refresh(cx)
                        }),
                    )),
            ),
        );

        if let Some(status) = self.status.as_ref() {
            cards.push(
                card(p).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(txt("Firmware", 14, p.text).font_weight(FontWeight::MEDIUM))
                        .child(status_row(
                            "Provider",
                            status
                                .provider
                                .clone()
                                .unwrap_or_else(|| "none".to_string()),
                            p,
                        ))
                        .child(status_row("Version", status.service_version.clone(), p))
                        .child(status_row(
                            "Band",
                            format!(
                                "Stop {}% · resume {}%",
                                status.band_stop, status.band_resume
                            ),
                            p,
                        ))
                        .child(status_row(
                            "Policy",
                            policy_name(status.policy).to_string(),
                            p,
                        ))
                        .child(status_row(
                            "Effective",
                            effective_name(status).to_string(),
                            p,
                        ))
                        .when_some(status.last_error.clone(), |this, error| {
                            this.child(status_row("Last error", error, p))
                        }),
                ),
            );

            cards.push(bios_card(status, self.busy, p, cx));

            let report = &status.charging;
            let ac = status
                .state
                .as_ref()
                .map(|state| state.ac_online)
                .unwrap_or(false);
            let bit = status
                .state
                .as_ref()
                .map(|state| state.charging)
                .unwrap_or(false);
            let adapter_text = if ac { "attached" } else { "not attached" };
            let bit_text = if bit { "charging" } else { "not charging" };
            cards.push(
                card(p).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(txt("Charging sources", 14, p.text).font_weight(FontWeight::MEDIUM))
                        .when(status.state.is_none(), |this| {
                            this.child(txt("No reading yet.", 11, p.muted))
                        })
                        .when(
                            !status.reading_is_current(winbattery_core::now_ms())
                                && status.state.is_some(),
                            |this| {
                                this.child(txt(
                                    "Last reading only; current battery state is unavailable.",
                                    11,
                                    p.warning,
                                ))
                            },
                        )
                        .when(status.state.is_some(), |this| {
                            this.child(status_row("Adapter", adapter_text.to_string(), p))
                                .child(status_row("Firmware bit", bit_text.to_string(), p))
                                .child(status_row(
                                    "Windows",
                                    windows_word(report.windows_code, ac).to_string(),
                                    p,
                                ))
                                .child(status_row("Capacity trend", trend_line(report), p))
                                .when(report.contradicted, |this| {
                                    this.child(status_row(
                                        "Conflict",
                                        contradiction_line(report),
                                        p,
                                    ))
                                })
                        })
                        .child(txt(
                            "Reported measurements only. This card never writes firmware.",
                            11,
                            p.muted,
                        )),
                ),
            );

            cards.push(bios_controls::controls_card(self, status, p, cx));
        }

        if let Some(outcome) = &self.mutation {
            cards.push(bios_controls::outcome_card(outcome, p));
        }

        let restore_block = bios_controls::restore_block(self.status.as_ref());
        let restore_disabled =
            self.busy || self.startup != Startup::Ready || restore_block.is_some();
        cards.push(
            card(p).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(txt("Diagnostics", 14, p.text).font_weight(FontWeight::MEDIUM))
                    .child(txt(
                        "Export a redacted bundle with the BIOS inventory and conflict log.",
                        11,
                        p.muted,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(secondary_button(
                                "Export JSON",
                                p,
                                cx,
                                self.busy,
                                |this, cx| this.export(cx),
                            ))
                            .child(secondary_button(
                                "Restore firmware auto",
                                p,
                                cx,
                                restore_disabled,
                                |this, cx| {
                                    this.restore_confirmation();
                                    cx.notify();
                                },
                            )),
                    )
                    .when_some(restore_block, |this, reason| {
                        this.child(txt(reason, 11, p.muted))
                    }),
            ),
        );

        cards.push(
            card(p).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(txt("Closing the window", 14, p.text).font_weight(FontWeight::MEDIUM))
                    .child(txt(
                        "Closing the app does not change service policy.",
                        11,
                        p.muted,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(exit_button(
                                "Keep running in the tray",
                                ExitBehavior::Tray,
                                self.preferences.exit_behavior,
                                p,
                                cx,
                            ))
                            .child(exit_button(
                                "Exit WinBattery",
                                ExitBehavior::Exit,
                                self.preferences.exit_behavior,
                                p,
                                cx,
                            )),
                    ),
            ),
        );

        cards.push(
            card(p).child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(txt("WinBattery", 14, p.text).font_weight(FontWeight::MEDIUM))
                    .child(txt(
                        "Provider support and write capability are reported by the service.",
                        11,
                        p.muted,
                    ))
                    .child(txt(
                        "The service writes firmware as LocalSystem. The app never does.",
                        11,
                        p.muted,
                    )),
            ),
        );

        div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(m.gap))
            .w_full()
            .child(page_title(
                "Settings",
                "Firmware behavior, diagnostics, and recovery.",
                p,
            ))
            .child(flow(cards, m.columns, m.gap))
    }
}

impl Render for WinBattery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Dev capture seam: the verification harness pins the appearance so a
        // dark and a light render are both reproducible regardless of the OS
        // setting. Unset in production, where the OS appearance decides.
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

        // The client rect is the authority. The cached viewport is only as
        // fresh as the last resize GPUI was told about, and a DPI transition
        // applied by Windows resizes the window behind that cache: the page
        // then laid out at the old width while the window had grown, and the
        // uncovered band composited as transparent because the swap chain
        // carries premultiplied alpha — the desktop showed through the edge.
        let scale = window.scale_factor();
        let (root_w, root_h) = match client_size(window) {
            Some((w, h)) => (w / scale, h / scale),
            None => {
                let viewport = window.viewport_size();
                (f32::from(viewport.width), f32::from(viewport.height))
            }
        };
        let mut m = Metrics::new(root_w, root_h);
        if !self.focus_seeded {
            self.focus_seeded = true;
            let focus = self.focus.clone();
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
        if page == Page::Settings {
            m.columns = if m.content >= 900.0 { 2 } else { 1 };
        }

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
            .bg(rgba(if page == Page::Home {
                home_palette(p).bg
            } else {
                p.bg
            }))
            .line_height(gpui::relative(1.2))
            .text_color(rgba(p.text))
            .font_family("Stack Sans Headline")
            .child(self.sidebar(&m, home_palette(p), cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(self.titlebar(home_palette(p), &m))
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
                                    // A scroll box lays its child out in a row by
                                    // default, which sizes the page to its content
                                    // instead of the window; the column makes the
                                    // cards fit the pane.
                                    .flex()
                                    .flex_col()
                                    .items_start()
                                    .py(px(m.gutter))
                                    .child(
                                        // The gutter lives on the content, not on the
                                        // scroll box: padding on a scroll container is
                                        // not subtracted from its child's width, and the
                                        // cards would run off the right edge.
                                        // The pane is measured from the window and
                                        // given an exact width: a stretched child keeps
                                        // its unpadded width here and would push the
                                        // right gutter off the glass.
                                        div()
                                            .flex_shrink_0()
                                            .w(px(m.content))
                                            .mx(px(m.gutter))
                                            .child(match page {
                                                Page::Home => self
                                                    .home(&m, home_palette(p), window, cx)
                                                    .into_any_element(),
                                                Page::Settings => {
                                                    self.settings(&m, p, cx).into_any_element()
                                                }
                                            }),
                                    ),
                            )
                            .when(page == Page::Settings || home_overflow, |this| {
                                this.children(scroll_thumb(&self.scroll, p))
                            }),
                    ),
            )
            .child(self.notification_overlay(
                root_w,
                root_h,
                if page == Page::Home {
                    home_palette(p)
                } else {
                    p
                },
                window,
                cx,
            ));
        startup_loading::handoff(self, home, root_w, root_h, p, window, cx)
    }
}

/// Tab order for the frame being built: numbers are handed out in build order,
/// so Tab walks the page the way it reads instead of the order the trees mount.
static TAB_STOP: AtomicIsize = AtomicIsize::new(0);

fn next_tab() -> isize {
    TAB_STOP.fetch_add(1, Ordering::Relaxed)
}

/// Enter and Space both press a focused control, as on every Windows surface.
fn activation_key(key: &str) -> bool {
    key == "enter" || key == "space"
}

/// One handler for the mouse and the keyboard. A control that only answers a
/// click is not reachable without one.
/// What a control does when it is pressed, by pointer or by key.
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
    let on_click = action.clone();
    button
        .on_click(cx.listener(move |this, _, _, cx| on_click(this, cx)))
        .on_key_down(
            cx.listener(move |this, event: &gpui::KeyDownEvent, _window, cx| {
                if activation_key(&event.keystroke.key) {
                    action(this, cx);
                }
            }),
        )
}

/// The window classes the page answers to, measured from the window in logical
/// pixels so the same build reads correctly at every DPI.
///
/// Two Figma frames are the anchors: 1920x1024 expanded and 980x560 with the
/// 66px icon rail. The composition keeps its four cards at both ends; nothing
/// stacks, and the page never needs vertical scrolling to show them.
struct Metrics {
    stacked: bool,
    height: f32,
    sidebar: f32,
    rail: bool,
    gutter: f32,
    content: f32,
    columns: usize,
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
        // Width alone decides the shape: a wide but short client keeps the
        // two-row grid, whose card height already shrinks to fit the height.
        // Stacking on height as well turned a 1688 x 693 client at 125% into
        // a single stretched column even though both rows fit side by side.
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
        let columns = if content >= 900.0 { 2 } else { 1 };
        let span = ((content - 874.0) / (1580.0 - 874.0)).clamp(0.0, 1.0);
        let gap = 6.0 + 6.0 * span;
        let health_width = 177.35 + (380.0 - 177.35) * span;
        // The drawn caption scales with the same density as the cards: the
        // Figma 62/38/18 geometry at the reference size, smaller at the
        // compact class instead of one fixed size at every window size.
        let density =
            (((height - gutter * 2.0 - gap) / 2.0 - 220.0) / (394.4 - 220.0)).clamp(0.0, 1.0);
        let caption_button = 30.0 + 8.0 * density;
        let caption_glyph = 14.0 + 4.0 * density;
        let caption_pad = 8.0 + 4.0 * density;
        let caption_gap = 6.0 + 4.0 * density;
        let caption_radius = 6.0 + 2.0 * density;
        let titlebar = caption_button + caption_pad * 2.0;
        // Two rows share the height left after the custom titlebar: the old
        // budget assumed the OS caption sat outside the client, but the drawn
        // one takes its scaled height of it and the content must not clip.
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
            columns,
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
        .font_family("Stack Sans Headline")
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

/// Lays cards out in rows of `columns`, each card sharing the row evenly. A lone
/// card keeps the full measure instead of leaving a hole at the end.
fn flow(children: Vec<Div>, columns: usize, gap: f32) -> Div {
    if columns < 2 {
        return div()
            .flex()
            .flex_col()
            .gap(px(gap))
            .w_full()
            .children(children);
    }
    let mut rows: Vec<Div> = Vec::new();
    let mut children = children.into_iter();
    while let Some(first) = children.next() {
        let second = children.next();
        // Each cell is itself a flex container, so the card stretches to the
        // row height: two cards in a row read as one band, not as two sizes.
        let mut row = div().flex().w_full().gap(px(gap));
        row = row.child(div().flex().flex_1().min_w_0().child(first));
        if let Some(second) = second {
            row = row.child(div().flex().flex_1().min_w_0().child(second));
        }
        rows.push(row);
    }
    div().flex().flex_col().gap(px(gap)).w_full().children(rows)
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
        .font_family("IBM Plex Mono")
        .whitespace_nowrap()
        .line_height(px(size as f32 * 1.2))
}

fn icon(path: &'static str, size: f32) -> gpui::Img {
    img(path).w(px(size)).h(px(size)).flex_shrink_0()
}

/// One titlebar control: at the reference size a 38 px hitbox carrying the
/// supplied 18 px glyph (scaled by Metrics below it). The whole box is a
/// window control area, so the OS hit test still answers Min/Max/Close for
/// Snap and the window menu.
///
/// The click itself is run by the app, not left to GPUI's native-button
/// recording: the focusable root calls `prevent_default` on mouse-down, and
/// GPUI 0.2.2 then treats the NC input as handled and never records which
/// caption button was pressed — hit tests answered 8/9/20 while real clicks
/// did nothing. `caption_command` posts the same native command instead.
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
        // The glyph stays the supplied grey (Figma bakes it into the SVG); only
        // the box answers hover and press.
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

/// Run the native command a caption button stands for. Close posts the same
/// WM_CLOSE the system menu sends, so the owner's close preference (hide to
/// tray or exit) is applied once by the window's close hook.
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
    // `p.surface` is the neutral token: an outline pill on the card, muted text,
    // no accent fill (the charge status must not read as "held" by colour).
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

/// The basename without its ".exe" suffix, for the row's primary label. A
/// pure display transform of the measured identity, never an invented name.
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

/// A single letter for the app chip, used only when the shell cannot supply the
/// executable's real icon. The row carries the exe basename, so the initial is
/// a derived, honest stand-in rather than fabricated artwork.
fn monogram(name: &str) -> String {
    name.chars()
        .find(|c| c.is_alphanumeric())
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

/// The leading chip on an App Usage row: the app's own icon, extracted from its
/// executable, when the shell can supply one — otherwise a monogram of its
/// measured basename. Extraction is cached by path and never invents a bitmap.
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

/// The right-hand value on a row: this app's share of measured activity, as a
/// percentage. It is an estimate (CPU attribution), so the card always shows
/// "Estimated" and never calls a row measured energy.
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
                            // Neutral outline, no accent fill: no status colour
                            // may imply the charge stopped. The bar keeps its
                            // fill; only the pill stays quiet.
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
        .font_family("IBM Plex Mono")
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

/// Relative time coordinates, not equally spaced samples. Gaps remain gaps.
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

/// The measured point under the pointer, or nothing when the pointer is over a
/// gap. The distance is in normalized plot units, so the threshold is a few
/// pixels at every card width.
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

/// Keeps a hover pill inside the card it explains, at any card width. A pill
/// wider than the card sits at the left edge rather than pushing past it.
fn clamped_pill_left(center: f32, pill_width: f32, inner: f32) -> f32 {
    (center - pill_width / 2.0).clamp(0.0, (inner - pill_width).max(0.0))
}

/// A recorded day keeps full accent until a sibling is hovered; then the
/// siblings recede. An unrecorded day stays dim in every state.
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

fn windows_word(code: Option<u16>, ac_online: bool) -> &'static str {
    match code {
        Some(1) => "on battery",
        Some(2) => "AC connected, not charging",
        Some(3) => "fully charged",
        Some(4) => "low battery",
        Some(5) => "critical battery",
        Some(6..=9) => "charging",
        Some(11) => "partially charged",
        _ => {
            if ac_online {
                "AC connected"
            } else {
                "no reading"
            }
        }
    }
}

fn trend_line(report: &ChargingReport) -> String {
    match report.trend_percent_per_hour {
        Some(value) if report.window_ms > 0 => {
            format!("{value:+.1}%/h over {}s", report.window_ms / 1000)
        }
        _ => "measuring".to_string(),
    }
}

/// The one line that explains a contradiction: which signal still says charge.
fn contradiction_line(report: &ChargingReport) -> String {
    let detail = report
        .evidence
        .iter()
        .find_map(|signal| match signal {
            Signal::CapacityRising { percent_per_hour } => {
                Some(format!("capacity rising {percent_per_hour:+.1}%/h"))
            }
            Signal::FirmwareCharging => Some("firmware still reports charging".to_string()),
            Signal::WindowsCharging { .. } => Some("Windows still reports charging".to_string()),
            _ => None,
        })
        .unwrap_or_else(|| "still charging".to_string());
    format!("Held, but {detail}")
}

/// The rate card: what the pack is actually doing over the last quarter hour.
/// The line is drawn from measurements only; a minute the service was not
/// running stays blank instead of being bridged.
fn bios_card(status: &StatusSnapshot, busy: bool, p: Palette, cx: &mut Context<WinBattery>) -> Div {
    let feature = status.bios_features.first();
    let blocked = bios_controls::write_block(status);

    card(p).child(
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        txt("Firmware charge features", 14, p.text).font_weight(FontWeight::MEDIUM),
                    )
                    .child(match feature {
                        Some(feature) if !feature.enabled_known => chip("Unreadable", p.muted),
                        Some(feature) if feature.enabled => chip("Enabled", p.muted),
                        Some(_) => chip("Disabled", p.muted),
                        None if blocked.is_some() => chip("Observation only", p.warning),
                        None => chip("None detected", p.muted),
                    }),
            )
            .child(match feature {
                Some(feature) => div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(txt(feature.name.clone(), 13, p.text))
                            .when_some(feature.status.clone(), |this, status| {
                                this.child(chip(status, p.warning))
                            }),
                    )
                    .child(txt(
                        "HP's own battery care, reported for context. WinBattery does not rely on it to hold your limit.",
                        11,
                        p.muted,
                    )),
                None => txt(
                    "No OEM charge feature detected. This does not establish firmware write support.",
                    11,
                    p.muted,
                ),
            })
            .child(txt("Charge control", 11, p.muted))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    // Two states, because there are two behaviors: the service
                    // either writes the limit or it does not. A stored
                    // "automatic" file still reads as enforcement, which is what
                    // it now means.
                    .child(policy_button(
                        "Enforce limit",
                        BiosPolicy::Always,
                        if status.policy == BiosPolicy::MonitorOnly {
                            BiosPolicy::MonitorOnly
                        } else {
                            BiosPolicy::Always
                        },
                        p,
                        cx,
                        busy || status.provider.is_none()
                            || status.provider_error.is_some()
                            || matches!(status.conflict, ConflictState::Degraded { .. }),
                    ))
                    .child(policy_button(
                        "Monitor only",
                        BiosPolicy::MonitorOnly,
                        status.policy,
                        p,
                        cx,
                        busy,
                    )),
            )
            .when_some(blocked.clone(), |this, reason| this.child(txt(reason, 11, p.warning)))
            .when(bios_controls::retry_available(status), |this| {
                this.child(txt(
                    "Retry checks firmware, then explicitly re-authorizes pending writes. No writes retry automatically.",
                    11,
                    p.warning,
                ))
                .child(secondary_button("Retry pending writes", p, cx, busy, |this, cx| {
                    this.retry_firmware(cx)
                }))
            })
            // What the selected mode actually does, in one line: the labels
            // alone cannot carry the difference.
            .child(txt(
                match status.policy {
                    BiosPolicy::MonitorOnly => {
                        "WinBattery reports only; nothing is written to the firmware."
                    }
                    BiosPolicy::Automatic | BiosPolicy::Always => {
                        "Enforcement is requested; only service read-back confirms whether it is applied."
                    }
                },
                11,
                p.muted,
            )),
    )
}

fn mutation_feedback(outcome: &MutationOutcome) -> (&'static str, notifications::Severity, String) {
    use winbattery_core::ipc::MutationStep;
    let name = |step| match step {
        MutationStep::NotAttempted => "Not attempted",
        MutationStep::Succeeded => "Succeeded",
        MutationStep::Failed => "Failed",
        MutationStep::Unknown => "Unknown",
    };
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
            outcome.firmware == MutationStep::Succeeded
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

fn chip(label: impl Into<SharedString>, color: u32) -> Div {
    div()
        .px(px(8.0))
        .py(px(2.0))
        .rounded_full()
        .bg(rgba((color & 0xFFFF_FF00) | 0x1F))
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(rgba(color))
        .child(label.into())
}

fn status_row(label: impl Into<SharedString>, value: String, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .py(px(3.0))
        .child(txt(label, 11, p.muted))
        .child(txt(value, 11, p.text))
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
        // One pixel less padding than the design, because the reserved hairline
        // owns that pixel: the button keeps its size and the ring costs nothing.
        .px(px(13.0))
        .py(px(6.0))
        .rounded(px(6.0))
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

fn secondary_button(
    label: &'static str,
    p: Palette,
    cx: &mut Context<WinBattery>,
    disabled: bool,
    action: impl Fn(&mut WinBattery, &mut Context<WinBattery>) + 'static,
) -> Stateful<Div> {
    let button = div()
        .id(ElementId::Name(SharedString::from(format!(
            "secondary-{label}"
        ))))
        .px(px(14.0))
        .py(px(7.0))
        .rounded(px(6.0))
        .tab_index(next_tab())
        .bg(rgba(p.surface))
        .border_1()
        .border_color(rgba(p.border))
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .child(label);

    if disabled {
        return button.text_color(rgba(p.muted)).opacity(0.6);
    }

    activate(
        button
            .text_color(rgba(p.text))
            .cursor_pointer()
            .map(|button| focus_ring(button, p))
            .hover(move |style| style.bg(rgba(p.surface_hover))),
        cx,
        Rc::new(action),
    )
}

fn policy_button(
    label: &'static str,
    value: BiosPolicy,
    current: BiosPolicy,
    p: Palette,
    cx: &mut Context<WinBattery>,
    disabled: bool,
) -> Stateful<Div> {
    let selected = value == current;

    let button = div()
        .id(ElementId::Name(SharedString::from(format!(
            "policy-{label}"
        ))))
        .tab_index(next_tab())
        .px(px(12.0))
        .py(px(6.0))
        .rounded(px(6.0))
        // The hairline is reserved in every state, so the focus ring costs no
        // layout: it only recolours an edge that is already there.
        .border_1()
        .border_color(rgba(if selected { p.accent } else { p.border }))
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .child(label);

    if disabled {
        return button
            .bg(rgba(if selected { p.accent } else { p.surface }))
            .text_color(rgba(if selected { p.accent_text } else { p.muted }))
            .opacity(0.6);
    }

    activate(
        button
            .cursor_pointer()
            .map(|button| focus_ring(button, p))
            .when(selected, |this| {
                this.bg(rgba(p.accent)).text_color(rgba(p.accent_text))
            })
            .when(!selected, |this| {
                this.bg(rgba(p.surface))
                    .text_color(rgba(p.text))
                    .hover(move |style| style.bg(rgba(p.surface_hover)))
            }),
        cx,
        Rc::new(move |this: &mut WinBattery, cx: &mut Context<WinBattery>| {
            this.set_policy(value, cx);
        }),
    )
}

fn exit_button(
    label: &'static str,
    value: ExitBehavior,
    current: ExitBehavior,
    p: Palette,
    cx: &mut Context<WinBattery>,
) -> Stateful<Div> {
    let selected = value == current;

    activate(
        div()
            .id(ElementId::Name(SharedString::from(format!("exit-{label}"))))
            .tab_index(next_tab())
            .px(px(12.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgba(if selected { p.accent } else { p.border }))
            .text_size(px(12.0))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .map(|button| focus_ring(button, p))
            .when(selected, |this| {
                this.bg(rgba(p.accent)).text_color(rgba(p.accent_text))
            })
            .when(!selected, |this| {
                this.bg(rgba(p.surface))
                    .text_color(rgba(p.text))
                    .hover(move |style| style.bg(rgba(p.surface_hover)))
            })
            .child(label),
        cx,
        Rc::new(move |this: &mut WinBattery, cx: &mut Context<WinBattery>| {
            this.set_exit_behavior(value, cx);
        }),
    )
}

fn policy_name(policy: BiosPolicy) -> &'static str {
    match policy {
        BiosPolicy::Automatic => "Automatic",
        BiosPolicy::Always => "Always",
        BiosPolicy::MonitorOnly => "Monitor only",
    }
}

fn effective_name(status: &StatusSnapshot) -> &'static str {
    if !status.reading_is_current(winbattery_core::now_ms()) {
        return "Unverified";
    }
    match status.effective {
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

/// The client area the window really has, in physical pixels. The OS answers
/// this from the window itself, so it cannot lag behind a resize the way a
/// cached layout size can.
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

/// The GPUI window's native handle, for the shell calls GPUI does not wrap.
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

/// The thumb is the muted text colour at a third opacity. Palette colours are
/// 0xRRGGBBAA; building this in ARGB order turned the thumb teal.
fn scroll_thumb_color(muted: u32) -> u32 {
    (muted & 0xFFFF_FF00) | 0x59
}

/// A thin thumb at the right edge while the page is taller than the pane.
/// Without it the wheel still works, but the page reads as if it ended.
fn scroll_thumb(scroll: &ScrollHandle, p: Palette) -> Option<Div> {
    let max = f32::from(scroll.max_offset().height);
    if max <= 1.0 {
        return None;
    }
    let track = f32::from(scroll.bounds().size.height);
    if track <= 0.0 {
        return None;
    }
    // The thumb is as long as the visible share of the page, never shorter than
    // a target the eye can follow.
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
    // Declare per-monitor awareness before any DPI is read. Started from a
    // DPI-unaware parent the process begins virtualised at 96 dpi, Windows
    // then delivers WM_DPICHANGED and resizes the window by the ratio, so the
    // class it was given opens a quarter larger on a 125% display. The call
    // fails harmlessly when the manifest already set awareness.
    unsafe {
        use windows::Win32::UI::HiDpi::{
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
            SetThreadDpiAwarenessContext,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // A child inherits its parent's awareness at start, and that already
        // counts as set, so the process call is refused when the app was
        // launched from a DPI-unaware shell. The thread context is always
        // settable, and the window is created on this thread: without it a
        // launch from a script opened the class at 96 dpi, one scale too
        // small and blurry.
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // One window per session. This is checked before elevation so a second
    // double-click does not raise a UAC prompt for a window that already exists.
    if !single::claim() {
        crate::log::warn(
            "app.duplicate_instance",
            "another WinBattery window already owns this session; activating it and exiting",
        );
        tray::activate_existing();
        return;
    }

    // The app installs and starts a LocalSystem service, so it has to hold
    // administrator rights before anything else happens. A non-elevated launch
    // hands off to an elevated copy of itself and exits — and lets go of the
    // claim first, because that copy starts while this one is still alive.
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
            // Bounds are logical: GPUI multiplies by the display scale itself.
            // Pre-scaling them opened the window a quarter larger than its class
            // at 125%, which put a 980-wide design into a 1225-wide window and
            // left the extra band unpainted.
            let bounds = Bounds::centered(None, size(px(980.0), px(560.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(980.0), px(560.0))),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some("WinBattery".into()),
                        // The system caption is hidden so the app draws its own
                        // (Figma 88:225); the shell control areas are painted
                        // hitboxes, so drag, minimize, maximize and close still
                        // answer their native hit test codes.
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
                    // The title-bar close button defers to the owner's choice: the
                    // window hides and the icon keeps the app reachable.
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
                    // A second window exists only for verification; it stays out
                    // of the shell so the owner's icon is never replaced.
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
mod palette_tests {
    #[test]
    fn home_wake_keeps_usage_and_day_progress_when_order_changes() {
        use std::time::{Duration, Instant};
        let now = winbattery_core::now_ms();
        let clock = Instant::now();
        let mut status = home_snapshot();
        status.updated_at_ms = now;
        status.state.as_mut().unwrap().read_at_ms = now;
        status.app_usage = winbattery_core::appusage::attribute(
            vec![("chrome.exe".into(), 700), ("game.exe".into(), 300)],
            &std::collections::HashMap::new(),
            2000.0,
            3_600_000,
        );
        let day = |name: &str, max| winbattery_core::history::DayBucket {
            day: name.into(),
            max,
            samples: 1,
            charged: 0.0,
            discharged: 0.0,
            ac_ms: 0,
            bat_ms: 0,
            min: 0,
        };
        status.history = vec![day("2026-12-11", 80), day("2026-12-12", 90)];
        status.record.state = winbattery_core::ipc::RecordState::Sealed;
        let mut values = super::HomeValues::default();
        let entrance =
            super::motion::Entrance::new(clock, clock + Duration::from_millis(700), false);
        let before = values.sample(&status, entrance);
        assert!(
            before
                .routine
                .iter()
                .all(|value| *value > 0.0 && *value < 80.0)
        );
        status.app_usage.rows.swap(0, 1);
        status.history.swap(0, 1);
        let reordered = values.sample(&status, entrance);
        assert_eq!(reordered.usage, vec![before.usage[1], before.usage[0]]);
        assert_eq!(
            reordered.routine,
            vec![before.routine[1], before.routine[0]]
        );
        status.state.as_mut().unwrap().read_at_ms = 1;
        status.updated_at_ms = 1;
        assert_eq!(values.sample(&status, entrance).battery, None);
        status.app_usage.rows.clear();
        status.record.state = winbattery_core::ipc::RecordState::Absent;
        let missing = values.sample(&status, entrance);
        assert!(missing.usage.is_empty());
        assert_eq!(missing.routine, vec![0.0, 0.0]);
    }

    #[test]
    fn home_presentation_grows_real_values_retargets_and_keeps_unknowns() {
        use super::{HomeValues, motion};
        use std::time::{Duration, Instant};
        let now = winbattery_core::now_ms();
        let clock = Instant::now();
        let mut status = home_snapshot();
        status.updated_at_ms = now;
        status.state.as_mut().unwrap().read_at_ms = now;
        status.health = Some(winbattery_core::health::HealthTelemetry {
            designed_capacity_mwh: Some(40_000),
            full_charge_capacity_mwh: Some(40_000),
            cycles: Some(184),
            read_at_ms: now,
        });
        status.app_usage = winbattery_core::appusage::attribute(
            vec![("chrome.exe".into(), 700), ("game.exe".into(), 300)],
            &std::collections::HashMap::new(),
            2000.0,
            3_600_000,
        );
        let mut values = HomeValues::default();
        let entrance = |ms| motion::Entrance::new(clock, clock + Duration::from_millis(ms), false);
        let empty = values.sample(&status, entrance(0));
        assert_eq!(empty.battery, Some(0.0));
        assert_eq!(empty.health, Some(0.0));
        assert_eq!(empty.cycles, Some(0.0));
        assert_eq!(empty.usage, vec![0.0, 0.0]);
        let partial = values.sample(&status, entrance(700));
        assert!(partial.battery.unwrap() > 0.0 && partial.battery.unwrap() < 80.0);
        assert!(partial.health.unwrap() > 0.0 && partial.health.unwrap() < 100.0);
        assert!(partial.cycles.unwrap() > 0.0 && partial.cycles.unwrap() < 184.0);
        status.state.as_mut().unwrap().percent = 90;
        status.app_usage.rows[0].share = 0.8;
        let retarget = values.sample(&status, entrance(700));
        assert_eq!(retarget.battery, partial.battery);
        assert_eq!(retarget.usage, partial.usage);
        let final_values = values.sample(&status, entrance(1800));
        assert_eq!(final_values.battery, Some(90.0));
        assert_eq!(final_values.health, Some(100.0));
        assert_eq!(final_values.cycles, Some(184.0));
        assert_eq!(final_values.usage[0], 0.8);
        let reduced =
            HomeValues::default().sample(&status, motion::Entrance::new(clock, clock, true));
        assert_eq!(reduced.battery, Some(90.0));
        assert_eq!(reduced.health, Some(100.0));
        assert_eq!(reduced.cycles, Some(184.0));
        status.state.as_mut().unwrap().percent_known = false;
        status.health = None;
        let unknown = values.sample(&status, entrance(800));
        assert_eq!(unknown.battery, None);
        assert_eq!(unknown.health, None);
        assert_eq!(unknown.cycles, None);
        assert!(status.state.as_ref().unwrap().percent == 90 && status.band_stop == 80);
    }

    #[test]
    fn app_display_names_preserve_unicode_and_case_insensitive_suffixes() {
        for (name, expected) in [
            ("测试🙂", "测试🙂"),
            ("测试🙂x", "测试🙂x"),
            ("测试.EXE", "测试"),
            ("🙂.exe", "🙂"),
            ("app.ExE", "app"),
            (".exe", ""),
            ("é", "é"),
            ("", ""),
        ] {
            assert_eq!(super::app_display_name(name), expected);
        }
    }

    #[test]
    fn inline_notice_budget_never_changes_the_home_layout_mode() {
        let m = super::Metrics::grid(980.0, 500.0);
        assert!(!m.stacked);
        assert!(m.health_width < m.content);
        assert!(m.card_height * 2.0 + m.caption_height + m.gutter * 2.0 + m.gap <= 500.01);
    }

    #[test]
    fn high_zoom_cards_fit_the_available_column_without_horizontal_scroll() {
        for scale in [1.25, 1.5, 1.75, 2.0] {
            let width = 980.0 / scale;
            let m = super::Metrics::new(width, 560.0 / scale);
            assert!((m.content + m.sidebar + m.gutter * 2.0 - width).abs() < 0.01);
            assert_eq!(m.health_width, m.content);
            assert_eq!(m.app_usage_width(), m.content);
            assert_eq!(m.lower_card_width(), m.content);
            assert!(m.card_height >= 267.0);
            assert!(m.display_size() >= super::Metrics::new(980.0, 560.0).display_size());
        }
    }

    #[test]
    fn app_usage_rows_show_share_and_a_derived_identity() {
        use winbattery_core::appusage::attribute;
        let usage = attribute(
            vec![("chrome.exe".into(), 700), ("game.exe".into(), 300)],
            &std::collections::HashMap::new(),
            2000.0,
            3_600_000,
        );
        let row = &usage.rows[0];
        assert_eq!(row.name, "chrome.exe");
        // The primary label is the exe basename; the chip falls back to its
        // initial only when the shell cannot supply the app's real icon. Both
        // are derived from the measured identity, never an invented name.
        assert_eq!(super::app_display_name(&row.name), "chrome");
        assert_eq!(super::monogram(&row.name), "C");
        // The right-hand value is the attribution share as a percentage.
        assert_eq!(super::app_usage_percent(row), "70%");
        assert_eq!(super::app_usage_percent(&usage.rows[1]), "30%");
        // A name without an .exe suffix is passed through untouched.
        assert_eq!(super::app_display_name("svchost"), "svchost");
        assert_eq!(super::monogram("svchost"), "S");
    }

    #[test]
    fn app_usage_caption_states_are_honest() {
        assert_eq!(super::app_usage_caption(true), "Collecting app activity");
        assert_eq!(
            super::app_usage_caption(false),
            "Battery reading unavailable"
        );
    }

    #[test]
    fn lower_home_row_follows_final_design_proportions() {
        for width in [980.0, 1366.0, 1920.0] {
            let m = super::Metrics::new(width, 560.0);
            assert!(
                (m.app_usage_width() + m.lower_card_width() * 2.0 + m.gap * 2.0 - m.content).abs()
                    < 0.001
            );
            assert!((m.app_usage_width() / m.lower_card_width() - 496.0 / 530.0).abs() < 0.001);
        }
    }

    #[test]
    fn battery_power_label_uses_measured_watts_not_a_placeholder() {
        let mut status = home_snapshot();
        let now = status.updated_at_ms;
        let state = status.state.as_mut().unwrap();
        state.charge_rate_mw = Some(25_600);
        state.charging = true;
        state.discharging = false;
        assert_eq!(super::battery_power_label(&status, now), "on AC . 25.6 W");
        status.state.as_mut().unwrap().charge_rate_mw = Some(0);
        assert_eq!(super::battery_power_label(&status, now), "on AC . 0 W");
        status.state.as_mut().unwrap().charge_rate_mw = None;
        assert_eq!(super::battery_power_label(&status, now), "on AC . — W");
        let state = status.state.as_mut().unwrap();
        state.ac_online = false;
        state.charging = false;
        state.discharging = true;
        state.charge_rate_mw = Some(-18_200);
        assert_eq!(
            super::battery_power_label(&status, now),
            "on battery . -18.2 W"
        );
        assert_eq!(
            super::battery_power_label(&status, now + 15_001),
            "Unknown power . — W"
        );
        status.state.as_mut().unwrap().charge_rate_mw = Some(i32::MIN);
        assert_eq!(super::battery_power_label(&status, now), "on battery . — W");
        status.state.as_mut().unwrap().read_at_ms -= 1;
        assert_eq!(
            super::battery_power_label(&status, now),
            "Unknown power . — W"
        );
        status.state = None;
        assert_eq!(
            super::battery_power_label(&status, now),
            "Unknown power . — W"
        );
    }

    #[test]
    fn mutation_feedback_preserves_unknown_steps_without_success_claims() {
        use winbattery_core::ipc::MutationStep;
        let mut outcome = super::bios_controls::unknown_outcome("Read-back unavailable".into());
        let feedback = super::mutation_feedback(&outcome);
        assert_eq!(feedback.0, "Change needs attention");
        assert_eq!(feedback.1, super::notifications::Severity::Error);
        assert!(feedback.2.contains("Persistence: Unknown"));
        assert!(feedback.2.contains("Read-back: Unknown"));
        outcome.completed = true;
        outcome.persistence = MutationStep::Succeeded;
        outcome.firmware = MutationStep::NotAttempted;
        outcome.read_back = MutationStep::NotAttempted;
        let feedback = super::mutation_feedback(&outcome);
        assert_eq!(feedback.0, "Change needs attention");
        assert_eq!(feedback.1, super::notifications::Severity::Error);
        assert!(feedback.2.contains("Firmware: Not attempted"));
    }

    #[test]
    fn success_requires_the_steps_owned_by_the_requested_action() {
        use winbattery_core::ipc::{MutationStep, Request};
        let mut outcome = super::bios_controls::unknown_outcome("test".into());
        outcome.completed = true;
        outcome.code = None;
        outcome.persistence = MutationStep::NotAttempted;
        outcome.firmware = MutationStep::NotAttempted;
        outcome.read_back = MutationStep::NotAttempted;
        assert!(!super::mutation_confirmed(
            &outcome,
            &Request::SetBand { stop: 85 }
        ));
        assert!(!super::mutation_confirmed(&outcome, &Request::RestoreAuto));
        outcome.persistence = MutationStep::Succeeded;
        assert!(super::mutation_confirmed(
            &outcome,
            &Request::SetBand { stop: 85 }
        ));
        outcome.firmware = MutationStep::Succeeded;
        assert!(!super::mutation_confirmed(
            &outcome,
            &Request::SetBand { stop: 85 }
        ));
        outcome.read_back = MutationStep::Succeeded;
        assert!(super::mutation_confirmed(&outcome, &Request::RestoreAuto));
    }

    #[test]
    fn history_incident_routes_to_actionable_popup() {
        let mut status = home_snapshot();
        let history = |status: &super::StatusSnapshot| {
            super::notifications::status_conditions(status)
                .into_iter()
                .find(|(topic, _, _)| *topic == super::notifications::Topic::History)
                .unwrap()
        };
        assert!(history(&status).1.is_none());
        status.record.incident_at_ms = 1;
        let (_, body, action) = history(&status);
        assert!(body.unwrap().contains("History changed"));
        assert_eq!(action, Some(super::notifications::NoticeAction::Settings));
    }

    #[test]
    fn health_display_keeps_partial_stale_and_above_full_evidence_honest() {
        use winbattery_core::health::{HealthTelemetry, MAX_AGE_MS};
        let mut snapshot = home_snapshot();
        assert_eq!(super::health_values(&snapshot, 1_000), (None, None));
        snapshot.health = Some(HealthTelemetry {
            designed_capacity_mwh: Some(40_000),
            full_charge_capacity_mwh: Some(44_000),
            cycles: Some(181),
            read_at_ms: 1_000,
        });
        assert_eq!(
            super::health_values(&snapshot, 1_000),
            (Some(110), Some(181))
        );
        assert_eq!(
            super::health_values(&snapshot, 1_001 + MAX_AGE_MS),
            (None, None)
        );
        assert_eq!(super::health_values(&snapshot, 999), (None, None));
        snapshot.health.as_mut().unwrap().designed_capacity_mwh = None;
        assert_eq!(super::health_values(&snapshot, 1_000), (None, Some(181)));
        snapshot.health.as_mut().unwrap().cycles = Some(0);
        assert_eq!(super::health_values(&snapshot, 1_000), (None, None));
        snapshot.health.as_mut().unwrap().designed_capacity_mwh = Some(40_000);
        snapshot.health.as_mut().unwrap().cycles = Some(u32::MAX);
        assert_eq!(super::health_values(&snapshot, 1_000), (Some(110), None));
    }

    #[test]
    fn health_shades_keep_approved_bands_and_reference_anchors() {
        use super::{health_color, health_segments};
        assert_eq!(health_color(10), 0xDA0000FF);
        assert_eq!(health_color(50), 0xCE9700FF);
        assert_eq!(health_color(100), 0x0060CEFF);
        for percent in 0..=100 {
            let color = health_color(percent);
            assert_eq!(color & 0xFF, 0xFF);
            match percent {
                0..=20 => assert_eq!(color & 0x00FFFF00, 0),
                21..=80 => {
                    assert_eq!(color & 0x0000FF00, 0);
                    assert!(color >> 24 > (color >> 16) & 0xFF);
                    assert!((color >> 16) & 0xFF > 0);
                }
                _ => {
                    assert_eq!(color >> 24, 0);
                    assert!((color >> 8) & 0xFF > (color >> 16) & 0xFF);
                }
            }
            if ![0, 21, 81].contains(&percent) {
                assert!(color >= health_color(percent - 1));
            }
        }
        assert_ne!(health_color(0), health_color(20));
        assert_ne!(health_color(21), health_color(80));
        assert_ne!(health_color(81), health_color(100));
        assert_eq!(health_segments(0), 0);
        assert_eq!(health_segments(10), 4);
        assert_eq!(health_segments(50), 19);
        assert_eq!(health_segments(100), 37);
        assert_eq!(health_segments(120), 37);
    }

    #[test]
    fn graph_columns_align_bars_labels_and_nearest_hit_regions() {
        for count in 1..=7 {
            let plot = 714.0;
            let bar = 35.0;
            let mut previous_right = 0.0;
            for index in 0..count {
                let (center, left, right) = super::graph_column(plot, bar, count, index);
                assert!((left - previous_right).abs() < 0.001);
                assert!(left <= center && center <= right);
                if index == 0 && count > 1 {
                    assert_eq!(center, bar / 2.0);
                }
                if index == count - 1 && count > 1 {
                    assert_eq!(center, plot - bar / 2.0);
                }
                previous_right = right;
            }
            assert_eq!(previous_right, plot);
        }
        assert_eq!(super::full_weekday("2026-12-02"), "wednesday");
        assert_eq!(super::full_weekday("invalid"), "—");
    }

    fn home_snapshot() -> super::StatusSnapshot {
        serde_json::from_value(serde_json::json!({
            "protocol_version": winbattery_core::ipc::PROTOCOL_VERSION, "service_version": "test", "provider": "fixture",
            "state": {"mode":"inhibit","percent":80,"percent_known":true,"ac_online":true,"charging":false,"discharging":false,"charge_rate_mw":0,"remaining_mwh":48000,"full_charge_mwh":60000,"windows_code":2,"bios":null,"read_at_ms":1000000},
            "band_stop":80,"band_resume":75,"policy":"always","effective":"enforce",
            "conflict":{"state":"clear"},"bios_features":[],"last_error":null,"updated_at_ms":1000000,
            "charging":{"flow":"held","confidence":"high","evidence":[],"trend_percent_per_hour":0.0,"window_ms":180000,"contradicted":false,"trend_gap":false,"windows_code":2,"at_ms":1000000}
        })).unwrap()
    }

    #[test]
    fn home_enforcement_claim_requires_writable_confirmed_state() {
        let mut snapshot = home_snapshot();
        assert_eq!(super::home_status_label(&snapshot, 1000000), "Charged");
        snapshot.provider_error = Some("read-back unavailable".into());
        assert_eq!(super::home_status_label(&snapshot, 1000000), "Monitoring");
        assert!(!super::band_change_allowed(Some(&snapshot), false, 1000000));
        snapshot.provider_error = None;
        snapshot.conflict = winbattery_core::conflict::ConflictState::Degraded {
            since_ms: 999000,
            reason: winbattery_core::conflict::DegradedReason::WriteRejected,
        };
        assert_eq!(super::home_status_label(&snapshot, 1000000), "Degraded");
        snapshot.conflict = winbattery_core::conflict::ConflictState::Clear;
        snapshot.state.as_mut().unwrap().mode = winbattery_core::charge::ChargeMode::Auto;
        assert_eq!(super::home_status_label(&snapshot, 1000000), "Not charging");
        assert!(!super::band_change_allowed(Some(&snapshot), false, 1020000));
        assert!(!super::band_change_allowed(None, false, 1000000));
        assert!(!super::band_change_allowed(Some(&snapshot), true, 1000000));
    }

    #[test]
    fn home_unknown_and_stale_are_not_success() {
        use super::{ChargeFlow, home_charge_label};
        assert_eq!(
            home_charge_label(None, 80, true, false, ChargeFlow::Held, false),
            "Unknown"
        );
        assert_eq!(
            home_charge_label(Some(80), 80, false, false, ChargeFlow::Held, false),
            "Unknown"
        );
        assert_eq!(
            home_charge_label(Some(84), 80, true, false, ChargeFlow::Charging, true),
            "Still charging"
        );
        assert_eq!(
            home_charge_label(Some(80), 80, true, true, ChargeFlow::Held, false),
            "Monitoring"
        );
        assert_eq!(
            home_charge_label(Some(80), 80, true, false, ChargeFlow::Held, false),
            "Charged"
        );
        assert_eq!(
            home_charge_label(Some(100), 80, true, false, ChargeFlow::Held, false),
            "Charged over limit"
        );
        assert_eq!(
            home_charge_label(Some(50), 80, true, false, ChargeFlow::Charging, false),
            "Charging"
        );
    }
    use super::palette;

    #[test]
    fn home_muted_text_meets_contrast_on_each_surface() {
        fn relative_luminance(color: u32) -> f64 {
            let linear = |shift: u32| {
                let channel = ((color >> shift) & 0xFF) as f64 / 255.0;
                if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(24) + 0.7152 * linear(16) + 0.0722 * linear(8)
        }

        for dark in [false, true] {
            let p = super::home_palette(palette(dark));
            assert_eq!(p.muted & 0xFF, 0xFF);
            for (role, background) in [
                ("window", p.bg),
                ("card", p.surface),
                ("hover", p.surface_hover),
                ("pressed", if dark { p.border } else { p.surface_hover }),
            ] {
                assert_eq!(background & 0xFF, 0xFF);
                let foreground = relative_luminance(p.muted);
                let background = relative_luminance(background);
                let ratio =
                    (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05);
                assert!(ratio >= 4.5, "dark={dark} {role}: {ratio:.6}:1");
            }
        }
    }

    #[test]
    fn rate_points_preserve_negative_values_and_break_gaps() {
        use super::{RateSeries, rate_segments};
        use winbattery_core::rate::RatePoint;
        let mut series = RateSeries {
            step_ms: 5000,
            window_ms: 900000,
            points: vec![
                RatePoint {
                    at_ms: 1000000,
                    percent_per_hour: -8.0,
                },
                RatePoint {
                    at_ms: 1005000,
                    percent_per_hour: -7.0,
                },
                RatePoint {
                    at_ms: 1050000,
                    percent_per_hour: 62.8,
                },
            ],
        };
        let segments = rate_segments(&series, 1050000);
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0][0].1, -8.0);
        assert_eq!(segments[1][0].1, 62.8);
        assert!(segments[0][1].0 < segments[1][0].0);
        assert!(rate_segments(&series, 1100000).is_empty());
        assert!(rate_segments(&series, 1040000).is_empty());
        series.points[1].percent_per_hour = f32::NAN;
        assert!(
            rate_segments(&series, 1050000)
                .iter()
                .flatten()
                .all(|(_, value)| value.is_finite())
        );
    }

    #[test]
    fn charging_chart_requires_current_matching_charging_flow() {
        use winbattery_core::rate::RatePoint;
        let mut status = home_snapshot();
        status.rate = super::RateSeries {
            step_ms: 5_000,
            window_ms: 900_000,
            points: vec![
                RatePoint {
                    at_ms: 995_000,
                    percent_per_hour: 12.0,
                },
                RatePoint {
                    at_ms: 1_000_000,
                    percent_per_hour: 12.0,
                },
            ],
        };
        for flow in [
            super::ChargeFlow::Held,
            super::ChargeFlow::Discharging,
            super::ChargeFlow::Idle,
            super::ChargeFlow::Unknown,
        ] {
            status.charging.flow = flow;
            assert_eq!(
                super::charging_rate_empty_state(&status, 1_000_000),
                "no charge detected"
            );
            assert!(
                super::charging_rate_segments(&status, 1_000_000).is_empty(),
                "{flow:?}"
            );
        }
        status.charging.flow = super::ChargeFlow::Charging;
        status.state.as_mut().unwrap().charging = false;
        assert_eq!(
            super::charging_rate_empty_state(&status, 1_000_000),
            "Analyzing Data"
        );
        assert_eq!(super::charging_rate_segments(&status, 1_000_000).len(), 1);
        status.charging.at_ms -= 1;
        assert_eq!(
            super::charging_rate_empty_state(&status, 1_000_000),
            "Rate unavailable"
        );
        assert!(super::charging_rate_segments(&status, 1_000_000).is_empty());
        status.charging.at_ms += 1;
        assert!(super::charging_rate_segments(&status, 1_015_001).is_empty());
        assert!(super::charging_rate_segments(&status, 999_999).is_empty());
        status.last_error = Some("Fixture read failure".into());
        assert!(super::charging_rate_segments(&status, 1_000_000).is_empty());
    }

    #[test]
    fn charging_chart_does_not_expose_isolated_points_as_a_plot() {
        use winbattery_core::rate::RatePoint;
        let mut status = home_snapshot();
        status.charging.flow = super::ChargeFlow::Charging;
        status.rate = super::RateSeries {
            step_ms: 5_000,
            window_ms: 900_000,
            points: vec![RatePoint {
                at_ms: 1_000_000,
                percent_per_hour: 12.0,
            }],
        };
        assert!(super::charging_rate_segments(&status, 1_000_000).is_empty());
        assert_eq!(
            super::charging_rate_empty_state(&status, 1_000_000),
            "Analyzing Data"
        );
        status.rate.points.insert(
            0,
            RatePoint {
                at_ms: 980_000,
                percent_per_hour: 10.0,
            },
        );
        assert!(super::charging_rate_segments(&status, 1_000_000).is_empty());
        assert_eq!(
            super::charging_rate_empty_state(&status, 1_000_000),
            "Analyzing Data"
        );
        status.rate.points[0].at_ms = 995_000;
        assert_eq!(
            super::charging_rate_segments(&status, 1_000_000)[0].len(),
            2
        );
    }

    #[test]
    fn health_gauge_fits_short_wide_notice_row() {
        let m = super::Metrics::new(1920.0, 472.0);
        let footer_height = 32.8;
        let (width, height) = super::health_gauge_size(&m, footer_height);
        let available = m.card_height - (m.card_pad() + 1.0) * 2.0 - m.body_gap() - footer_height;
        assert!(height <= available, "gauge {height} exceeds {available}");
        assert!(width <= m.health_width - (m.card_pad() + 1.0) * 2.0);
        assert!((height / width - 178.799 / 342.0).abs() < 0.0001);
    }

    #[test]
    fn home_density_respects_both_dimensions() {
        let compact = super::Metrics::new(980.0, 560.0);
        let tall = super::Metrics::new(980.0, 1024.0);
        // The scaled custom titlebar sits inside the client, so the short
        // window shrinks its rows instead of clipping them; the tall one
        // still hits the cap and its type ramp.
        assert_eq!(tall.card_height, 267.0);
        assert!((compact.card_height - 241.84).abs() < 0.05);
        assert!(compact.display_size() <= tall.display_size());
        let short = super::Metrics::new(1920.0, 560.0);
        assert!(short.card_height * 2.0 + 12.0 + 20.0 <= 560.01);
        assert!(short.card_height < super::Metrics::new(1920.0, 1024.0).card_height);
        for width in [1213.0, 1214.0, 1215.0] {
            let m = super::Metrics::new(width, 760.0);
            assert!(
                m.content >= 874.0,
                "expanded sidebar must leave the compact content width"
            );
        }
    }

    #[test]
    fn responsive_metrics_follow_the_window() {
        let reference = super::Metrics::new(1920.0, 1024.0);
        assert_eq!(
            (
                reference.sidebar,
                reference.content,
                reference.health_width,
                reference.columns,
                reference.gap,
                reference.card_height,
            ),
            (320.0, 1580.0, 380.0, 2, 12.0, 394.4)
        );
        assert!((reference.rate_chart - 316.2).abs() < 0.001);
        assert!((reference.graph_chart - 291.4).abs() < 0.001);
        assert!((reference.lower_card_width() - 530.0).abs() < 0.001);
        assert!((reference.app_usage_width() - 496.0).abs() < 0.001);

        let laptop = super::Metrics::new(1366.0, 768.0);
        assert!(!laptop.rail);
        assert!(laptop.content >= 874.0);
        assert!(laptop.card_height > super::Metrics::new(980.0, 560.0).card_height);
        assert!(laptop.card_height < reference.card_height);
        assert!(
            laptop.card_height * 2.0 + laptop.gap + laptop.gutter * 2.0 <= 768.0,
            "the two rows must fit the height they were measured from"
        );

        let compact = super::Metrics::new(980.0, 560.0);
        assert_eq!(
            (
                compact.sidebar,
                compact.content,
                compact.columns,
                compact.health_width,
                compact.gap,
            ),
            (86.0, 874.0, 1, 177.35, 6.0)
        );
        assert!((compact.card_height - 241.84).abs() < 0.05);
        assert!(compact.rail);
        assert!((compact.lower_card_width() - 293.6118).abs() < 0.001);

        for width in [820.0, 900.0, 980.0, 1280.0, 1366.0, 1536.0, 1920.0] {
            let metrics = super::Metrics::new(width, 760.0);
            assert!(
                metrics.content + metrics.sidebar + metrics.gutter * 2.0 <= width,
                "content must not force a horizontal overflow at {width}"
            );
            assert!(metrics.lower_card_width() > 0.0);
            assert!(metrics.rate_chart < metrics.card_height);
            assert!(metrics.graph_chart < metrics.card_height);
        }
        assert_eq!(super::weekday("2026-12-04"), "Fri");
        assert_eq!(super::weekday("not a date"), "—");
    }

    #[test]
    fn wide_short_client_keeps_the_two_row_home() {
        // Reported: a 1688 x 693 client at 125% interface scale is
        // 1350.4 x 554.4 app units. The height is below the old 560
        // threshold, but the width fits both rows, so stacking there
        // stretched every card into one column.
        let wide_short = super::Metrics::new(1350.4, 554.4);
        assert!(!wide_short.stacked);
        assert!(wide_short.content >= 874.0);
        assert!(
            wide_short.card_height * 2.0
                + wide_short.caption_height
                + wide_short.gutter * 2.0
                + wide_short.gap
                <= 554.41
        );
        // Only a genuinely narrow client stacks.
        assert!(super::Metrics::new(900.0, 900.0).stacked);
        assert!(super::Metrics::new(844.0, 346.5).stacked);
    }

    #[test]
    fn caption_scales_with_the_window() {
        // Figma 88:225 geometry at the reference size.
        let reference = super::Metrics::new(1920.0, 1024.0);
        assert_eq!(
            (
                reference.caption_height,
                reference.caption_button,
                reference.caption_glyph,
                reference.caption_pad,
                reference.caption_gap,
            ),
            (62.0, 38.0, 18.0, 12.0, 10.0)
        );
        // Smaller at the compact class, between the two at laptop size.
        let compact = super::Metrics::new(980.0, 560.0);
        assert!(compact.caption_height < reference.caption_height);
        assert!(compact.caption_button < reference.caption_button);
        assert!(compact.caption_glyph < reference.caption_glyph);
        assert!(compact.caption_pad < reference.caption_pad);
        assert!((compact.caption_button - 32.16).abs() < 0.05);
        let laptop = super::Metrics::new(1366.0, 768.0);
        assert!(laptop.caption_button > compact.caption_button);
        assert!(laptop.caption_button < reference.caption_button);
        // The two rows plus caption, gap and gutters fit the measured height.
        let used =
            compact.card_height * 2.0 + compact.caption_height + compact.gap + compact.gutter * 2.0;
        assert!(used <= 560.01, "rows use {used} of 560");
    }

    #[test]
    fn rate_hover_snaps_only_to_a_measured_point() {
        use super::nearest_rate_point;
        let points = [(0.0, -8.0), (0.5, 62.8), (0.75, 1.0)];
        assert_eq!(nearest_rate_point(&points, 0.48), Some((0.5, 62.8)));
        assert_eq!(nearest_rate_point(&points, 0.51), Some((0.5, 62.8)));
        assert_eq!(nearest_rate_point(&points, 0.64), None);
        assert_eq!(nearest_rate_point(&points, f32::NAN), None);
        assert_eq!(nearest_rate_point(&[(0.5, f32::NAN)], 0.5), None);
        assert_eq!(nearest_rate_point(&[], 0.5), None);
    }

    #[test]
    fn graph_hover_keeps_the_measured_bars_and_dims_only_siblings() {
        use super::graph_bar_color;
        let accent = 0x0060CEFF;
        let dim = 0x0060CE0D;
        for known in [false, true] {
            for hovered in [None, Some(1), Some(2)] {
                for index in 0..3 {
                    let want = if known && hovered.is_none_or(|active| active == index) {
                        accent
                    } else {
                        dim
                    };
                    assert_eq!(
                        graph_bar_color(accent, known, hovered, index),
                        want,
                        "known={known} hovered={hovered:?} index={index}"
                    );
                }
            }
        }
    }

    #[test]
    fn hover_pills_stay_inside_the_card() {
        use super::clamped_pill_left;
        assert_eq!(clamped_pill_left(40.0, 120.0, 315.0), 0.0);
        assert_eq!(clamped_pill_left(160.0, 120.0, 315.0), 100.0);
        assert_eq!(clamped_pill_left(300.0, 120.0, 315.0), 195.0);
        assert_eq!(clamped_pill_left(50.0, 120.0, 80.0), 0.0);
    }

    #[test]
    fn the_scroll_thumb_is_grey_at_a_third_opacity() {
        use super::scroll_thumb_color;
        assert_eq!(scroll_thumb_color(0x838383FF), 0x83838359);
        assert_eq!(scroll_thumb_color(0x112233FF), 0x11223359);
        assert_eq!(scroll_thumb_color(0x838383FF) & 0xFF, 0x59);
    }

    /// GPUI hands the page to the compositor through a premultiplied swap
    /// chain (gpui-0.2.2/src/platform/windows/directx_renderer.rs:1041), so a
    /// page colour below 255 alpha is blended with the desktop behind it. The
    /// owner saw the wallpaper through the cards and the sidebar; these three
    /// colours are the ones that have to stay closed.
    #[test]
    fn page_and_cards_are_fully_opaque() {
        for dark in [false, true] {
            let p = palette(dark);
            let mode = if dark { "dark" } else { "light" };
            for (name, color) in [
                ("bg", p.bg),
                ("surface", p.surface),
                ("surface_hover", p.surface_hover),
            ] {
                assert_eq!(
                    color & 0xFF,
                    0xFF,
                    "{name} must be opaque in {mode} mode: got #{color:08X}"
                );
            }
        }
    }
}
