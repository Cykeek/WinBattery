use std::rc::Rc;

use gpui::{
    Context, Div, ElementId, FontWeight, SharedString, Stateful, div, prelude::*, px, rgba,
};
use winbattery_core::{
    bios::BiosControl,
    charging::{ChargingReport, Signal},
    conflict::{ConflictResolution, ConflictState},
    ipc::{MutationOutcome, Request, StatusSnapshot},
    policy::BiosPolicy,
};

use crate::{
    BiosAuthState, ExitBehavior, Metrics, Palette, Startup, UiScale, WinBattery, activate,
    activate_in_window, bios_controls, body_text, effective_name, focus_ring, lighten, next_tab,
    notifications,
    tokens::{self, settings::*},
    txt,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsTab {
    General,
    Charging,
    Service,
    Diagnostics,
}

impl SettingsTab {
    const ALL: [Self; 4] = [
        Self::General,
        Self::Charging,
        Self::Service,
        Self::Diagnostics,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Charging => "Charging",
            Self::Service => "Service",
            Self::Diagnostics => "Diagnostics",
        }
    }

    pub(super) fn from_env(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|tab| tab.label().eq_ignore_ascii_case(value))
    }
}

struct Settings<'a> {
    window: &'a gpui::Window,
    scroll: &'a gpui::ScrollHandle,
    p: Palette,
    stacked: bool,
    balanced: bool,
    align_start: bool,
    charging: bool,
    heading: u32,
    reading: u32,
}

impl WinBattery {
    pub(super) fn can_authenticate_bios(&self) -> bool {
        self.startup == Startup::Ready
            && self.status.as_ref().is_some_and(|status| {
                status.bios_authentication == winbattery_core::bios::BiosAuthentication::Required
                    && bios_controls::inventory_confirmed(status)
                    && bios_controls::write_block(status).is_none()
            })
    }

    fn authenticate_bios(&mut self, cx: &mut Context<Self>) {
        if self.busy || !self.can_authenticate_bios() || self.bios_password.is_empty() {
            return;
        }
        self.bios_auth_error = None;
        self.bios_auth_state = BiosAuthState::Busy;
        let password =
            winbattery_core::ipc::BiosPassword::new(std::mem::take(&mut *self.bios_password));
        self.send(Request::AuthenticateBios { password }, cx);
    }

    pub(super) fn open_bios_auth(&mut self, cx: &mut Context<Self>) {
        if !self.can_authenticate_bios() {
            return;
        }
        self.bios_auth_epoch += 1;
        self.bios_auth_open = true;
        self.bios_auth_state = BiosAuthState::Idle;
        self.bios_auth_error = None;
        self.bios_auth_focus_pending = true;
        self.bios_password = Default::default();
        cx.notify();
    }

    pub(super) fn close_bios_auth(&mut self, cx: &mut Context<Self>) {
        self.bios_auth_epoch += 1;
        self.bios_auth_open = false;
        self.bios_auth_state = BiosAuthState::Idle;
        self.bios_auth_error = None;
        self.bios_password = Default::default();
        cx.notify();
    }

    /// The authentication decision, drawn over the page while the row's
    /// Authenticate button is open. Underlying controls stay visible but the
    /// layer owns the pointer, so nothing behind it can be pressed.
    pub(super) fn bios_auth_overlay(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        if !self.bios_auth_open {
            return div();
        }
        let state = self.bios_auth_state;
        let editable = !matches!(state, BiosAuthState::Busy | BiosAuthState::Success);
        let ready = editable
            && !self.bios_password.is_empty()
            && self.can_authenticate_bios()
            && !self.busy;
        let label = bios_auth_label(state);
        let (fill, ink) = match state {
            BiosAuthState::Busy | BiosAuthState::Success => (p.accent, p.accent_text),
            // p.danger is the readable red for text, not a fill: white on it
            // is about 2:1. The solid danger fill keeps the label legible.
            BiosAuthState::Rejected => (tokens::STATE_DANGER, 0xFFFFFFFF),
            BiosAuthState::Unconfirmed => (p.surface_hover, p.muted),
            BiosAuthState::Idle if ready => (p.accent, p.accent_text),
            BiosAuthState::Idle => (p.surface_hover, p.muted),
        };

        let focus = self.bios_input_focus.clone().tab_index(next_tab());
        let view = cx.entity();
        let masked = "•".repeat(self.bios_password.chars().count().min(30));
        let field = div()
            .id("bios-auth-password")
            .w_full()
            .h(px(36.0))
            .flex()
            .items_center()
            .px(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgba(p.border))
            .bg(rgba(p.bg))
            .overflow_hidden()
            .track_focus(&focus)
            .relative()
            .cursor_text()
            .child(if self.bios_password.is_empty() {
                body_text("Enter BIOS password", 12, p.muted)
            } else {
                body_text(masked, 12, p.text).whitespace_nowrap()
            })
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        window.handle_input(
                            &focus,
                            gpui::ElementInputHandler::new(bounds, view),
                            cx,
                        );
                    },
                )
                .absolute()
                .inset_0(),
            )
            .on_key_down(cx.listener(|app, event: &gpui::KeyDownEvent, _, cx| {
                let key = &event.keystroke;
                match key.key.as_str() {
                    "enter" if !event.is_held => app.authenticate_bios(cx),
                    "backspace" => {
                        app.bios_password.pop();
                        app.bios_auth_state = BiosAuthState::Idle;
                        app.bios_auth_error = None;
                    }
                    "escape" => app.close_bios_auth(cx),
                    _ => return,
                }
                cx.stop_propagation();
                cx.notify();
            }));

        let submit_focus = self.bios_auth_submit_focus.clone().tab_index(next_tab());
        let primary = focus_ring(
            div()
                .id("bios-auth-submit")
                .w_full()
                .h(px(36.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(tokens::RADIUS_8))
                .border_1()
                .border_color(rgba(p.border))
                .bg(rgba(fill))
                .text_color(rgba(ink))
                .track_focus(&submit_focus)
                .child(body_text(label, 12, ink)),
            p,
        );
        let primary = if ready {
            activate(
                primary.cursor_pointer().hover(move |s| s.opacity(0.9)),
                cx,
                Rc::new(WinBattery::authenticate_bios),
            )
        } else {
            primary
        };

        let close_focus = self.bios_auth_close_focus.clone().tab_index(next_tab());
        let close = focus_ring(
            div()
                .id("bios-auth-close")
                .w_full()
                .h(px(36.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(tokens::RADIUS_8))
                .border_1()
                .border_color(rgba(p.border))
                .track_focus(&close_focus)
                .child(body_text("Close", 12, p.muted)),
            p,
        );
        let close = activate(
            close
                .cursor_pointer()
                .hover(move |s| s.bg(rgba(p.surface_hover))),
            cx,
            Rc::new(|app: &mut WinBattery, cx: &mut Context<WinBattery>| app.close_bios_auth(cx)),
        );

        let card = div()
            .w(px(460.0))
            .max_w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(20.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(rgba(p.border))
            .bg(rgba(p.surface))
            .child(
                txt("BIOS Authentication", 13, p.text)
                    .font_weight(FontWeight::MEDIUM)
                    .line_height(px(16.0)),
            )
            .child(
                body_text(
                    "Enter your BIOS password to enable firmware editing.",
                    11,
                    p.muted,
                )
                .line_height(px(14.0)),
            )
            .child(field)
            .child(primary)
            .child(close)
            .when_some(self.bios_auth_error.clone(), |card, error| {
                card.child(body_text(error, 11, p.danger).line_height(px(14.0)))
            });

        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000099))
            .occlude()
            .on_key_down(cx.listener(|app, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    app.close_bios_auth(cx);
                    cx.stop_propagation();
                }
            }))
            .child(card)
    }

    pub(super) fn settings(
        &self,
        m: &Metrics,
        p: Palette,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) -> Div {
        // The scroll pane already supplies one gutter on each side.
        let inset = if m.stacked { 0.0 } else { GUTTER - m.gutter };
        let width = m.content - inset * 2.0;
        let controls =
            SCALE_WIDTH * UiScale::ALL.len() as f32 + OPTION_GAP * (UiScale::ALL.len() - 1) as f32;
        let stacked =
            width < LABEL_WIDTH + tokens::SPACING_40 + controls + 2.0 * (tokens::SPACING_20 + 1.0);
        let dark = p.bg == tokens::BG_APP;
        let view = Settings {
            window,
            scroll: &self.scroll,
            p,
            stacked,
            balanced: false,
            align_start: stacked || self.settings_tab == SettingsTab::General,
            charging: self.settings_tab == SettingsTab::Charging,
            heading: if dark { tokens::TEXT_DISABLED } else { p.muted },
            reading: if dark {
                tokens::TEXT_SECONDARY
            } else {
                p.muted
            },
        };
        let status = self
            .status
            .as_ref()
            .filter(|_| self.startup == Startup::Ready);
        let unavailable = status.is_none_or(|s| s.provider.is_none());
        let refresh = self.settings_tab != SettingsTab::Charging
            || unavailable
            || status.is_some_and(|s| {
                !bios_controls::current_support(s, winbattery_core::now_ms())
                    || s.inventory_error.is_some()
                    || s.provider_error.is_some()
            });
        let header = div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .relative()
                    .top(px(1.0))
                    .child(
                        txt("Settings", 22, p.text)
                            .font_weight(FontWeight::MEDIUM)
                            .line_height(px(26.0)),
                    )
                    .child(
                        body_text(
                            "What the service enforces, and how you read it back.",
                            12,
                            p.muted,
                        )
                        .line_height(px(14.0)),
                    ),
            )
            .when(refresh, |h| {
                h.child(view.action("Refresh now", cx, self.busy, |app, cx| app.refresh(cx)))
            });
        let body = div()
            .w_full()
            .px(px(inset))
            .pt(px(tokens::SPACING_20 - m.gutter))
            .pb(px(24.0 - m.gutter))
            .flex()
            .flex_col()
            .gap(px(SECTION_GAP))
            .child(header)
            .child(view.tabs(self.settings_tab, width, cx));
        let cards = match self.settings_tab {
            SettingsTab::General => view.general(self, status, cx),
            SettingsTab::Charging => view.charging(self, status, cx),
            SettingsTab::Service => view.service(self, status),
            SettingsTab::Diagnostics => view.diagnostics(self, status, cx),
        };
        body.children(cards)
    }
}

impl Settings<'_> {
    // GPUI moves focus without revealing nested controls in the scroll pane.
    // Measure after layout, including after a scale change. Never intercept wheel scrolling.
    fn focusable(&self, button: Stateful<Div>) -> Stateful<Div> {
        self.focusable_at(button, next_tab())
    }

    fn focusable_at(&self, button: Stateful<Div>, index: isize) -> Stateful<Div> {
        let button = focus_ring(button.tab_index(index).cursor_pointer(), self.p);
        button.when(self.p.focus_ring.is_some(), |button| {
            let scroll = self.scroll.clone();
            button.relative().child(
                gpui::canvas(
                    move |bounds, window, cx| {
                        if !window
                            .focused(cx)
                            .is_some_and(|h| h.tab_stop && h.tab_index == index)
                        {
                            return;
                        }
                        let viewport = scroll.bounds();
                        let edge = px(8.0);
                        let delta = if bounds.top() < viewport.top() + edge {
                            viewport.top() + edge - bounds.top()
                        } else if bounds.bottom() > viewport.bottom() - edge {
                            viewport.bottom() - edge - bounds.bottom()
                        } else {
                            return;
                        };
                        let offset = scroll.offset();
                        let y = (offset.y + delta).clamp(-scroll.max_offset().height, px(0.0));
                        if offset.y != y {
                            scroll.set_offset(gpui::point(offset.x, y));
                            window.request_animation_frame();
                        }
                    },
                    |_, _, _, _| (),
                )
                .absolute()
                .inset_0(),
            )
        })
    }

    fn tabs(&self, current: SettingsTab, width: f32, cx: &mut Context<WinBattery>) -> Div {
        let p = self.p;
        let compact = width < 356.0;
        let mut bar = div()
            .w_full()
            .h(px(60.0))
            .relative()
            .flex()
            .items_center()
            .pl(px(2.0))
            .gap(px(if compact { 2.0 } else { 6.0 }))
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(41.0))
                    .h(px(2.0))
                    .bg(rgba(p.border)),
            );
        for tab in SettingsTab::ALL {
            let active = current == tab;
            let button = div()
                .id(ElementId::Name(
                    format!("settings-tab-{}", tab.label()).into(),
                ))
                .flex()
                .flex_col()
                .justify_center()
                .h(px(42.0))
                .px(px(if compact {
                    4.0
                } else {
                    tokens::SPACING_13 - 1.0
                }))
                .border_1()
                .border_color(rgba(0))
                .rounded(px(6.0))
                .text_color(rgba(if active { p.text } else { p.muted }))
                .hover(move |s| s.text_color(rgba(p.text)))
                .active(|s| s.opacity(0.75))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(8.0))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_size(px(13.0))
                                .line_height(px(16.0))
                                .whitespace_nowrap()
                                .when(tab == SettingsTab::Charging, |d| d.w(px(56.0)))
                                .relative()
                                .top(px(1.0))
                                .child(tab.label()),
                        )
                        .child(div().h(px(2.0)).mx(px(1.0)).bg(rgba(if active {
                            p.accent
                        } else {
                            p.border
                        }))),
                );
            bar = bar.child(activate(
                self.focusable(button),
                cx,
                Rc::new(move |app, cx| {
                    app.settings_tab = tab;
                    app.scroll.set_offset(gpui::point(px(0.0), px(0.0)));
                    cx.notify();
                }),
            ));
        }
        bar
    }

    fn card(&self) -> Div {
        div()
            .w_full()
            .flex()
            .flex_col()
            .flex_shrink_0()
            .bg(rgba(self.p.surface))
            .border_1()
            .border_color(rgba(self.p.border))
            .rounded(px(12.0))
            .px(px(tokens::SPACING_20))
            .when(self.charging, |d| d.pr(px(18.0)))
            .py(px(CARD_PADDING))
    }

    fn section(&self, title: &'static str, rows: impl IntoIterator<Item = Div>) -> Div {
        let mut card = self.card().child(
            txt(title, 14, self.heading)
                .font_weight(FontWeight::MEDIUM)
                .line_height(px(17.0))
                .pb(px(ROW_PADDING)),
        );
        for (index, row) in rows.into_iter().enumerate() {
            if index != 0 {
                card = card.child(div().h(px(1.0)).w_full().bg(rgba(self.p.border)));
            }
            card = card.child(row);
        }
        card
    }

    fn row(
        &self,
        title: impl Into<SharedString>,
        description: impl Into<SharedString>,
        control: impl IntoElement,
    ) -> Div {
        let label = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .flex_shrink_0()
            .map(|d| {
                if self.stacked {
                    d.w_full()
                } else if self.balanced {
                    d.flex_1().min_w_0()
                } else {
                    d.w(px(LABEL_WIDTH))
                }
            })
            .child(
                txt(title, 13, self.p.text)
                    .line_height(px(16.0))
                    .font_weight(FontWeight::MEDIUM),
            )
            .child(
                body_text(description, 11, self.p.muted).line_height(px(if self.balanced {
                    14.0
                } else {
                    13.0
                })),
            );
        div()
            .flex()
            .w_full()
            .py(px(ROW_PADDING))
            .map(|d| {
                if self.stacked {
                    d.flex_col().gap(px(10.0))
                } else {
                    d.items_center().gap(px(tokens::SPACING_40))
                }
            })
            .child(label)
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .when(!self.stacked, |d| d.flex_1())
                    .when(!self.align_start, |d| d.justify_end().text_right())
                    .child(control),
            )
    }

    fn value(&self, value: impl Into<SharedString>) -> Div {
        let text = value.into();
        let numeric = text.bytes().any(|c| c.is_ascii_digit())
            && text
                .chars()
                .all(|c| c.is_ascii_digit() || ".%+-".contains(c));
        body_text(text, 12, self.reading)
            .font_weight(FontWeight::MEDIUM)
            .min_w_0()
            .line_height(px(14.0))
            .when(numeric, |d| d.font_family(tokens::FONT_NUMBER))
    }

    fn reading(
        &self,
        label: &'static str,
        description: &'static str,
        value: impl Into<SharedString>,
    ) -> Div {
        self.row(label, description, self.value(value))
    }

    fn option(
        &self,
        id: String,
        label: impl IntoElement,
        selected: bool,
        scale: bool,
    ) -> Stateful<Div> {
        let p = self.p;
        let bg = if selected {
            p.accent
        } else if scale {
            p.surface_hover
        } else {
            0
        };
        let color = if selected {
            p.accent_text
        } else if scale {
            p.muted
        } else {
            self.reading
        };
        div()
            .id(ElementId::Name(id.into()))
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(rgba(if scale { 0 } else { p.border }))
            .text_size(px(12.0))
            .line_height(px(14.0))
            .bg(rgba(bg))
            .text_color(rgba(color))
            .map(|d| {
                if scale {
                    d.w(px(SCALE_WIDTH))
                        .h(px(OPTION_HEIGHT))
                        .flex_shrink_0()
                        .rounded(px(6.0))
                        .font_family(tokens::FONT_NUMBER)
                        .font_weight(FontWeight::MEDIUM)
                } else {
                    d.min_h(px(OPTION_HEIGHT))
                        .rounded_full()
                        .px(px(SEGMENT_PADDING))
                        .py(px(10.0))
                }
            })
            .child(label)
    }

    fn interactive(&self, button: Stateful<Div>, selected: bool) -> Stateful<Div> {
        let p = self.p;
        self.focusable(button)
            .hover(move |s| {
                if selected {
                    s.bg(rgba(lighten(p.accent, 0.1)))
                } else {
                    s.bg(rgba(p.bg)).text_color(rgba(p.text))
                }
            })
            .active(|s| s.opacity(0.75))
    }

    fn toggle(
        &self,
        id: &str,
        labels: [&str; 2],
        selected: Option<bool>,
        disabled: bool,
        cx: &mut Context<WinBattery>,
        action: impl Fn(&mut WinBattery, bool, &mut Context<WinBattery>) + 'static,
    ) -> Div {
        let p = self.p;
        let mut track = div()
            .flex()
            .items_center()
            .gap(px(TRACK_GAP))
            .rounded_full()
            .border_1()
            .border_color(rgba(p.surface_hover))
            .bg(rgba(p.border))
            .p(px(TRACK_PADDING))
            .when(disabled, |d| d.opacity(0.55));
        let action = Rc::new(action);
        let widths = if labels == ["Tray", "Exit"] {
            CLOSE_WIDTHS
        } else {
            SEGMENT_WIDTHS
        };
        for (enabled, label) in [false, true].into_iter().zip(labels) {
            let chosen = selected == Some(enabled);
            let mut option = self
                .option(
                    format!("{id}-{enabled}"),
                    crate::assets::tracked_label(label, tokens::FONT_TEXT, 12, 14.0, self.window)
                        .relative()
                        .top(px(-1.0)),
                    chosen,
                    false,
                )
                .w(px(widths[usize::from(enabled)]))
                .flex_shrink_0();
            if !disabled {
                let select = action.clone();
                option = activate(
                    self.interactive(option, chosen),
                    cx,
                    Rc::new(move |app, cx| select(app, enabled, cx)),
                );
            }
            track = track.child(option);
        }
        track
    }
}

fn provider(status: Option<&StatusSnapshot>) -> String {
    match status.and_then(|s| s.provider.as_deref()) {
        Some("hp-hpqbiosint4") => "HP WMI".into(),
        Some(name) => name.to_owned(),
        None => "Unavailable".into(),
    }
}

impl Settings<'_> {
    fn general(
        &self,
        app: &WinBattery,
        status: Option<&StatusSnapshot>,
        cx: &mut Context<WinBattery>,
    ) -> Vec<Div> {
        let scales =
            div()
                .flex()
                .flex_wrap()
                .gap(px(OPTION_GAP))
                .children(UiScale::ALL.into_iter().map(|scale| {
                    let selected = app.preferences.ui_scale == scale;
                    let percent = scale.percent();
                    let button = self.option(
                        format!("scale-{percent}"),
                        format!("{percent}%"),
                        selected,
                        true,
                    );
                    activate_in_window(
                        self.interactive(button, selected),
                        cx,
                        move |app, window, cx| app.set_ui_scale(scale, window, cx),
                    )
                }));
        let close = self.toggle(
            "exit",
            ["Tray", "Exit"],
            Some(app.preferences.exit_behavior == ExitBehavior::Exit),
            false,
            cx,
            |app, exit, cx| {
                app.set_exit_behavior(
                    if exit {
                        ExitBehavior::Exit
                    } else {
                        ExitBehavior::Tray
                    },
                    cx,
                )
            },
        );
        let support = match status {
            None => "Unavailable".into(),
            Some(s) if s.provider.is_none() => "Observation only".into(),
            Some(s) => {
                let state = if !bios_controls::current_support(s, winbattery_core::now_ms()) {
                    "unverified"
                } else if bios_controls::write_block(s).is_some() {
                    "writes disabled"
                } else {
                    "writable"
                };
                format!("{} · {state}", provider(status))
            }
        };
        vec![
            self.section(
                "Display",
                [self.row(
                    "Interface scale",
                    "Independent of Windows scaling. 100% uses physical pixels.",
                    scales,
                )],
            ),
            self.section(
                "Window",
                [self.row(
                    "Closing the window",
                    "Closing the app does not change service policy.",
                    close,
                )],
            ),
            self.section(
                "WinBattery",
                [
                    self.reading(
                        "Firmware writes",
                        "The service writes as LocalSystem. The app never writes.",
                        "Service only",
                    ),
                    self.reading(
                        "Support",
                        "Provider support reported by the service.",
                        support,
                    ),
                ],
            ),
        ]
    }

    fn firmware(&self, status: Option<&StatusSnapshot>, last_error: Option<String>) -> Div {
        let mut rows = vec![self.reading(
            "Provider",
            "The vendor interface the service writes through.",
            provider(status),
        )];
        if last_error.is_none() {
            rows.push(self.reading(
                "Version",
                "Companion build answering on the pipe.",
                version(status),
            ));
        }
        rows.push(self.reading(
            "Effective",
            "Current charge control mode reported by the service.",
            status.map_or("Unavailable", effective_name),
        ));
        if let Some(error) = last_error {
            rows.push(self.reading(
                "Last error",
                "Most recent error reported by the service.",
                error,
            ));
        }
        self.section("Firmware", rows)
    }

    fn service(&self, app: &WinBattery, status: Option<&StatusSnapshot>) -> Vec<Div> {
        let state = match &app.startup {
            Startup::Starting => "Starting",
            Startup::Stopped(_) => "Not running",
            Startup::Failed(_) => "Setup needs attention",
            Startup::Unresponsive(_) => "Not responding",
            Startup::Ready if status.is_some() => "Running",
            Startup::Ready
                if app
                    .error
                    .as_ref()
                    .is_some_and(|error| !notifications::service_unresponsive(error.code)) =>
            {
                "Response needs attention"
            }
            Startup::Ready => "Not responding",
        };
        let last_error = app
            .error
            .as_ref()
            .map(ToString::to_string)
            .or_else(|| {
                status.and_then(|s| {
                    s.last_error
                        .as_ref()
                        .or(s.provider_error.as_ref())
                        .or(s.inventory_error.as_ref())
                        .cloned()
                })
            })
            .unwrap_or_else(|| {
                if status.is_some() {
                    "None".into()
                } else {
                    "Unavailable".into()
                }
            });
        let codes = status.map(|s| s.diagnostic_codes(winbattery_core::now_ms()));
        let codes = match codes {
            None => self.value("Unavailable"),
            Some(codes) if codes.is_empty() => self.value("None"),
            Some(codes) => self
                .value(
                    codes
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                )
                .font_family(tokens::FONT_NUMBER),
        };
        vec![
            self.section(
                "Service",
                [
                    self.reading("Status", "Answering on the named pipe.", state),
                    self.reading(
                        "Startup type",
                        "The companion service does not report its Windows startup type.",
                        "Not reported",
                    ),
                    self.reading(
                        "Service version",
                        "Build identity reported in the first status.",
                        version(status),
                    ),
                    self.row(
                        "Diagnostic codes",
                        "Only codes present in the current status.",
                        codes,
                    ),
                ],
            ),
            self.firmware(status, Some(last_error)),
        ]
    }

    fn recovery(
        &self,
        app: &WinBattery,
        status: Option<&StatusSnapshot>,
        cx: &mut Context<WinBattery>,
    ) -> Div {
        let reason = bios_controls::restore_block(status);
        let button = self.action(
            "Restore firmware auto",
            cx,
            app.busy || reason.is_some(),
            |app, cx| {
                app.restore_confirmation();
                cx.notify();
            },
        );
        self.row(
            "Recovery",
            reason.unwrap_or_else(|| {
                "Return charge control to the firmware after confirmation.".into()
            }),
            button,
        )
    }

    fn diagnostics(
        &self,
        app: &WinBattery,
        status: Option<&StatusSnapshot>,
        cx: &mut Context<WinBattery>,
    ) -> Vec<Div> {
        let actions = self.section(
            "Diagnostics",
            [
                self.row(
                    "Bundle",
                    "A redacted export with the BIOS inventory and conflict log.",
                    self.action(
                        "Export JSON",
                        cx,
                        app.busy || status.is_none(),
                        |app, cx| app.export(cx),
                    ),
                ),
                self.recovery(app, status, cx),
            ],
        );
        let now = winbattery_core::now_ms();
        let state = status
            .and_then(|s| s.telemetry_collection.as_ref())
            .filter(|s| s.current(now));
        let selected = state.and_then(|s| [false, true].into_iter().find(|&on| s.matches(on, now)));
        let toggle = self.toggle(
            "telemetry",
            ["Disabled", "Enabled"],
            selected,
            !app.can_set_telemetry(now),
            cx,
            WinBattery::set_telemetry,
        );
        let description = if app.busy {
            "Waiting for confirmed Windows state…"
        } else if state.is_none() {
            "Windows telemetry state unavailable. Refresh to check the DiagTrack service."
        } else {
            "Changes Windows diagnostic collection system-wide. Windows must confirm both status and startup type."
        };
        let telemetry = self.section(
            "Windows telemetry",
            [
                self.row("Collection", description, toggle),
                self.reading(
                    "Status",
                    "Confirmed Windows service state after the change.",
                    state
                        .and_then(|s| s.runtime.clone())
                        .unwrap_or_else(|| "Unavailable".into()),
                ),
                self.reading(
                    "Startup type",
                    "How the DiagTrack service starts with Windows.",
                    state
                        .and_then(|s| s.startup.clone())
                        .unwrap_or_else(|| "Unknown".into()),
                ),
            ],
        );
        vec![actions, telemetry]
    }
}

fn version(status: Option<&StatusSnapshot>) -> String {
    status.map_or_else(|| "Unavailable".into(), |s| s.service_version.clone())
}

impl Settings<'_> {
    fn action(
        &self,
        label: &'static str,
        cx: &mut Context<WinBattery>,
        disabled: bool,
        action: impl Fn(&mut WinBattery, &mut Context<WinBattery>) + 'static,
    ) -> Stateful<Div> {
        let p = self.p;
        let button = div()
            .id(ElementId::Name(SharedString::from(format!(
                "secondary-{label}"
            ))))
            .px(px(14.0))
            .py(px(7.0))
            .rounded(px(tokens::RADIUS_8))
            .bg(rgba(p.surface))
            .border_1()
            .border_color(rgba(p.border))
            .text_size(px(12.0))
            .line_height(px(16.0))
            .font_weight(FontWeight::MEDIUM)
            .child(label);

        if disabled {
            return button.text_color(rgba(p.muted)).opacity(0.6);
        }

        activate(
            self.focusable(button)
                .text_color(rgba(p.text))
                .hover(move |style| style.bg(rgba(p.bg)))
                .active(|style| style.opacity(0.75)),
            cx,
            Rc::new(action),
        )
    }

    fn charging(
        &self,
        app: &WinBattery,
        status: Option<&StatusSnapshot>,
        cx: &mut Context<WinBattery>,
    ) -> Vec<Div> {
        let mut cards = if let Some(s) = status.filter(|s| s.provider.is_some()) {
            vec![self.firmware(status, None), self.bios(app, s, cx)]
        } else {
            let reason = if status.is_some() {
                "No writable provider answered. The service reports observation only, so writes stay disabled. Measurements below are still read."
            } else {
                "Refresh to reconnect to the service. Firmware writes are disabled until a current status is available."
            };
            vec![
                self.card()
                    .gap(px(6.0))
                    .child(
                        txt("Firmware controls unavailable", 14, self.p.text)
                            .font_weight(FontWeight::MEDIUM)
                            .line_height(px(17.0)),
                    )
                    .child(body_text(reason, 11, self.p.muted).line_height(px(13.0))),
                self.card().child(self.recovery(app, status, cx)),
            ]
        };
        cards.push(self.sources(status));
        let advanced = Settings {
            balanced: true,
            ..*self
        };
        cards.push(advanced.advanced(app, status, cx));
        if let Some(outcome) = app.mutation.as_ref() {
            cards.push(self.outcome(outcome));
        }
        cards
    }

    fn bios(&self, app: &WinBattery, status: &StatusSnapshot, cx: &mut Context<WinBattery>) -> Div {
        let fresh = bios_controls::current_support(status, winbattery_core::now_ms());
        let enabled = status.policy != BiosPolicy::MonitorOnly;
        let policy = self.toggle(
            "policy",
            ["Disabled", "Enabled"],
            fresh.then_some(enabled),
            app.busy || !policy_available(status),
            cx,
            |app, on, cx| {
                if app.busy
                    || app.startup != Startup::Ready
                    || !app.status.as_ref().is_some_and(|s| {
                        policy_available(s) && (s.policy == BiosPolicy::MonitorOnly) == on
                    })
                {
                    return;
                }
                let policy = if on {
                    BiosPolicy::Always
                } else {
                    BiosPolicy::MonitorOnly
                };
                app.send(Request::SetPolicy { policy }, cx);
            },
        );
        let mut rows = vec![self.row(
            "Battery Limit",
            "Enabled firmware battery limit services",
            policy,
        )];
        rows.push(self.named_bios_control("Battery Care", Some(status), app.busy, cx));
        if matches!(status.conflict, ConflictState::Degraded { .. }) {
            let disabled = app.busy || !bios_controls::conflict_actionable(status);
            let actions = div()
                .flex()
                .flex_wrap()
                .gap(px(OPTION_GAP))
                .child(self.action("Retry", cx, disabled, |app, cx| {
                    app.resolve(ConflictResolution::Retry, cx)
                }))
                .child(self.action("Use BIOS", cx, disabled, |app, cx| {
                    app.resolve(ConflictResolution::UseBios, cx)
                }));
            rows.push(self.row(
                "Firmware conflict",
                format!(
                    "{} Use BIOS switches to monitoring only.",
                    bios_controls::retry_guidance(status)
                ),
                actions,
            ));
        } else if status.provider_error.is_some() {
            rows.push(self.row(
                "Firmware check",
                bios_controls::retry_guidance(status),
                self.action(
                    "Retry",
                    cx,
                    app.busy || !bios_controls::retry_available(status),
                    WinBattery::retry_firmware,
                ),
            ));
        }
        let mut card = self.section("BIOS settings", rows);
        if let Some(reason) = bios_controls::restore_block(Some(status)) {
            card = card.child(body_text(reason, 11, self.p.warning));
        }
        if let Some(error) = &status.inventory_error {
            card = card.child(body_text(
                format!("Inventory unavailable: {error}"),
                11,
                self.p.warning,
            ));
        }
        card
    }

    fn named_bios_control(
        &self,
        name: &'static str,
        status: Option<&StatusSnapshot>,
        busy: bool,
        cx: &mut Context<WinBattery>,
    ) -> Div {
        if let Some(status) = status {
            if let Some(control) = status
                .bios_controls
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(name))
            {
                return self.bios_control(control, status, busy, cx);
            }
        }
        self.row(
            name,
            if status.is_some_and(bios_controls::inventory_confirmed) {
                "Not reported by this firmware."
            } else {
                "Firmware setting unverified."
            },
            self.toggle(name, ["Disabled", "Enabled"], None, true, cx, |_, _, _| {}),
        )
    }

    fn advanced(
        &self,
        app: &WinBattery,
        status: Option<&StatusSnapshot>,
        cx: &mut Context<WinBattery>,
    ) -> Div {
        use winbattery_core::bios::BiosAuthentication as Auth;
        let fresh = status.filter(|s| bios_controls::inventory_confirmed(s));
        let auth_state = fresh.map(|s| s.bios_authentication).unwrap_or_default();
        let auth = match auth_state {
            Auth::Unknown => "Unknown",
            Auth::NotRequired => "Not required",
            Auth::Required => "Required",
            Auth::Authenticated => "Authenticated",
        };
        let description = match auth_state {
            Auth::Unknown => "BIOS authentication state is unavailable.",
            Auth::NotRequired => "This firmware does not require a password.",
            Auth::Required => "Authenticate to enable firmware edits.",
            Auth::Authenticated => "Verified by the service for this session.",
        };
        let p = self.p;
        let control = if auth_state == Auth::Required {
            let can = app.can_authenticate_bios() && !app.busy;
            let button = div()
                .id("authenticate-bios")
                .w(px(116.0))
                .h(px(36.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(tokens::RADIUS_8))
                .border_1()
                .border_color(rgba(p.border))
                .bg(rgba(p.surface_hover))
                .tab_index(next_tab())
                .child(body_text("Authenticate", 12, p.text));
            let button = focus_ring(button, p);
            let button = if can {
                activate(
                    button
                        .cursor_pointer()
                        .hover(move |s| s.bg(rgba(p.bg)))
                        .active(|s| s.opacity(0.75)),
                    cx,
                    Rc::new(WinBattery::open_bios_auth),
                )
            } else {
                button.opacity(0.55)
            };
            div().flex().items_center().justify_end().child(button)
        } else if auth_state == Auth::Authenticated {
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    gpui::svg()
                        .path("icons/circle-check.svg")
                        .size(px(18.0))
                        .flex_shrink_0()
                        .text_color(rgba(p.success)),
                )
                .child(self.value(auth))
        } else {
            self.value(auth).font_family(tokens::FONT_NUMBER)
        };
        let remaining = fresh
            .and_then(|s| {
                s.bios_controls
                    .iter()
                    .find(|c| c.name.eq_ignore_ascii_case("Battery Remaining Time"))
            })
            .map_or("Unknown", |c| match c.current.as_str() {
                "Enable" => "Enabled",
                "Disable" => "Disabled",
                "" => "Unknown",
                other => other,
            });
        let mut rows = vec![
            self.row("BIOS Authentication", description, control),
            self.named_bios_control("Adaptive Battery Extender", status, app.busy, cx),
            self.row(
                "Battery Remaining Time",
                "Reported by the service. This firmware setting is read-only.",
                self.value(remaining.to_owned())
                    .font_family(tokens::FONT_NUMBER),
            ),
        ];
        if let Some(status) = fresh {
            for control in &status.bios_controls {
                if control.blocked_reason.is_none()
                    && ![
                        "Battery Care",
                        "Adaptive Battery Extender",
                        "Adaptive Battery Extender Status",
                        "Battery Remaining Time",
                    ]
                    .iter()
                    .any(|name| control.name.eq_ignore_ascii_case(name))
                {
                    rows.push(self.bios_control(control, status, app.busy, cx));
                }
            }
        }
        self.section("Advanced Settings", rows)
    }

    fn bios_control(
        &self,
        control: &BiosControl,
        status: &StatusSnapshot,
        busy: bool,
        cx: &mut Context<WinBattery>,
    ) -> Div {
        let blocked = bios_controls::control_block(status, control, busy);
        let known = bios_controls::inventory_confirmed(status);
        let mut row = if let Some([off, on]) = binary_choices(control) {
            let selected = if !known {
                None
            } else if control.current == off {
                Some(false)
            } else if control.current == on {
                Some(true)
            } else {
                None
            };
            let id = control.id.clone();
            let values = [off.to_owned(), on.to_owned()];
            let toggle = self.toggle(
                &format!("bios-{id}"),
                ["Disabled", "Enabled"],
                selected,
                blocked.is_some(),
                cx,
                move |app, on, cx| {
                    app.request_bios_edit(&id, &values[usize::from(on)], cx);
                },
            );
            self.row(
                control.name.clone(),
                "Choices come from the service. A change needs confirmation and a firmware read-back.",
                toggle,
            )
        } else {
            let choices = div()
                .flex()
                .flex_wrap()
                .gap(px(OPTION_GAP))
                .when(!self.align_start, |d| d.justify_end())
                .children(control.possible.iter().enumerate().map(|(index, value)| {
                    let selected = known && value == &control.current;
                    let button = self.option(
                        format!("bios-{}-{index}", control.id),
                        value.clone(),
                        selected,
                        false,
                    );
                    if blocked.is_some() {
                        return button.opacity(0.55);
                    }
                    let id = control.id.clone();
                    let value = value.clone();
                    activate(
                        self.interactive(button, selected),
                        cx,
                        Rc::new(move |app, cx| app.request_bios_edit(&id, &value, cx)),
                    )
                }));
            let current = if known && !control.current.is_empty() {
                &control.current
            } else {
                "Unknown"
            };
            self.row(
                control.name.clone(),
                format!("Current: {current}. Changes require confirmation and firmware read-back."),
                choices,
            )
        };
        if let Some(rec) = control.recommendation.as_ref().filter(|_| known) {
            row = div().child(row).child(
                body_text(
                    format!(
                        "Verified recommendation: {}. Applies to: {}. Reason: {}. Evidence: {}",
                        rec.value, rec.applicability, rec.rationale, rec.evidence
                    ),
                    11,
                    self.p.muted,
                )
                .pb(px(ROW_PADDING)),
            );
        }
        if let Some(reason) = blocked.filter(|reason| {
            !busy
                && !(status.bios_authentication
                    == winbattery_core::bios::BiosAuthentication::Required
                    && reason == winbattery_core::bios::AUTH_REQUIRED)
                && status.inventory_error.is_none()
                && bios_controls::restore_block(Some(status)).is_none()
        }) {
            row = div()
                .child(row)
                .child(body_text(reason, 11, self.p.warning).pb(px(ROW_PADDING)));
        }
        row
    }

    fn sources(&self, status: Option<&StatusSnapshot>) -> Div {
        let current = status.filter(|s| s.reading_is_current(winbattery_core::now_ms()));
        let state = current.and_then(|s| s.state.as_ref());
        let report = current
            .filter(|s| s.charging.at_ms == s.updated_at_ms)
            .map(|s| &s.charging);
        let missing = if status.is_some_and(|s| s.state.is_some()) && state.is_none() {
            "Stale"
        } else {
            "Unavailable"
        };
        let adapter = state.map_or(missing, |s| {
            if s.ac_online {
                "Attached"
            } else {
                "Not attached"
            }
        });
        let mut rows = vec![self.reading(
            "Adapter",
            "Observed at the same moment as the battery state.",
            adapter,
        )];
        if status.is_some_and(|s| s.provider.is_some()) {
            let windows = state.map_or(missing, |s| {
                windows_word(report.and_then(|r| r.windows_code).or(s.windows_code))
            });
            rows.push(self.reading("Windows", "Windows power state for that sample.", windows));
        }
        let trend = match report.and_then(trend_reading) {
            Some((rate, seconds)) => div()
                .flex()
                .gap(px(4.0))
                .child(
                    self.value(format!("{rate:+.1}%/h"))
                        .font_family(tokens::FONT_NUMBER),
                )
                .child(self.value("over"))
                .child(
                    self.value(format!("{seconds}s"))
                        .font_family(tokens::FONT_NUMBER),
                ),
            None => self.value(if state.is_some() {
                "Measuring"
            } else {
                missing
            }),
        };
        rows.push(self.row(
            "Capacity trend",
            "Change across the last samples; a gap is not a zero.",
            trend,
        ));
        if let Some(r) = report.filter(|r| r.contradicted) {
            rows.push(self.reading(
                "Conflict",
                "Signals disagree for the current sample.",
                contradiction_line(r),
            ));
        }
        self.section("Charging sources", rows)
    }

    fn outcome(&self, outcome: &MutationOutcome) -> Div {
        let mut rows = vec![
            self.row(
                "Result",
                outcome.message.clone(),
                self.value(
                    outcome
                        .code
                        .map(|code| code.to_string())
                        .unwrap_or_default(),
                ),
            ),
        ];
        for (name, description, step) in [
            (
                "Persistence",
                "Saving the requested setting.",
                outcome.persistence,
            ),
            (
                "Firmware",
                "Applying the requested change.",
                outcome.firmware,
            ),
            (
                "Read-back",
                "Confirming the result from firmware.",
                outcome.read_back,
            ),
        ] {
            rows.push(self.reading(name, description, bios_controls::step_name(step)));
        }
        self.section("Last change", rows)
    }
}

fn policy_available(status: &StatusSnapshot) -> bool {
    bios_controls::current_support(status, winbattery_core::now_ms())
        && status.provider_error.is_none()
        && !matches!(
            status.conflict,
            ConflictState::Degraded { .. } | ConflictState::OverrideSuspected { .. }
        )
}

fn binary_choices(control: &BiosControl) -> Option<[&str; 2]> {
    let [a, b] = control.possible.as_slice() else {
        return None;
    };
    for (off, on) in [
        ("disabled", "enabled"),
        ("off", "on"),
        ("disable", "enable"),
    ] {
        if a.eq_ignore_ascii_case(off) && b.eq_ignore_ascii_case(on) {
            return Some([a, b]);
        }
        if b.eq_ignore_ascii_case(off) && a.eq_ignore_ascii_case(on) {
            return Some([b, a]);
        }
    }
    None
}

fn trend_reading(report: &ChargingReport) -> Option<(f32, u64)> {
    report
        .trend_percent_per_hour
        .filter(|rate| rate.is_finite() && !report.trend_gap && report.window_ms >= 1000)
        .map(|rate| (rate, report.window_ms / 1000))
}

fn windows_word(code: Option<u16>) -> &'static str {
    match code {
        Some(1) => "On battery",
        Some(2) => "AC connected",
        Some(3) => "Fully charged",
        Some(4) => "Low battery",
        Some(5) => "Critical battery",
        Some(6..=9) => "Charging",
        Some(11) => "Partially charged",
        _ => "No reading",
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

/// The overlay button is the only progress report for authentication, so each
/// attempt state must keep its own wording.
fn bios_auth_label(state: BiosAuthState) -> &'static str {
    match state {
        BiosAuthState::Idle => "Authenticate",
        BiosAuthState::Busy => "Authenticating…",
        BiosAuthState::Success => "Authenticated",
        BiosAuthState::Rejected => "Authentication failed",
        BiosAuthState::Unconfirmed => "Unable to verify",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bios_auth_button_names_every_attempt_state() {
        for (state, label) in [
            (BiosAuthState::Idle, "Authenticate"),
            (BiosAuthState::Busy, "Authenticating…"),
            (BiosAuthState::Success, "Authenticated"),
            (BiosAuthState::Rejected, "Authentication failed"),
            (BiosAuthState::Unconfirmed, "Unable to verify"),
        ] {
            assert_eq!(bios_auth_label(state), label);
        }
    }

    #[test]
    fn bios_choices_keep_the_exact_firmware_spelling_and_order_off_first() {
        let mut control = BiosControl {
            id: "care".into(),
            name: "Care".into(),
            current: "ON".into(),
            possible: vec!["ON".into(), "Off".into()],
            blocked_reason: None,
            recommendation: None,
        };
        assert_eq!(binary_choices(&control), Some(["Off", "ON"]));
        control.possible.push("Auto".into());
        assert_eq!(binary_choices(&control), None);
        control.possible.remove(0);
        assert_eq!(binary_choices(&control), None);
    }

    #[test]
    fn adapter_presence_does_not_prove_windows_charging_state() {
        assert_eq!(windows_word(None), "No reading");
        assert_eq!(windows_word(Some(2)), "AC connected");
    }

    #[test]
    fn zero_trend_needs_a_real_unbroken_window() {
        let mut report = ChargingReport {
            trend_percent_per_hour: Some(0.0),
            ..Default::default()
        };
        assert_eq!(trend_reading(&report), None);
        report.window_ms = 180_000;
        assert_eq!(trend_reading(&report), Some((0.0, 180)));
        report.trend_gap = true;
        assert_eq!(trend_reading(&report), None);
    }
}
