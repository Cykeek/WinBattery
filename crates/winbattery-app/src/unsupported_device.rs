use std::time::{Duration, Instant};

use crate::tokens::{self, unsupported as t};
use gpui::{Context, Div, SharedString, TextRun, div, prelude::*, px};
use winbattery_core::ipc::StatusSnapshot;
use winbattery_core::provider::SupportState;

const CLOSE_AFTER: Duration = Duration::from_secs(5);
const REPORT_URL: &str = "https://github.com/Cykeek/WinBattery/issues/new";
const REASON: &str = "WinBattery runs on those device where firmware support battery limit. Contact your manufacturer for more details about it or send your report.";

#[derive(Default)]
pub(crate) struct Gate {
    blocked: bool,
    shown_at: Option<Instant>,
    user_exit: bool,
}

impl Gate {
    pub(crate) fn sync(&mut self, status: Option<&StatusSnapshot>, now_ms: u64) {
        self.blocked = status.is_some_and(|status| {
            let support = status.charge_support;
            crate::client::require_protocol(status.protocol_version).is_ok()
                && support.state == SupportState::Unsupported
                && status.provider.is_none()
                && support.reported_at_ms > 0
                && support.reported_at_ms <= now_ms
                && now_ms - support.reported_at_ms <= 15_000
        });
        if !self.blocked {
            self.shown_at = None;
            self.user_exit = false;
        }
    }

    pub(crate) fn blocked(&self) -> bool {
        self.blocked
    }

    pub(crate) fn shown(&mut self, now: Instant) -> bool {
        let first = self.blocked && self.shown_at.is_none();
        if first {
            self.shown_at = Some(now);
        }
        first
    }

    pub(crate) fn seconds(&self, now: Instant) -> u64 {
        let remaining = CLOSE_AFTER.saturating_sub(
            self.shown_at
                .map(|at| now.saturating_duration_since(at))
                .unwrap_or_default(),
        );
        remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
    }

    pub(crate) fn expired(&self, now: Instant) -> bool {
        self.blocked
            && self
                .shown_at
                .is_some_and(|at| now.saturating_duration_since(at) >= CLOSE_AFTER)
    }

    fn request_exit(&mut self) {
        self.user_exit = self.blocked;
    }

    pub(crate) fn refuses_close(&self, now: Instant) -> bool {
        self.blocked && !self.user_exit && !self.expired(now)
    }
}

fn tracked_text(text: &str, width: f32, window: &gpui::Window) -> (Div, f32) {
    let font = design_font();
    let size = t::BODY_SIZE;
    let line_height = t::BODY_HEIGHT;
    let tracking = t::BODY_TRACKING;
    let shape = |value: &str| {
        window.text_system().shape_line(
            SharedString::from(value.to_owned()),
            px(size),
            &[TextRun {
                len: value.len(),
                font: font.clone(),
                color: gpui::white(),
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        )
    };
    let lines = wrap_words(text, width, |value| {
        f32::from(shape(value).width) + value.len().saturating_sub(1) as f32 * tracking
    });
    let height = line_height * lines.len() as f32;
    let element = div()
        .w(px(width))
        .h(px(height))
        .flex_shrink_0()
        .flex()
        .flex_col()
        .children(lines.into_iter().map(|text| {
            let line = shape(&text);
            let measured = line.width + px(text.len().saturating_sub(1) as f32 * tracking);
            div()
                .relative()
                .w_full()
                .h(px(line_height))
                .flex_shrink_0()
                .child(div().absolute().opacity(0.0).child(text))
                .child(
                    gpui::canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let color = window.text_style().color;
                            let x = bounds.origin.x + (bounds.size.width - measured) / 2.0;
                            let baseline = bounds.origin.y
                                + (px(line_height) - line.ascent - line.descent) / 2.0
                                + line.ascent
                                + px(1.0);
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
                                        px(size),
                                        color,
                                    ) {
                                        crate::log::error(
                                            "app.unsupported_text",
                                            error.to_string(),
                                        );
                                    }
                                }
                            }
                        },
                    )
                    .w_full()
                    .h_full(),
                )
        }));
    (element, height)
}

fn design_font() -> gpui::Font {
    crate::assets::design_font(tokens::FONT_TEXT)
}

fn wrap_words(text: &str, width: f32, measure: impl Fn(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let candidate = if line.is_empty() {
            word.to_owned()
        } else {
            format!("{line} {word}")
        };
        if !line.is_empty() && measure(&candidate) > width {
            lines.push(std::mem::take(&mut line));
            line.push_str(word);
        } else {
            line = candidate;
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

pub(crate) fn overlay(
    width: f32,
    height: f32,
    mut p: crate::Palette,
    seconds: u64,
    focus: &gpui::FocusHandle,
    window: &gpui::Window,
    cx: &mut Context<crate::WinBattery>,
) -> Div {
    let dark = p.bg == 0x202020FF;
    if dark {
        p = crate::home_palette(p);
        p.muted = tokens::TEXT_SECONDARY;
        p.danger = tokens::STATE_DANGER;
    }
    let countdown_color = if dark { tokens::TEXT_DISABLED } else { p.muted };
    let reason_width = (width - tokens::SPACING_40).clamp(1.0, t::REASON_WIDTH);
    let (reason, reason_height) = tracked_text(REASON, reason_width, window);
    let content_height = t::FIXED_HEIGHT + reason_height;
    let button = |label: &'static str,
                  button_width: f32,
                  report: bool,
                  cx: &mut Context<crate::WinBattery>| {
        let (label, _) = tracked_text(
            label,
            button_width - 2.0 * (tokens::SPACING_22 + t::BORDER_WIDTH),
            window,
        );
        let base = if report { p.danger } else { p.bg };
        let hover = if report { p.danger } else { p.accent };
        crate::focus_ring(
            div()
                .id(if report {
                    "unsupported-report"
                } else {
                    "unsupported-close"
                })
                .tab_index(crate::next_tab())
                .w(px(button_width))
                .h(px(t::BUTTON_HEIGHT))
                .px(px(tokens::SPACING_22))
                .py(px(tokens::SPACING_13))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(tokens::RADIUS_8))
                .border_1()
                .border_color(crate::rgba(p.border))
                .bg(crate::rgba(base))
                .text_color(crate::rgba(if report {
                    tokens::TEXT_PRIMARY
                } else {
                    p.muted
                }))
                .cursor_pointer()
                .hover(move |s| s.bg(crate::rgba(hover)).text_color(gpui::white()))
                .active(move |s| s.bg(crate::rgba(base)))
                .child(label),
            p,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            if !this.unsupported.blocked() {
                return;
            }
            if report {
                crate::log::info(
                    "app.unsupported_report",
                    "opening GitHub issue page; countdown continues",
                );
                cx.open_url(REPORT_URL);
            } else {
                this.unsupported.request_exit();
                crate::log::info(
                    "app.unsupported_force_close",
                    "explicit app exit; service unchanged",
                );
                crate::tray::exit();
            }
        }))
    };
    let row_width = t::CLOSE_WIDTH + tokens::SPACING_17 + t::REPORT_WIDTH;
    let mut buttons = div()
        .flex()
        .w(px(row_width))
        .h(px(t::BUTTON_HEIGHT))
        .gap(px(tokens::SPACING_17))
        .child(button("Force Close", t::CLOSE_WIDTH, false, cx))
        .child(button("Report Issue", t::REPORT_WIDTH, true, cx))
        .into_any_element();
    let buttons = gpui::canvas(
        move |bounds, window, cx| {
            buttons.layout_as_root(
                gpui::size(
                    gpui::AvailableSpace::Definite(px(row_width)),
                    gpui::AvailableSpace::Definite(px(t::BUTTON_HEIGHT)),
                ),
                window,
                cx,
            );
            buttons.prepaint_at(
                gpui::point(px((width - row_width) / 2.0), bounds.origin.y),
                window,
                cx,
            );
            buttons
        },
        |_, mut buttons, window, cx| buttons.paint(window, cx),
    )
    .w_full()
    .h(px(t::BUTTON_HEIGHT))
    .flex_shrink_0();
    let entity = cx.entity();
    div()
        .w(px(width))
        .h(px(height))
        .relative()
        .bg(crate::rgba(p.bg))
        .font_family(tokens::FONT_TEXT)
        .font(design_font())
        .line_height(gpui::relative(tokens::LINE_HEIGHT))
        .flex()
        .flex_col()
        .items_center()
        .occlude()
        .text_color(crate::rgba(p.text))
        .child(
            gpui::canvas(
                |_, _, _| (),
                move |_, _, window, _| {
                    crate::hide_focus_on_pointer::<gpui::MouseDownEvent>(window, entity.clone());
                    crate::hide_focus_on_pointer::<gpui::MouseMoveEvent>(window, entity.clone());
                    crate::hide_focus_on_pointer::<gpui::ScrollWheelEvent>(window, entity);
                },
            )
            .absolute(),
        )
        .track_focus(focus)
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
        .child(
            div()
                .id("unsupported-scroll")
                .w_full()
                .h_full()
                .overflow_y_scroll()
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
                        .w_full()
                        .flex_shrink_0()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(tokens::SPACING_22))
                        .child(
                            div()
                                .w_full()
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap(px(tokens::SPACING_17))
                                .child(
                                    div()
                                        .size(px(t::CIRCLE_SIZE))
                                        .rounded_full()
                                        .bg(crate::rgba(p.surface))
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .child(
                                            gpui::svg()
                                                .path("icons/laptop-remove.svg")
                                                .size(px(t::ICON_SIZE))
                                                .text_color(crate::rgba(p.text)),
                                        ),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap(px(tokens::SPACING_7))
                                        .child(
                                            crate::txt(
                                                "Your Device is Incompatible",
                                                t::TITLE_SIZE,
                                                p.text,
                                            )
                                            .w_full()
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .h(px(t::TITLE_HEIGHT))
                                            .text_center(),
                                        )
                                        .child(reason.text_color(crate::rgba(p.muted))),
                                ),
                        )
                        .child(buttons)
                        .child(
                            div().text_color(crate::rgba(countdown_color)).child(
                                tracked_text(
                                    &format!(
                                        "Closing in {seconds} {}",
                                        if seconds == 1 { "second" } else { "seconds" }
                                    ),
                                    t::COUNTDOWN_WIDTH,
                                    window,
                                )
                                .0,
                            ),
                        ),
                ),
        )
}

#[cfg(test)]
#[path = "tests/unsupported_device.rs"]
mod tests;
