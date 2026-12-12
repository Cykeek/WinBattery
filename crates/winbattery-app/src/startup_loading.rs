use std::time::{Duration, Instant};

use crate::tokens::motion;
use winbattery_core::error_codes::{DiagnosticCode, DiagnosticError};
use winbattery_core::ipc::{Response, StatusSnapshot};

const CAPTURE_BUDGET: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Checking,
    Preparing,
    Starting,
    Waiting,
    ReadingStatus,
}

pub(crate) struct State {
    attempt: u64,
    active: bool,
    started: Instant,
    finished: Option<Instant>,
    completed: u8,
    fill_from: f32,
    fill_to: f32,
    fill_at: Instant,
    stage: Stage,
    pub(crate) error: Option<DiagnosticError>,
    pub(crate) ready: bool,
    presentation: Presentation,
    snapshot: Option<crate::startup_snapshot::Snapshot>,
}

enum Presentation {
    Loading,
    Complete,
    Capturing(Instant),
    Handoff { started: Instant, reduced: bool },
    Home,
}

impl State {
    pub(crate) fn new() -> Self {
        let now = Instant::now();
        Self {
            attempt: 0,
            active: false,
            started: now,
            finished: None,
            completed: 1,
            fill_from: 25.0,
            fill_to: 25.0,
            fill_at: now,
            stage: Stage::Checking,
            error: None,
            ready: false,
            presentation: Presentation::Loading,
            snapshot: None,
        }
    }

    pub(crate) fn begin(&mut self, now: Instant) -> Option<u64> {
        if self.active {
            return None;
        }
        self.attempt += 1;
        self.active = true;
        self.started = now;
        self.finished = None;
        self.completed = 1;
        self.fill_from = 25.0;
        self.fill_to = 25.0;
        self.fill_at = now;
        self.stage = Stage::Checking;
        self.error = None;
        self.ready = false;
        self.presentation = Presentation::Loading;
        Some(self.attempt)
    }

    pub(crate) fn accepts(&self, attempt: u64) -> bool {
        self.active && self.attempt == attempt
    }

    pub(crate) fn advance(&mut self, attempt: u64, stage: Stage, now: Instant) {
        if !self.accepts(attempt) {
            return;
        }
        self.stage = stage;
        self.completed = self.completed.max(match stage {
            Stage::Starting | Stage::Waiting => 2,
            Stage::ReadingStatus => 3,
            _ => 1,
        });
        self.retarget_fill(now);
    }

    pub(crate) fn finish(
        &mut self,
        attempt: u64,
        error: Option<DiagnosticError>,
        now: Instant,
    ) -> bool {
        if !self.accepts(attempt) {
            return false;
        }
        self.active = false;
        self.finished = Some(now);
        self.ready = error.is_none();
        self.error = error;
        if self.ready {
            self.completed = 4;
            self.retarget_fill(now);
            self.presentation = Presentation::Complete;
        }
        true
    }

    pub(crate) fn percent(&self) -> u8 {
        self.completed * 25
    }

    fn displayed_percent(&self, now: Instant) -> f32 {
        let progress = (self
            .finished
            .filter(|_| !self.ready)
            .unwrap_or(now)
            .saturating_duration_since(self.fill_at)
            .as_secs_f32()
            / motion::PROGRESS.as_secs_f32())
        .clamp(0.0, 1.0);
        self.fill_from + (self.fill_to - self.fill_from) * progress
    }

    fn retarget_fill(&mut self, now: Instant) {
        let target = f32::from(self.percent());
        if self.fill_to != target {
            self.fill_from = self.displayed_percent(now);
            self.fill_to = target;
            self.fill_at = now;
        }
    }

    pub(crate) fn elapsed(&self, now: Instant) -> Duration {
        self.finished
            .unwrap_or(now)
            .saturating_duration_since(self.started)
    }

    pub(crate) fn running(&self) -> bool {
        self.active
    }

    pub(crate) fn advance_current(&mut self, stage: Stage) {
        self.advance(self.attempt, stage, Instant::now());
    }

    fn prepare_handoff(&mut self, attempt: u64, now: Instant) -> bool {
        if self.attempt != attempt
            || !matches!(self.presentation, Presentation::Complete)
            || self.displayed_percent(now) < 100.0
        {
            return false;
        }
        self.presentation = Presentation::Capturing(now);
        true
    }

    fn start_handoff(&mut self, attempt: u64, now: Instant, reduced: bool) -> bool {
        let Presentation::Capturing(started) = self.presentation else {
            return false;
        };
        if self.attempt != attempt {
            return false;
        }
        if now.saturating_duration_since(started) > CAPTURE_BUDGET {
            self.end_handoff();
            return false;
        }
        self.presentation = Presentation::Handoff {
            started: now,
            reduced,
        };
        true
    }

    fn handoff_progress(&self, now: Instant) -> Option<f32> {
        match self.presentation {
            Presentation::Handoff { started, reduced } => Some(
                (now.saturating_duration_since(started).as_secs_f32()
                    / motion::duration(reduced).as_secs_f32())
                .clamp(0.0, 1.0),
            ),
            _ => None,
        }
    }

    fn appearance_offset(&self, now: Instant) -> f32 {
        if matches!(
            self.presentation,
            Presentation::Handoff { reduced: false, .. }
        ) {
            (1.0 - self.handoff_progress(now).unwrap_or(1.0)) * crate::tokens::startup::STARTUP_RISE
        } else {
            0.0
        }
    }

    pub(crate) fn appear(&self, child: gpui::Div, window: &gpui::Window) -> impl gpui::IntoElement {
        Appearance {
            child: Some(child),
            offset: if self.snapshot.as_ref().is_some_and(|snapshot| {
                !snapshot.matches_size(crate::client_size(window).unwrap_or_default())
            }) {
                0.0
            } else {
                self.appearance_offset(Instant::now())
            },
        }
    }

    pub(crate) fn end_handoff(&mut self) {
        self.presentation = Presentation::Home;
    }

    pub(crate) fn cancel_handoff(&mut self) -> bool {
        if !self.ready || matches!(self.presentation, Presentation::Home) {
            return false;
        }
        self.end_handoff();
        true
    }

    pub(crate) fn release_snapshot(&mut self, window: &mut gpui::Window) {
        if let Some(snapshot) = self.snapshot.take() {
            snapshot.release(window);
        }
    }

    pub(crate) fn show_loading(&self) -> bool {
        matches!(
            self.presentation,
            Presentation::Loading | Presentation::Complete | Presentation::Capturing(_)
        )
    }
}

struct Appearance {
    child: Option<gpui::Div>,
    offset: f32,
}

impl gpui::IntoElement for Appearance {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl gpui::Element for Appearance {
    type RequestLayoutState = gpui::AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, Self::RequestLayoutState) {
        use gpui::IntoElement;
        let mut child = self.child.take().unwrap().into_any_element();
        let layout = child.request_layout(window, cx);
        (layout, child)
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) {
        window.with_element_offset(
            gpui::point(gpui::px(0.0), gpui::px(self.offset)),
            |window| {
                child.prepaint(window, cx);
            },
        );
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        child: &mut Self::RequestLayoutState,
        _: &mut (),
        window: &mut gpui::Window,
        cx: &mut gpui::App,
    ) {
        child.paint(window, cx);
    }
}

pub(crate) fn tick(
    app: &mut crate::WinBattery,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<crate::WinBattery>,
) {
    let now = Instant::now();
    let reduced = if cfg!(feature = "dev-logs") && crate::client::private_capture() {
        match std::env::var("BG_STARTUP_REDUCED_MOTION").as_deref() {
            Ok("1") => true,
            Ok("0") => false,
            _ => crate::notification_view::reduced_motion(),
        }
    } else {
        crate::notification_view::reduced_motion()
    };
    if reduced {
        app.loading.fill_from = app.loading.fill_to;
    }
    if app.loading.error.is_none()
        && app.loading.show_loading()
        && app.loading.displayed_percent(now) < app.loading.fill_to
    {
        window.request_animation_frame();
    }
    if matches!(app.loading.presentation, Presentation::Loading) {
        app.loading.release_snapshot(window);
    }
    if matches!(app.loading.presentation, Presentation::Complete) {
        let attempt = app.loading.attempt;
        if !app.loading.prepare_handoff(attempt, now) {
            return;
        }
        let entity = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = entity.update(cx, |app, cx| {
                if !matches!(app.loading.presentation, Presentation::Capturing(_))
                    || app.loading.attempt != attempt
                    || app.unsupported.blocked()
                {
                    return;
                }
                crate::log::info(
                    "app.startup_complete_frame",
                    "verified 100 percent frame presented",
                );
                if reduced {
                    app.loading.start_handoff(attempt, Instant::now(), true);
                    crate::log::info(
                        "app.startup_handoff",
                        "120ms reduced-motion opacity handoff",
                    );
                    cx.notify();
                    return;
                }
                let Some(hwnd) = crate::native_hwnd(window) else {
                    app.loading.end_handoff();
                    cx.notify();
                    return;
                };
                let size = crate::client_size(window).unwrap_or_default();
                let scale = window.scale_factor();
                let renderer = cx.svg_renderer();
                let handle = hwnd.0 as usize;
                cx.spawn(async move |entity, cx| {
                    let started = Instant::now();
                    let snapshot = cx
                        .background_executor()
                        .spawn(async move {
                            crate::startup_snapshot::capture(handle, size, scale, |image| {
                                image.to_image_data(renderer.clone())
                            })
                        })
                        .await;
                    crate::log::detailed(
                        winbattery_core::devlog::Level::Info,
                        "app.startup_snapshot_prepared",
                        "bounded own-window capture and filtering completed",
                        None,
                        Some(started.elapsed().as_millis() as u64),
                        Some(if snapshot.is_ok() { "ready" } else { "failed" }),
                        serde_json::json!({"attempt":attempt}),
                    );
                    let _ = entity.update(cx, |app, cx| {
                        if app.loading.attempt != attempt
                            || !matches!(app.loading.presentation, Presentation::Capturing(_))
                            || app.unsupported.blocked()
                        {
                            return;
                        }
                        match snapshot {
                            Ok(snapshot) => {
                                if !app.loading.start_handoff(attempt, Instant::now(), false) {
                                    crate::log::warn(
                                        "app.startup_handoff_skipped",
                                        "capture exceeded 100ms budget; Home shown immediately",
                                    );
                                    cx.notify();
                                    return;
                                }
                                app.loading.snapshot = Some(snapshot);
                                crate::log::detailed(
                                    winbattery_core::devlog::Level::Info,
                                    "app.startup_handoff",
                                    "200ms captured-content blur handoff",
                                    None,
                                    Some(started.elapsed().as_millis() as u64),
                                    Some("blur"),
                                    serde_json::json!({"attempt":attempt}),
                                );
                            }
                            Err(error) => {
                                app.loading.end_handoff();
                                crate::log::warn("app.startup_handoff_skipped", error.to_string());
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
            });
        });
    }
    if let Presentation::Capturing(started) = app.loading.presentation {
        if started.elapsed() > CAPTURE_BUDGET {
            app.loading.end_handoff();
            crate::log::warn(
                "app.startup_handoff_skipped",
                "capture exceeded 100ms budget; Home shown immediately",
            );
        } else {
            window.request_animation_frame();
        }
    }
}

pub(crate) fn handoff(
    app: &mut crate::WinBattery,
    home: gpui::Div,
    width: f32,
    height: f32,
    p: crate::Palette,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<crate::WinBattery>,
) -> gpui::Div {
    use gpui::{div, prelude::*, px, rgba};
    if app.loading.snapshot.as_ref().is_some_and(|snapshot| {
        !snapshot.matches_size(crate::client_size(window).unwrap_or_default())
    }) {
        app.loading.end_handoff();
        app.loading.release_snapshot(window);
    }
    let Some(progress) = app.loading.handoff_progress(Instant::now()) else {
        return home;
    };
    if progress >= 1.0 {
        app.loading.end_handoff();
        app.loading.release_snapshot(window);
        crate::log::info(
            "app.startup_handoff_finished",
            "startup visual released; Home settled",
        );
        return home;
    }
    window.request_animation_frame();
    let captured = app.loading.snapshot.is_some();
    let outgoing = if let Some(snapshot) = &app.loading.snapshot {
        snapshot.view(progress, crate::home_palette(p).bg)
    } else {
        view(width, height, p, app, window, cx)
    };
    div()
        .w(px(width))
        .h(px(height))
        .relative()
        .bg(rgba(crate::home_palette(p).bg))
        .child(home.opacity(if captured { 1.0 } else { progress }))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .child(outgoing)
                .opacity(if captured { 1.0 } else { 1.0 - progress }),
        )
}

pub(crate) fn first_status(
    result: Result<Response, DiagnosticError>,
) -> Result<StatusSnapshot, DiagnosticError> {
    match result {
        Ok(Response::Status(status)) => {
            crate::client::require_protocol(status.protocol_version)?;
            Ok(status)
        }
        Ok(Response::Error { code, message }) => Err(DiagnosticError::new(
            code.unwrap_or(DiagnosticCode::Internal),
            message,
        )),
        Ok(_) => Err(DiagnosticError::new(
            DiagnosticCode::MissingStatus,
            "The service returned no status snapshot.",
        )),
        Err(error) => Err(error),
    }
}

pub(crate) fn view(
    width: f32,
    height: f32,
    p: crate::Palette,
    app: &crate::WinBattery,
    window: &gpui::Window,
    cx: &mut gpui::Context<crate::WinBattery>,
) -> gpui::Div {
    use crate::tokens::{self, startup as t};
    use gpui::{div, prelude::*, px, rgba};

    let dark = p.bg == 0x202020FF;
    let mut p = crate::home_palette(p);
    if dark {
        p.danger = tokens::STATE_DANGER;
    }
    let state = &app.loading;
    let failed = state.error.is_some();
    let denied = state.error.as_ref().is_some_and(|error| {
        matches!(
            error.code,
            DiagnosticCode::ServiceImage
                | DiagnosticCode::ServiceRegistration
                | DiagnosticCode::ServiceStart
                | DiagnosticCode::ServiceRestart
        ) && (error.message.contains("requires the elevated app")
            || error.message.contains("(os error 5)")
            || error.message.contains("FAILED 5:"))
    });
    let (operation, service) = if denied {
        ("Service setup was denied.", "Access denied")
    } else if let Some(error) = &state.error {
        match error.code {
            DiagnosticCode::ServiceImage | DiagnosticCode::ServiceRegistration => {
                ("Service setup could not finish.", "Unavailable")
            }
            DiagnosticCode::ServiceStart | DiagnosticCode::ServiceRestart => {
                ("The service could not start.", "Not running")
            }
            DiagnosticCode::ProtocolMismatch
            | DiagnosticCode::InvalidResponse
            | DiagnosticCode::MissingStatus => (
                "The first service status could not be read.",
                if state.completed >= 3 {
                    "Connected"
                } else {
                    "Unavailable"
                },
            ),
            _ => ("The service did not respond.", "Not responding"),
        }
    } else if state.ready {
        ("Ready.", "Connected")
    } else {
        match state.stage {
            Stage::Checking => ("Checking the service…", "Checking"),
            Stage::Preparing => ("Preparing the service…", "Preparing"),
            Stage::Starting => ("Starting the service…", "Starting"),
            Stage::Waiting => ("Waiting for the service to respond…", "Waiting"),
            Stage::ReadingStatus => ("Reading the first status…", "Connected"),
        }
    };
    let content_width = (width - tokens::SPACING_40).clamp(1.0, t::WIDTH);
    let content_height = if failed {
        t::FAILURE_HEIGHT
    } else {
        t::LOADING_HEIGHT
    };
    let row = |label: &str, value: String| {
        div()
            .w_full()
            .flex()
            .justify_between()
            .gap(px(t::ROW_GAP))
            .child(label_text(label, t::BODY, false, window).text_color(rgba(p.muted)))
            .child(label_text(&value, t::BODY, false, window).text_color(rgba(p.text)))
    };
    let button = |exit: bool, cx: &mut gpui::Context<crate::WinBattery>| {
        let base = if exit { p.danger } else { p.bg };
        crate::focus_ring(
            div()
                .id(if exit {
                    "startup-exit"
                } else {
                    "startup-retry"
                })
                .tab_index(crate::next_tab())
                .w(px(if exit { t::EXIT_WIDTH } else { t::RETRY_WIDTH }))
                .h(px(t::BUTTON_HEIGHT))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(tokens::RADIUS_8))
                .border_1()
                .border_color(rgba(p.border))
                .bg(rgba(base))
                .cursor_pointer()
                .hover(move |s| {
                    s.bg(rgba(if exit { base } else { p.accent }))
                        .text_color(gpui::white())
                })
                .active(move |s| s.bg(rgba(base)))
                .text_color(rgba(if exit { tokens::TEXT_PRIMARY } else { p.muted }))
                .child(label_text(
                    if exit { "Exit" } else { "Retry" },
                    t::BODY,
                    false,
                    window,
                )),
            p,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            if this.loading.error.is_none() || this.loading.running() {
                return;
            }
            if exit {
                crate::log::info("app.startup_exit", "explicit app exit; service unchanged");
                crate::tray::exit();
            } else {
                this.ensure_service(cx);
            }
        }))
    };
    let seconds = state.elapsed(Instant::now()).as_secs();
    let entity = cx.entity();
    div()
        .w(px(width))
        .h(px(height))
        .relative()
        .when(!state.ready, |this| this.bg(rgba(p.bg)))
        .font_family(tokens::FONT_TEXT)
        .font(design_font(tokens::FONT_TEXT))
        .font_weight(gpui::FontWeight::NORMAL)
        .line_height(gpui::relative(tokens::LINE_HEIGHT))
        .text_color(rgba(p.text))
        .flex()
        .flex_col()
        .items_center()
        .when(!state.ready, |this| {
            this.child(
                gpui::canvas(
                    |_, _, _| (),
                    move |_, _, window, _| {
                        crate::hide_focus_on_pointer::<gpui::MouseDownEvent>(
                            window,
                            entity.clone(),
                        );
                        crate::hide_focus_on_pointer::<gpui::MouseMoveEvent>(
                            window,
                            entity.clone(),
                        );
                        crate::hide_focus_on_pointer::<gpui::ScrollWheelEvent>(window, entity);
                    },
                )
                .absolute(),
            )
        })
        .when(!state.ready, |this| {
            this.track_focus(&app.focus)
                .capture_key_down(cx.listener(|this, _: &gpui::KeyDownEvent, _, cx| {
                    if !this.keyboard_focus {
                        this.keyboard_focus = true;
                        cx.notify();
                    }
                }))
                .on_key_down(|event: &gpui::KeyDownEvent, window, _| {
                    if event.keystroke.key == "tab" {
                        if event.keystroke.modifiers.shift {
                            window.focus_prev();
                        } else {
                            window.focus_next();
                        }
                    }
                })
        })
        .child(
            div()
                .id("startup-scroll")
                .w_full()
                .h_full()
                .when(!state.ready, |this| this.overflow_y_scroll())
                .flex()
                .flex_col()
                .items_center()
                .child(
                    div()
                        .w_full()
                        .flex_shrink_0()
                        .h(px((height - content_height).max(0.0) / 2.0)),
                )
                .child(
                    div()
                        .w(px(content_width))
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(tokens::SPACING_22))
                        .child(
                            div()
                                .size(px(t::CIRCLE))
                                .rounded_full()
                                .bg(rgba(p.surface))
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    gpui::svg()
                                        .path("icons/battery-charging-02.svg")
                                        .size(px(t::ICON))
                                        .text_color(rgba(p.text)),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(tokens::SPACING_7))
                                .child(
                                    crate::txt(
                                        if failed {
                                            "WinBattery needs attention"
                                        } else {
                                            "Loading WinBattery"
                                        },
                                        t::TITLE,
                                        p.text,
                                    )
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .h(px(t::TITLE_HEIGHT))
                                    .text_center(),
                                )
                                .child(
                                    label_text(operation, t::BODY, false, window)
                                        .text_color(rgba(p.muted))
                                        .w_full()
                                        .h(px(t::BODY_HEIGHT))
                                        .text_center(),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(tokens::SPACING_7))
                                .when(!failed, |this| {
                                    this.child(
                                        div()
                                            .w_full()
                                            .h(px(t::TRACK_HEIGHT))
                                            .rounded(px(t::TRACK_RADIUS))
                                            .overflow_hidden()
                                            .bg(rgba(p.border))
                                            .child(
                                                div()
                                                    .h_full()
                                                    .w(gpui::relative(
                                                        state.displayed_percent(Instant::now())
                                                            / 100.0,
                                                    ))
                                                    .bg(rgba(p.accent)),
                                            ),
                                    )
                                })
                                .child(row("Progress", format!("{}%", state.percent()))),
                        )
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .gap(px(t::ROW_GAP))
                                .child(row(
                                    if failed {
                                        "Service"
                                    } else {
                                        "WinBattery Service"
                                    },
                                    service.into(),
                                ))
                                .child(row(
                                    if failed {
                                        "First status"
                                    } else {
                                        "App resources"
                                    },
                                    if failed { "Unavailable" } else { "Ready" }.into(),
                                )),
                        )
                        .when(failed, |this| {
                            this.child(
                                label_text(
                                    if denied {
                                        "Administrator privileges are required for service setup."
                                    } else {
                                        "Service is not available"
                                    },
                                    t::BODY,
                                    false,
                                    window,
                                )
                                .text_color(rgba(p.muted))
                                .w_full()
                                .text_center(),
                            )
                            .child(
                                div()
                                    .flex()
                                    .gap(px(t::ROW_GAP))
                                    .child(button(false, cx))
                                    .child(button(true, cx)),
                            )
                        })
                        .child(
                            label_text(
                                &format!("Elapsed {}:{:02}", seconds / 60, seconds % 60),
                                t::ELAPSED,
                                true,
                                window,
                            )
                            .text_color(rgba(p.muted))
                            .h(px(t::ELAPSED_HEIGHT))
                            .text_center(),
                        ),
                ),
        )
}

fn design_font(family: &'static str) -> gpui::Font {
    let mut font = gpui::font(family);
    font.features = gpui::FontFeatures(std::sync::Arc::new(vec![("kern".into(), 1)]));
    font
}

// ponytail: built-in English labels only; use upstream tracking for localized/complex scripts.
fn label_text(text: &str, size: u32, mono: bool, window: &gpui::Window) -> gpui::Div {
    use gpui::{div, prelude::*, px};
    let text = gpui::SharedString::from(text.to_owned());
    let font = design_font(if mono {
        "IBM Plex Mono"
    } else {
        crate::tokens::FONT_TEXT
    });
    let tracking = size as f32 * crate::tokens::startup::TRACKING;
    let line = window.text_system().shape_line(
        text.clone(),
        px(size as f32),
        &[gpui::TextRun {
            len: text.len(),
            font,
            color: gpui::white(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }],
        None,
    );
    let measured = line.width + px(text.chars().count().saturating_sub(1) as f32 * tracking);
    div()
        .w(measured)
        .h(px(if mono {
            crate::tokens::startup::ELAPSED_HEIGHT
        } else {
            crate::tokens::startup::BODY_HEIGHT
        }))
        .flex_shrink_0()
        .relative()
        .child(div().absolute().opacity(0.0).child(text))
        .child(
            gpui::canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let x = bounds.origin.x + (bounds.size.width - measured) / 2.0;
                    let baseline = bounds.origin.y
                        + (bounds.size.height - line.ascent - line.descent) / 2.0
                        + line.ascent
                        + px(crate::tokens::startup::BASELINE_ADJUSTMENT);
                    let color = window.text_style().color;
                    for run in &line.runs {
                        for glyph in &run.glyphs {
                            let origin = gpui::point(
                                x + glyph.position.x + px(glyph.index as f32 * tracking),
                                baseline + glyph.position.y,
                            );
                            if let Err(error) = window.paint_glyph(
                                origin,
                                run.font_id,
                                glyph.id,
                                px(size as f32),
                                color,
                            ) {
                                crate::log::error("app.startup_text", error.to_string());
                            }
                        }
                    }
                },
            )
            .w_full()
            .h_full(),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_page_appears_on_the_shared_clock_without_moving_reduced_or_cancelled_views() {
        let now = Instant::now();
        let mut state = State::new();
        assert_eq!(state.appearance_offset(now), 0.0);
        let attempt = state.begin(now).unwrap();
        state.finish(attempt, None, now);
        assert!(state.ready);
        assert_eq!(state.appearance_offset(now), 0.0);
        state.presentation = Presentation::Capturing(now);
        assert!(state.start_handoff(attempt, now, false));
        for (ms, expected) in [
            (0, 8.0),
            (50, 6.0),
            (100, 4.0),
            (150, 2.0),
            (200, 0.0),
            (250, 0.0),
        ] {
            assert_eq!(
                state.appearance_offset(now + Duration::from_millis(ms)),
                expected
            );
        }
        assert!(state.cancel_handoff());
        assert!(state.ready);
        assert_eq!(state.appearance_offset(now), 0.0);
        state.presentation = Presentation::Capturing(now);
        assert!(state.start_handoff(attempt, now, true));
        for ms in [0, 30, 60, 120] {
            assert_eq!(
                state.appearance_offset(now + Duration::from_millis(ms)),
                0.0
            );
        }
        state.end_handoff();
        let attempt = state.begin(now).unwrap();
        state.finish(
            attempt,
            Some(DiagnosticError::new(DiagnosticCode::Internal, "test")),
            now,
        );
        assert_eq!(state.appearance_offset(now), 0.0);
    }

    #[test]
    fn verified_target_does_not_teleport_the_displayed_fill() {
        let now = Instant::now();
        let mut state = State::new();
        let attempt = state.begin(now).unwrap();
        state.advance(attempt, Stage::Starting, now);
        assert_eq!(state.percent(), 50);
        assert_eq!(state.displayed_percent(now), 25.0);
    }

    #[test]
    fn fill_retargets_from_current_freezes_on_failure_and_resets_on_retry() {
        let now = Instant::now();
        let mut state = State::new();
        let attempt = state.begin(now).unwrap();
        state.advance(attempt, Stage::Starting, now);
        let middle = now + motion::PROGRESS / 2;
        assert_eq!(state.displayed_percent(middle), 37.5);
        state.advance(attempt, Stage::ReadingStatus, middle);
        assert_eq!(state.displayed_percent(middle), 37.5);
        assert_eq!(
            state.displayed_percent(middle + motion::PROGRESS / 2),
            56.25
        );
        let failed = middle + motion::PROGRESS / 2;
        state.finish(
            attempt,
            Some(DiagnosticError::new(DiagnosticCode::Internal, "test")),
            failed,
        );
        assert_eq!(state.percent(), 75);
        assert_eq!(
            state.displayed_percent(failed + Duration::from_secs(10)),
            56.25
        );
        let attempt = state.begin(failed).unwrap();
        assert_eq!(state.displayed_percent(failed), 25.0);
        state.finish(attempt, None, failed);
        for ms in 0..=160 {
            assert!(state.displayed_percent(failed + Duration::from_millis(ms)) <= 100.0);
        }
        assert_eq!(state.displayed_percent(failed + motion::PROGRESS), 100.0);
    }

    #[test]
    fn handoff_uses_constant_rate_not_easing() {
        let now = Instant::now();
        let mut state = State::new();
        state.presentation = Presentation::Handoff {
            started: now,
            reduced: false,
        };
        for (ms, expected) in [(0, 0.0), (50, 0.25), (100, 0.5), (150, 0.75), (200, 1.0)] {
            assert_eq!(
                state.handoff_progress(now + Duration::from_millis(ms)),
                Some(expected)
            );
        }
    }

    #[test]
    fn late_capture_cannot_start_even_without_a_watchdog_render() {
        let now = Instant::now();
        let mut state = State::new();
        let attempt = state.begin(now).unwrap();
        state.finish(attempt, None, now);
        state.presentation = Presentation::Capturing(now);
        assert!(!state.start_handoff(
            attempt,
            now + CAPTURE_BUDGET + Duration::from_millis(1),
            false
        ));
        assert!(!state.show_loading());
        state.presentation = Presentation::Capturing(now);
        assert!(state.start_handoff(attempt, now + CAPTURE_BUDGET, false));
    }

    #[test]
    fn close_cancels_ready_visuals_without_cancelling_service_startup() {
        let now = Instant::now();
        let mut state = State::new();
        let attempt = state.begin(now).unwrap();
        assert!(!state.cancel_handoff());
        assert!(state.accepts(attempt));
        state.finish(attempt, None, now);
        for presentation in [
            Presentation::Complete,
            Presentation::Capturing(now),
            Presentation::Handoff {
                started: now,
                reduced: false,
            },
        ] {
            state.ready = true;
            state.presentation = presentation;
            assert!(state.cancel_handoff());
            assert!(!state.show_loading());
            assert!(state.ready);
            assert!(!state.cancel_handoff());
            assert!(!state.start_handoff(attempt, now, false));
        }
    }

    #[test]
    fn completion_paints_before_handoff_without_delaying_readiness() {
        let now = Instant::now();
        let mut state = State::new();
        let attempt = state.begin(now).unwrap();
        state.finish(attempt, None, now);
        assert!(state.ready);
        assert_eq!(state.percent(), 100);
        assert!(matches!(state.presentation, Presentation::Complete));
        assert!(!state.prepare_handoff(attempt, now));
        let now = now + motion::PROGRESS;
        assert!(state.prepare_handoff(attempt, now));
        assert!(!state.prepare_handoff(attempt, now));
        assert!(state.start_handoff(attempt, now, false));
        assert_eq!(state.handoff_progress(now), Some(0.0));
        let mid = state
            .handoff_progress(now + Duration::from_millis(50))
            .unwrap();
        assert_eq!(mid, 0.25);
        assert_eq!(
            state.handoff_progress(now + Duration::from_millis(200)),
            Some(1.0)
        );
        state.end_handoff();
        assert!(matches!(state.presentation, Presentation::Home));
        assert!(!state.start_handoff(attempt, now, false));
        state.presentation = Presentation::Capturing(now);
        assert!(state.start_handoff(attempt, now, true));
        assert_eq!(state.handoff_progress(now), Some(0.0));
        assert_eq!(
            state.handoff_progress(now + Duration::from_millis(120)),
            Some(1.0)
        );
    }

    #[test]
    fn handoff_resets_and_rejects_stale_attempts_and_failure() {
        let now = Instant::now();
        let mut state = State::new();
        let old = state.begin(now).unwrap();
        state.finish(old, None, now);
        state.prepare_handoff(old, now + motion::PROGRESS);
        let attempt = state.begin(now).unwrap();
        assert!(!state.start_handoff(old, now, false));
        assert!(matches!(state.presentation, Presentation::Loading));
        state.finish(
            attempt,
            Some(DiagnosticError::new(DiagnosticCode::Internal, "test")),
            now,
        );
        assert!(!state.prepare_handoff(attempt, now + motion::PROGRESS));
        let attempt = state.begin(now).unwrap();
        state.finish(attempt, None, now);
        state.prepare_handoff(attempt, now + motion::PROGRESS);
        assert!(state.start_handoff(attempt, now, true));
        assert_eq!(
            state.handoff_progress(now + Duration::from_millis(120)),
            Some(1.0)
        );
        state.end_handoff();
        assert!(!state.start_handoff(attempt, now, true));
    }

    #[test]
    fn first_status_accepts_missing_optional_telemetry_but_rejects_wrong_protocol() {
        let status:StatusSnapshot=serde_json::from_value(serde_json::json!({
            "protocol_version":winbattery_core::ipc::PROTOCOL_VERSION,"service_version":"test","provider":null,
            "state":null,"band_stop":80,"band_resume":75,"policy":"always","effective":"enforce",
            "conflict":{"state":"clear"},"bios_features":[],"last_error":null,"updated_at_ms":1
        })).unwrap();
        assert!(status.health.is_none());
        assert!(status.energy.is_none());
        assert!(first_status(Ok(Response::Status(status.clone()))).is_ok());
        let mut incompatible = status;
        incompatible.protocol_version = 0;
        assert_eq!(
            first_status(Ok(Response::Status(incompatible)))
                .unwrap_err()
                .code,
            DiagnosticCode::ProtocolMismatch
        );
        assert_eq!(
            first_status(Ok(Response::Error {
                code: Some(DiagnosticCode::PipeUnavailable),
                message: "controlled failure".into()
            }))
            .unwrap_err()
            .code,
            DiagnosticCode::PipeUnavailable
        );
    }

    #[test]
    fn progress_counts_checks_not_time_and_pipe_does_not_open_home() {
        let now = Instant::now();
        let mut state = State::new();
        let attempt = state.begin(now).unwrap();
        assert_eq!(state.percent(), 25);
        assert_eq!(state.elapsed(now + Duration::from_secs(30)).as_secs(), 30);
        assert_eq!(state.percent(), 25);
        state.advance(attempt, Stage::Starting, now);
        assert_eq!(state.percent(), 50);
        state.advance(attempt, Stage::ReadingStatus, now);
        assert_eq!(state.percent(), 75);
        assert!(!state.ready);
        assert!(first_status(Ok(Response::Pong)).is_err());
        assert!(state.finish(attempt, None, now + Duration::from_secs(31)));
        assert!(state.ready);
        assert_eq!(state.percent(), 100);
    }

    #[test]
    fn failure_freezes_progress_retry_is_single_flight_and_old_updates_are_rejected() {
        let now = Instant::now();
        let mut state = State::new();
        let old = state.begin(now).unwrap();
        assert!(state.begin(now).is_none());
        state.advance(old, Stage::Starting, now);
        let failure = DiagnosticError::new(DiagnosticCode::RequestTimeout, "test timeout");
        assert!(state.finish(old, Some(failure.clone()), now + Duration::from_secs(2)));
        state.advance(old, Stage::ReadingStatus, now);
        assert_eq!(state.percent(), 50);
        assert_eq!(state.elapsed(now + Duration::from_secs(99)).as_secs(), 2);
        let next = state.begin(now + Duration::from_secs(100)).unwrap();
        assert_eq!(state.percent(), 25);
        assert!(!state.finish(old, None, now));
        state.advance(old, Stage::ReadingStatus, now);
        assert_eq!(state.percent(), 25);
        assert!(state.accepts(next));
        assert!(state.error.is_none());
    }
}
