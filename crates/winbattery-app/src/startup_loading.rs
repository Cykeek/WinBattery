use std::time::{Duration, Instant};

use crate::motion;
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
    fill_slope: f32,
    stage: Stage,
    pub(crate) error: Option<DiagnosticError>,
    pub(crate) ready: bool,
    presentation: Presentation,
    context: Option<PresentationContext>,
    snapshot: Option<crate::startup_snapshot::Snapshot>,
}

enum Presentation {
    Loading,
    Complete,
    Capturing(Instant),
    Handoff { started: Instant, reduced: bool },
    Home,
}

#[derive(Clone, Copy, PartialEq)]
struct PresentationContext {
    size: (f32, f32),
    scale: f32,
    dark: bool,
    reduced: bool,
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
            fill_slope: 0.4,
            stage: Stage::Checking,
            error: None,
            ready: false,
            presentation: Presentation::Loading,
            context: None,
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
        self.fill_slope = 0.4;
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

    fn labels(&self) -> (&'static str, &'static str, &'static str) {
        let reading_status = self.completed >= 3
            && self.error.as_ref().is_some_and(|error| {
                !matches!(
                    error.code,
                    DiagnosticCode::ServiceImage
                        | DiagnosticCode::ServiceRegistration
                        | DiagnosticCode::ServiceStart
                        | DiagnosticCode::ServiceRestart
                )
            });
        let denied = self.error.as_ref().is_some_and(|error| {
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
        } else if let Some(error) = &self.error {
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
                    if reading_status {
                        "The first service status could not be read."
                    } else {
                        "The service response could not be read."
                    },
                    if reading_status {
                        "Connected"
                    } else {
                        "Unavailable"
                    },
                ),
                _ => (
                    if reading_status {
                        "The first service status could not be read."
                    } else {
                        "The service did not respond."
                    },
                    "Not responding",
                ),
            }
        } else if self.ready {
            ("Ready.", "Connected")
        } else {
            match self.stage {
                Stage::Checking => ("Checking the service…", "Checking"),
                Stage::Preparing => ("Preparing the service…", "Preparing"),
                Stage::Starting => ("Starting the service…", "Starting"),
                Stage::Waiting => ("Waiting for the service to respond…", "Waiting"),
                Stage::ReadingStatus => ("Reading the first status…", "Connected"),
            }
        };
        let detail = if denied {
            "Administrator privileges are required for service setup."
        } else if reading_status {
            "First status is unavailable."
        } else {
            "Service is not available"
        };
        (operation, service, detail)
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
        self.fill_from
            + (self.fill_to - self.fill_from) * motion::progress(progress, self.fill_slope).0
    }

    fn retarget_fill(&mut self, now: Instant) {
        let target = f32::from(self.percent());
        if self.fill_to != target {
            let elapsed = now.saturating_duration_since(self.fill_at).as_secs_f32()
                / motion::PROGRESS.as_secs_f32();
            let current = self.displayed_percent(now);
            self.fill_slope = if self.fill_from != self.fill_to && elapsed < 1.0 {
                motion::progress(elapsed, self.fill_slope).1 * (self.fill_to - self.fill_from)
                    / (target - current)
            } else {
                0.4
            };
            self.fill_from = current;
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
            Presentation::Handoff { started, reduced } => Some(motion::ease(
                now.saturating_duration_since(started).as_secs_f32()
                    / motion::duration(motion::REVEAL, reduced).as_secs_f32(),
                motion::FADE,
                reduced,
            )),
            _ => None,
        }
    }

    pub(crate) fn entrance(&self, now: Instant) -> motion::Entrance {
        match self.presentation {
            Presentation::Handoff { started, reduced } => {
                motion::Entrance::new(started, now, reduced)
            }
            _ => motion::Entrance::default(),
        }
    }

    fn update_context(&mut self, context: PresentationContext, home: bool) -> bool {
        let changed = self
            .context
            .replace(context)
            .is_some_and(|previous| previous != context);
        (!home || changed) && self.cancel_handoff()
    }

    pub(crate) fn end_handoff(&mut self) {
        self.presentation = Presentation::Home;
    }

    fn handoff_finished(&self, now: Instant) -> bool {
        matches!(self.presentation, Presentation::Handoff { started, reduced }
            if now.saturating_duration_since(started) >= motion::duration(motion::APPEAR, reduced))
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

pub(crate) fn tick(
    app: &mut crate::WinBattery,
    dark: bool,
    window: &mut gpui::Window,
    cx: &mut gpui::Context<crate::WinBattery>,
) {
    let now = Instant::now();
    let reduced = motion::reduced_motion();
    if app.loading.update_context(
        PresentationContext {
            size: crate::client_size(window).unwrap_or_default(),
            scale: window.scale_factor(),
            dark,
            reduced,
        },
        app.page == crate::Page::Home,
    ) {
        crate::log::info(
            "app.startup_presentation_changed",
            "presentation changed; entrance settled without replay",
        );
    }
    if reduced {
        app.loading.fill_from = app.loading.fill_to;
    }
    if app.loading.error.is_none()
        && app.loading.show_loading()
        && app.loading.displayed_percent(now) < app.loading.fill_to
    {
        window.request_animation_frame();
    }
    if matches!(
        app.loading.presentation,
        Presentation::Loading | Presentation::Home
    ) {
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
                                    "1000ms blur reveal with 1800ms visualization wake",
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
    let now = Instant::now();
    let Some(progress) = app.loading.handoff_progress(now) else {
        return home;
    };
    if app.loading.handoff_finished(now) {
        app.loading.end_handoff();
        app.loading.release_snapshot(window);
        crate::log::info(
            "app.startup_handoff_finished",
            "startup visual released; Home settled",
        );
        return home;
    }
    window.request_animation_frame();
    if progress >= 1.0 {
        if let Some(snapshot) = &mut app.loading.snapshot {
            if snapshot.release_images(window) {
                crate::log::info(
                    "app.startup_reveal_finished",
                    "loader and blur released; Home continues settling",
                );
            }
        }
        return home;
    }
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
    let (operation, service, detail) = state.labels();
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
                                label_text(detail, t::BODY, false, window)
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
    fn progress_takes_twelve_hundred_ms_and_retarget_keeps_velocity() {
        let now = Instant::now();
        let mut state = State::new();
        let attempt = state.begin(now).unwrap();
        state.advance(attempt, Stage::Starting, now);
        let middle = now + Duration::from_millis(600);
        let value = state.displayed_percent(middle);
        assert!(value > 25.0 && value < 50.0);
        let step = Duration::from_millis(1);
        let before = (value - state.displayed_percent(middle - step)) / step.as_secs_f32();
        state.advance(attempt, Stage::ReadingStatus, middle);
        assert_eq!(state.displayed_percent(middle), value);
        let after = (state.displayed_percent(middle + step) - value) / step.as_secs_f32();
        assert!(
            (before - after).abs() < 0.15,
            "velocity {before} vs {after}"
        );
        assert_eq!(
            state.displayed_percent(middle + Duration::from_millis(1200)),
            75.0
        );
    }

    #[test]
    fn home_settles_after_loader_finishes_on_one_start() {
        let now = Instant::now();
        let mut state = State::new();
        state.presentation = Presentation::Handoff {
            started: now,
            reduced: false,
        };
        assert!(
            state
                .handoff_progress(now + Duration::from_millis(500))
                .unwrap()
                < 1.0
        );
        assert_eq!(
            state.handoff_progress(now + Duration::from_millis(1000)),
            Some(1.0)
        );
        assert!(
            state
                .entrance(now + Duration::from_millis(1000))
                .fraction(motion::BATTERY)
                < 1.0
        );
        assert!(!state.handoff_finished(now + Duration::from_millis(1000)));
        assert!(state.handoff_finished(now + Duration::from_millis(1800)));
        assert_eq!(
            state
                .entrance(now + Duration::from_millis(1800))
                .fraction(motion::BATTERY),
            1.0
        );
    }

    #[test]
    fn internal_visualizations_keep_the_shared_clock_until_eighteen_hundred_ms() {
        let now = Instant::now();
        let mut state = State::new();
        state.presentation = Presentation::Handoff {
            started: now,
            reduced: false,
        };
        assert!(!state.handoff_finished(now + Duration::from_millis(1799)));
        assert!(state.handoff_finished(now + Duration::from_millis(1800)));
    }

    #[test]
    fn rapid_progress_updates_merge_without_stopping_or_queuing() {
        for gap in [0, 1, 16, 100, 1199] {
            let now = Instant::now();
            let mut state = State::new();
            let attempt = state.begin(now).unwrap();
            state.advance(attempt, Stage::Starting, now);
            let mut at = now + Duration::from_millis(gap);
            for stage in [Some(Stage::ReadingStatus), None] {
                let current = state.displayed_percent(at);
                let elapsed =
                    at.duration_since(state.fill_at).as_secs_f32() / motion::PROGRESS.as_secs_f32();
                let velocity = motion::progress(elapsed, state.fill_slope).1
                    * (state.fill_to - state.fill_from);
                if let Some(stage) = stage {
                    state.advance(attempt, stage, at);
                } else {
                    assert!(state.finish(attempt, None, at));
                }
                assert_eq!(state.displayed_percent(at), current);
                let retargeted =
                    motion::progress(0.0, state.fill_slope).1 * (state.fill_to - state.fill_from);
                assert!((velocity - retargeted).abs() < 0.0001);
                let mut previous = current;
                for ms in 0..=1200 {
                    let value = state.displayed_percent(at + Duration::from_millis(ms));
                    assert!(value >= previous && value <= state.fill_to);
                    previous = value;
                }
                assert_eq!(previous, state.fill_to);
                at += Duration::from_millis(1);
            }
            assert!(state.ready);
            assert!(state.prepare_handoff(attempt, at + motion::PROGRESS));
        }
    }

    #[test]
    fn navigation_or_changed_presentation_settles_every_card_without_replay() {
        let now = Instant::now();
        let context = PresentationContext {
            size: (980.0, 560.0),
            scale: 1.0,
            dark: true,
            reduced: false,
        };
        for (next, home) in [
            (context, false),
            (
                PresentationContext {
                    size: (1000.0, 560.0),
                    ..context
                },
                true,
            ),
            (
                PresentationContext {
                    scale: 2.0,
                    ..context
                },
                true,
            ),
            (
                PresentationContext {
                    dark: false,
                    ..context
                },
                true,
            ),
            (
                PresentationContext {
                    reduced: true,
                    ..context
                },
                true,
            ),
        ] {
            let mut state = State::new();
            state.ready = true;
            state.presentation = Presentation::Handoff {
                started: now,
                reduced: false,
            };
            assert!(!state.update_context(context, true));
            assert!(!state.update_context(context, true));
            assert!(state.update_context(next, home));
            assert!(state.ready);
            for beat in [
                motion::BATTERY,
                motion::HEALTH,
                motion::USAGE,
                motion::RATE,
                motion::ROUTINE,
            ] {
                assert_eq!(state.entrance(now).fraction(beat), 1.0);
            }
            assert!(!state.update_context(context, true));
            assert_eq!(state.entrance(now).fraction(motion::BATTERY), 1.0);
        }
    }

    #[test]
    fn first_load_visualizations_start_empty() {
        let now = Instant::now();
        let mut state = State::new();
        state.presentation = Presentation::Handoff {
            started: now,
            reduced: false,
        };
        assert_eq!(state.entrance(now).fraction(motion::BATTERY), 0.0);
        assert_eq!(state.entrance(now).fraction(motion::HEALTH), 0.0);
    }

    #[test]
    fn incoming_page_appears_on_the_shared_clock_without_moving_reduced_or_cancelled_views() {
        let now = Instant::now();
        let mut state = State::new();
        assert_eq!(state.entrance(now).fraction(motion::BATTERY), 1.0);
        let attempt = state.begin(now).unwrap();
        state.finish(attempt, None, now);
        assert!(state.ready);
        assert_eq!(state.entrance(now).fraction(motion::BATTERY), 1.0);
        state.presentation = Presentation::Capturing(now);
        assert!(state.start_handoff(attempt, now, false));
        let mut previous = 0.0;
        for ms in 0..=1800 {
            let fraction = state
                .entrance(now + Duration::from_millis(ms))
                .fraction(motion::BATTERY);
            assert!(fraction >= previous && (0.0..=1.0).contains(&fraction));
            previous = fraction;
        }
        assert_eq!(previous, 1.0);
        assert!(state.cancel_handoff());
        assert!(state.ready);
        assert_eq!(state.entrance(now).fraction(motion::BATTERY), 1.0);
        state.presentation = Presentation::Capturing(now);
        assert!(state.start_handoff(attempt, now, true));
        for ms in [0, 30, 60, 120] {
            assert_eq!(
                state
                    .entrance(now + Duration::from_millis(ms))
                    .fraction(motion::BATTERY),
                1.0
            );
        }
        state.end_handoff();
        let attempt = state.begin(now).unwrap();
        state.finish(
            attempt,
            Some(DiagnosticError::new(DiagnosticCode::Internal, "test")),
            now,
        );
        assert_eq!(state.entrance(now).fraction(motion::BATTERY), 1.0);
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
        let current = state.displayed_percent(middle);
        assert!((current - 45.060085).abs() < 0.0001);
        state.advance(attempt, Stage::ReadingStatus, middle);
        assert_eq!(state.displayed_percent(middle), current);
        let failed = middle + motion::PROGRESS / 2;
        let frozen = state.displayed_percent(failed);
        assert!(frozen > current && frozen < 75.0);
        state.finish(
            attempt,
            Some(DiagnosticError::new(DiagnosticCode::Internal, "test")),
            failed,
        );
        assert_eq!(state.percent(), 75);
        assert_eq!(
            state.displayed_percent(failed + Duration::from_secs(10)),
            frozen
        );
        let attempt = state.begin(failed).unwrap();
        assert_eq!(state.displayed_percent(failed), 25.0);
        state.finish(attempt, None, failed);
        for ms in 0..=1200 {
            assert!(state.displayed_percent(failed + Duration::from_millis(ms)) <= 100.0);
        }
        assert_eq!(state.displayed_percent(failed + motion::PROGRESS), 100.0);
    }

    #[test]
    fn handoff_uses_approved_easing_and_reveal_duration() {
        let now = Instant::now();
        let mut state = State::new();
        state.presentation = Presentation::Handoff {
            started: now,
            reduced: false,
        };
        for (ms, expected) in [(0, 0.0), (500, 0.7755613), (1000, 1.0), (1500, 1.0)] {
            let actual = state
                .handoff_progress(now + Duration::from_millis(ms))
                .unwrap();
            assert!((actual - expected).abs() < 0.00001);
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
            .handoff_progress(now + Duration::from_millis(500))
            .unwrap();
        assert!((mid - 0.7755613).abs() < 0.00001);
        assert_eq!(
            state.handoff_progress(now + Duration::from_millis(1000)),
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
    fn failure_labels_follow_verified_startup_checks() {
        for &code in DiagnosticCode::ALL {
            if matches!(
                code,
                DiagnosticCode::ServiceImage
                    | DiagnosticCode::ServiceRegistration
                    | DiagnosticCode::ServiceStart
                    | DiagnosticCode::ServiceRestart
            ) {
                continue;
            }
            let response_failed = matches!(
                code,
                DiagnosticCode::ProtocolMismatch
                    | DiagnosticCode::InvalidResponse
                    | DiagnosticCode::MissingStatus
            );
            for stage in [Stage::Starting, Stage::ReadingStatus] {
                let now = Instant::now();
                let mut state = State::new();
                let attempt = state.begin(now).unwrap();
                state.advance(attempt, stage, now);
                state.finish(
                    attempt,
                    Some(DiagnosticError::new(code, "private diagnostic detail")),
                    now,
                );
                let expected = if stage == Stage::ReadingStatus {
                    (
                        "The first service status could not be read.",
                        if response_failed {
                            "Connected"
                        } else {
                            "Not responding"
                        },
                        "First status is unavailable.",
                    )
                } else if response_failed {
                    (
                        "The service response could not be read.",
                        "Unavailable",
                        "Service is not available",
                    )
                } else {
                    (
                        "The service did not respond.",
                        "Not responding",
                        "Service is not available",
                    )
                };
                assert_eq!(state.labels(), expected, "{code:?}, {stage:?}");
            }
        }
    }

    #[test]
    fn setup_failure_labels_keep_specific_errors_and_permission_guidance() {
        for (code, operation, service) in [
            (
                DiagnosticCode::ServiceImage,
                "Service setup could not finish.",
                "Unavailable",
            ),
            (
                DiagnosticCode::ServiceRegistration,
                "Service setup could not finish.",
                "Unavailable",
            ),
            (
                DiagnosticCode::ServiceStart,
                "The service could not start.",
                "Not running",
            ),
            (
                DiagnosticCode::ServiceRestart,
                "The service could not start.",
                "Not running",
            ),
        ] {
            for message in [
                "setup failed",
                "requires the elevated app",
                "(os error 5)",
                "FAILED 5:",
            ] {
                let mut state = State::new();
                state.error = Some(DiagnosticError::new(code, message));
                let expected = if message == "setup failed" {
                    (operation, service, "Service is not available")
                } else {
                    (
                        "Service setup was denied.",
                        "Access denied",
                        "Administrator privileges are required for service setup.",
                    )
                };
                assert_eq!(state.labels(), expected, "{code:?}, {message}");
            }
        }
    }

    #[test]
    fn loading_labels_follow_backend_stages_and_ready_state() {
        let now = Instant::now();
        let mut state = State::new();
        let attempt = state.begin(now).unwrap();
        for (stage, operation, service) in [
            (Stage::Checking, "Checking the service…", "Checking"),
            (Stage::Preparing, "Preparing the service…", "Preparing"),
            (Stage::Starting, "Starting the service…", "Starting"),
            (
                Stage::Waiting,
                "Waiting for the service to respond…",
                "Waiting",
            ),
            (
                Stage::ReadingStatus,
                "Reading the first status…",
                "Connected",
            ),
        ] {
            state.advance(attempt, stage, now);
            let labels = state.labels();
            assert_eq!((labels.0, labels.1), (operation, service));
        }
        state.finish(attempt, None, now);
        let labels = state.labels();
        assert_eq!((labels.0, labels.1), ("Ready.", "Connected"));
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
