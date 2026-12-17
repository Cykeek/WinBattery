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
            Ok(*status)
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
        .font(crate::assets::design_font(tokens::FONT_TEXT))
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

fn label_text(text: &str, size: u32, mono: bool, window: &gpui::Window) -> gpui::Div {
    use crate::tokens::{FONT_NUMBER, FONT_TEXT, startup};
    let (font, height) = if mono {
        (FONT_NUMBER, startup::ELAPSED_HEIGHT)
    } else {
        (FONT_TEXT, startup::BODY_HEIGHT)
    };
    crate::assets::tracked_label(text, font, size, height, window)
}

#[cfg(test)]
#[path = "tests/startup_loading.rs"]
mod tests;
