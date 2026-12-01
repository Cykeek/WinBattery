#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// The window is a Windows shell citizen (tray, DWM, elevation) and the pipe
// client speaks to a Windows service; there is no other host.
#[cfg(not(windows))]
compile_error!(
    "WinBattery targets Windows only: the window, tray and service protocol are Windows-native."
);

mod bios_controls;
mod bootstrap;
mod client;
mod prefs;
mod reply_order;
mod single;
mod tray;
mod tray_icon;

use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use bootstrap::Startup;
use gpui::prelude::*;
use gpui::{
    Application, Bounds, Context, Div, ElementId, FocusHandle, FontWeight, IntoElement,
    MouseButton, Render, ScrollHandle, SharedString, Stateful, Window, WindowAppearance,
    WindowBackgroundAppearance, WindowBounds, WindowControlArea, WindowOptions, div, px, rgba,
    size,
};
use prefs::ExitBehavior;
use winbattery_core::charge::ChargeMode;
use winbattery_core::charging::{ChargeFlow, ChargingReport, Signal};
use winbattery_core::conflict::{ConflictResolution, ConflictState, DegradedReason};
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
    page: Page,
    status: Option<StatusSnapshot>,
    error: Option<String>,
    notice: Option<String>,
    replies: reply_order::ReplyOrder,
    mutation: Option<MutationOutcome>,
    bios_edit: Option<bios_controls::PendingEdit>,
    /// True while a request is in flight; controls are disabled meanwhile so a
    /// slow service cannot queue up work behind a repeated click.
    busy: bool,
    /// How far the service lifecycle got before the window opened.
    startup: Startup,
    /// A restore asks once: the confirm strip replaces the button until the
    /// owner either commits or cancels.
    confirm_restore: bool,
    /// A limit that would leave the pack stranded above it asks once, for the
    /// same reason: the move is legal but its effect is not the one the pre-set
    /// implies, so the owner confirms it with the consequence in view.
    confirm_stop: Option<u8>,
    /// What the title-bar close button does; persisted in %LOCALAPPDATA%.
    exit_behavior: ExitBehavior,
    /// The window holds this while no control does: it is where Tab starts from,
    /// so the keyboard can reach the page without a preceding click.
    focus: FocusHandle,
    focus_seeded: bool,
    /// Where the page is scrolled to, so the edge can show how much is left.
    scroll: ScrollHandle,
}

impl WinBattery {
    fn new(cx: &mut Context<Self>) -> Self {
        // Capture-only seam: visual verification opens Settings directly so a
        // screenshot never depends on synthesising a click.
        let page = match std::env::var("BG_START_PAGE").as_deref() {
            Ok("settings") => Page::Settings,
            _ => Page::Home,
        };

        let mut app = Self {
            page,
            status: None,
            error: None,
            notice: None,
            replies: reply_order::ReplyOrder::default(),
            mutation: None,
            bios_edit: None,
            busy: true,
            startup: Startup::Starting,
            // Capture-only seam: the confirm strip only exists after a click,
            // and a screenshot must not depend on synthesising one.
            confirm_restore: std::env::var("BG_CONFIRM_RESTORE").is_ok(),
            // Capture-only seam: the strand strip is the same kind of state.
            confirm_stop: std::env::var("BG_CONFIRM_STOP")
                .ok()
                .and_then(|value| value.trim().parse().ok()),
            exit_behavior: prefs::load_exit_behavior(),
            focus: cx.focus_handle(),
            focus_seeded: false,
            scroll: ScrollHandle::new(),
        };
        tray::set_keep_running(app.exit_behavior == ExitBehavior::Tray);
        // Capture-only seam: the segmented control cannot be clicked from a
        // script, so this runs its handler to prove the persist-and-apply path.
        if let Ok(value) = std::env::var("BG_SET_EXIT") {
            let behavior = match value.as_str() {
                "exit" => ExitBehavior::Exit,
                _ => ExitBehavior::Tray,
            };
            app.set_exit_behavior(behavior, cx);
        }
        app.ensure_service(cx);
        app.refresh(cx);
        app.start_polling(cx);
        app
    }

    fn apply_status(&mut self, result: Result<Response, String>) {
        match result {
            Ok(Response::Status(status)) => {
                if let Err(error) = client::require_protocol(status.protocol_version) {
                    self.status = None;
                    self.error = Some(error);
                    return;
                }
                self.status = Some(status);
                self.error = None;
            }
            Ok(Response::Error { message }) => {
                self.error = Some(message);
                self.status = None;
            }
            Ok(_) => {
                self.error = Some("The service returned no status snapshot.".into());
                self.status = None;
            }
            Err(error) => {
                self.error = Some(error);
                self.status = None;
            }
        }
    }

    fn apply_action(&mut self, epoch: u64, result: Result<Response, String>, mutating: bool) {
        let error = match result {
            Ok(Response::Mutation(outcome)) => {
                let error = bios_controls::mutation_error(&outcome);
                self.mutation = Some(outcome);
                error
            }
            Ok(Response::Error { message }) => Some(message),
            Ok(_) if mutating => {
                let message = "Outcome unknown: the service returned no mutation details. Refresh before deciding what to do; do not retry automatically.".to_string();
                self.mutation = Some(bios_controls::unknown_outcome(message.clone()));
                Some(message)
            }
            Err(error) => {
                if mutating {
                    self.mutation = Some(bios_controls::unknown_outcome(error.clone()));
                }
                Some(error)
            }
            Ok(Response::Exported { path }) => {
                self.notice = Some(format!("Diagnostics exported to {path}"));
                None
            }
            Ok(Response::Status(status)) => {
                self.status = Some(status);
                self.error = None;
                None
            }
            Ok(_) => None,
        };
        self.replies.finish_action(epoch, error);
    }

    /// Run `request` on the background executor, hand the result back on the UI
    /// thread, then refresh. The pipe is blocking, so calling it inline would
    /// freeze the window whenever the service is slow.
    fn dispatch(&mut self, request: Request, cx: &mut Context<Self>, then_refresh: bool) {
        if self.busy {
            return;
        }
        let mutating = client::is_mutation(&request);
        if mutating
            && !self
                .status
                .as_ref()
                .is_some_and(|status| client::require_protocol(status.protocol_version).is_ok())
        {
            self.replies.action_error =
                Some("No compatible service status. Refresh before changing settings.".into());
            cx.notify();
            return;
        }
        let epoch = self.replies.begin();
        self.notice = None;
        self.busy = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client::request(&request) })
                .await;

            let accepted = this
                .update(cx, |this, cx| {
                    if !this.replies.accepts(epoch) {
                        return false;
                    }
                    this.apply_action(epoch, result, mutating);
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
        let epoch = self.replies.begin();
        self.busy = true;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async { client::request(&Request::GetStatus) })
                .await;

            let _ = this.update(cx, |this, cx| {
                if !this.replies.accepts(epoch) {
                    return;
                }
                this.apply_status(result);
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
        self.send(Request::SetBand { stop }, cx);
    }

    /// A limit below the pack stops the charge here and cannot bring the pack
    /// down: the adapter keeps it where it is until the next battery session.
    /// That is worth one confirmation, because the pre-set reads as "settle at
    /// 80" and the pack will do no such thing.
    fn request_stop(&mut self, stop: u8, cx: &mut Context<Self>) {
        let status = self.status.as_ref();
        let percent = status
            .and_then(|status| status.state.as_ref())
            .filter(|state| state.percent_known)
            .map(|state| state.percent);
        let current = status.map(|status| status.band_stop);
        match percent {
            Some(percent) if percent > stop && current != Some(stop) => {
                self.confirm_stop = Some(stop);
                cx.notify();
            }
            _ => self.set_band(stop, cx),
        }
    }

    /// The confirmed half of `request_stop`: the owner saw the consequence.
    fn confirm_stop(&mut self, cx: &mut Context<Self>) {
        if let Some(stop) = self.confirm_stop.take() {
            self.set_band(stop, cx);
        }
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
        self.notice = None;
        self.dispatch(Request::ExportDiagnostics, cx, false);
    }

    fn set_exit_behavior(&mut self, behavior: ExitBehavior, cx: &mut Context<Self>) {
        self.exit_behavior = behavior;
        prefs::save_exit_behavior(behavior);
        tray::set_keep_running(behavior == ExitBehavior::Tray);
        cx.notify();
    }

    /// Install and start the service on the background executor, then tell the
    /// window what actually happened. The window must never claim a state the
    /// service has not reached.
    fn ensure_service(&mut self, cx: &mut Context<Self>) {
        if client::private_capture() {
            self.startup = Startup::Ready;
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async { bootstrap::ensure_service() })
                .await;

            let ready = outcome == Startup::Ready;
            let _ = this.update(cx, |this, cx| {
                this.startup = outcome;
                if ready {
                    this.refresh(cx);
                } else {
                    this.busy = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn start_polling(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(3)).await;
                let epoch =
                    match this.update(cx, |this, _| (!this.busy).then(|| this.replies.begin())) {
                        Ok(Some(epoch)) => epoch,
                        Ok(None) => continue,
                        Err(_) => break,
                    };
                let result = cx
                    .background_executor()
                    .spawn(async { client::request(&Request::GetStatus) })
                    .await;
                if this
                    .update(cx, |this, cx| {
                        if this.replies.accepts(epoch) {
                            this.apply_status(result);
                            cx.notify();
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
        let pad = if m.rail { 10.0 } else { 14.0 };
        // Below 900 the sidebar becomes an icon rail: the page needs the width
        // more than the labels do, and the icons still name the two pages.
        let brand = if m.rail {
            div()
                .flex()
                .justify_center()
                .py(px(10.0))
                .child(battery_mark(p))
        } else {
            div()
                .flex()
                .items_center()
                .gap_3()
                .px(px(8.0))
                .py(px(10.0))
                .child(battery_mark(p))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .child(txt("WinBattery", 13, p.text).font_weight(FontWeight::SEMIBOLD))
                        .child(txt("Charge limit", 10, p.muted)),
                )
        };
        let status = if m.rail {
            let color = if self.status.is_some() {
                p.success
            } else if self.error.is_some() {
                p.danger
            } else {
                p.warning
            };
            div()
                .flex()
                .justify_center()
                .py(px(10.0))
                .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(rgba(color)))
        } else {
            service_chip(self.status.as_ref(), self.error.as_ref(), p)
        };
        div()
            .w(px(m.sidebar))
            .h_full()
            .flex()
            .flex_col()
            .gap_1()
            .p(px(pad))
            .border_r(px(1.0))
            .border_color(rgba(p.border))
            .child(brand)
            .child(div().h(px(10.0)))
            .child(nav_item(
                "Home",
                "\u{E80F}",
                Page::Home,
                self.page == Page::Home,
                !m.rail,
                p,
                cx,
            ))
            .child(nav_item(
                "Settings",
                "\u{E713}",
                Page::Settings,
                self.page == Page::Settings,
                !m.rail,
                p,
                cx,
            ))
            .child(div().flex_1())
            .child(status)
    }

    fn titlebar(&self, p: Palette, window: &Window, cx: &mut Context<Self>) -> Div {
        let maximized = window.is_maximized();
        div()
            .h(px(46.0))
            .flex()
            .items_center()
            .flex_shrink_0()
            .child(
                // The drag strip stops before the controls. A caption area that
                // covered them would make the hit test answer HTCAPTION for the
                // buttons, so every click became a window drag and the control
                // never fired.
                div()
                    .id("titlebar-drag")
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag)
                    // The OS caption drag is the primary route; this is the same
                    // gesture for a frame where the caption hit test has not
                    // caught up with the pointer yet.
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move()),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr(px(6.0))
                    .child(caption_button(
                        WindowControlArea::Min,
                        "\u{E921}",
                        "Minimize",
                        p.surface_hover,
                        p,
                        cx,
                    ))
                    .child(caption_button(
                        WindowControlArea::Max,
                        if maximized { "\u{E923}" } else { "\u{E922}" },
                        if maximized { "Restore" } else { "Maximize" },
                        p.surface_hover,
                        p,
                        cx,
                    ))
                    .child(caption_button(
                        WindowControlArea::Close,
                        "\u{E8BB}",
                        "Close",
                        0xE81123FF,
                        p,
                        cx,
                    )),
            )
    }

    fn home(&self, m: &Metrics, p: Palette, cx: &mut Context<Self>) -> Div {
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
                .child(self.offline(p, cx))
                .when_some(self.replies.action_error.clone(), |this, error| {
                    this.child(txt(error, 11, p.danger))
                })
                .when_some(self.mutation.as_ref(), |this, outcome| {
                    this.child(bios_controls::outcome_card(outcome, p))
                });
        };

        let mut content = div()
            .flex()
            .flex_col()
            .gap(px(m.gap))
            .w_full()
            .child(page_title(
                "Home",
                "Keep the battery in its comfortable range.",
                p,
            ));

        if let Some(banner) = conflict_banner(status, self.busy, p, cx) {
            content = content.child(banner);
        }

        content = content
            .when_some(self.replies.action_error.clone(), |this, error| {
                this.child(txt(error, 11, p.danger))
            })
            .when_some(self.mutation.as_ref(), |this, outcome| {
                this.child(bios_controls::outcome_card(outcome, p))
            });

        content
            .child(hero(status, p, m.display))
            // What the pack is doing right now, then the rule, then the record.
            // The graph is read-only: nothing here writes firmware.
            .child(rate_card(status, p))
            // The two controls sit side by side once the page can afford it:
            // the band is the action, the firmware card is its explanation.
            .child(flow(
                vec![
                    band_card(status, self.busy, self.confirm_stop, p, cx),
                    bios_card(status, self.busy, p, cx),
                ],
                m.columns,
                m.gap,
            ))
            .child(daily_card(status, p))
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
            Startup::Failed(reason) => ("Service not running", reason.clone(), true),
            Startup::Unresponsive(reason) => ("Service not responding", reason.clone(), true),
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
                    |this, error| this.child(txt(error, 11, p.danger)),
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

        let service_state = match &self.startup {
            Startup::Starting => "Starting",
            Startup::Failed(_) => "Not running",
            Startup::Unresponsive(_) => "Not responding",
            Startup::Ready if self.status.is_some() => "Running",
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
                    .when_some(self.error.clone(), |this, error| {
                        this.child(status_row("Last error", error, p))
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
                        })
                        .when_some(bios_controls::pending_write_reason(status), |this, reason| {
                            this.child(txt(reason, 11, p.danger))
                        })
                        .when(bios_controls::retry_available(status), |this| {
                            this.child(txt(
                                "Retry checks firmware, then explicitly re-authorizes pending writes. No writes retry automatically.",
                                11,
                                p.warning,
                            ))
                            .child(secondary_button("Retry pending writes", p, cx, self.busy, |this, cx| {
                                this.retry_firmware(cx)
                            }))
                        }),
                ),
            );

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
                            .when(!self.confirm_restore, |this| {
                                this.child(secondary_button(
                                    "Restore firmware auto",
                                    p,
                                    cx,
                                    restore_disabled,
                                    |this, cx| {
                                        this.confirm_restore = true;
                                        cx.notify();
                                    },
                                ))
                            }),
                    )
                    // A write that hands control back to the firmware is not a
                    // one-click action: confirm, then commit.
                    .when(self.confirm_restore, |this| {
                        this.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(txt("Return charge control to HP firmware?", 11, p.danger))
                                .child(secondary_button("Cancel", p, cx, self.busy, |this, cx| {
                                    this.confirm_restore = false;
                                    cx.notify();
                                }))
                                .child(danger_button(
                                    "Restore",
                                    p,
                                    cx,
                                    restore_disabled,
                                    |this, cx| {
                                        this.confirm_restore = false;
                                        this.restore(cx);
                                    },
                                )),
                        )
                    })
                    .when_some(restore_block, |this, reason| {
                        this.child(txt(reason, 11, p.muted))
                    })
                    .when_some(self.notice.clone(), |this, notice| {
                        this.child(txt(notice, 11, p.success))
                    })
                    .when_some(self.error.clone(), |this, error| {
                        this.child(txt(error, 11, p.danger))
                    })
                    .when_some(self.replies.action_error.clone(), |this, error| {
                        this.child(txt(error, 11, p.danger))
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
                                self.exit_behavior,
                                p,
                                cx,
                            ))
                            .child(exit_button(
                                "Exit WinBattery",
                                ExitBehavior::Exit,
                                self.exit_behavior,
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
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let p = palette(dark);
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
                (
                    f32::from(viewport.width) / scale,
                    f32::from(viewport.height) / scale,
                )
            }
        };
        let m = Metrics::new(root_w, root_h);

        // The window holds focus until a control takes it, so the first Tab lands
        // on the first control instead of nowhere.
        if !self.focus_seeded {
            self.focus_seeded = true;
            let focus = self.focus.clone();
            cx.defer_in(window, move |_this, window, _cx| window.focus(&focus));
        }
        TAB_STOP.store(0, Ordering::Relaxed);
        CAPTION_TAB.store(100, Ordering::Relaxed);

        div()
            .w(px(root_w))
            .h(px(root_h))
            .flex()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "tab" if event.keystroke.modifiers.shift => window.focus_prev(),
                    "tab" => window.focus_next(),
                    "escape" if this.bios_edit.is_some() => {
                        this.bios_edit = None;
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .bg(rgba(p.bg))
            .text_color(rgba(p.text))
            .font_family("Segoe UI Variable Text")
            .child(self.sidebar(&m, p, cx))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(self.titlebar(p, window, cx))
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
                                    .track_scroll(&self.scroll)
                                    .overflow_scroll()
                                    // A scroll box lays its child out in a row by
                                    // default, which sizes the page to its content
                                    // instead of the window; the column makes the
                                    // cards fit the pane.
                                    .flex()
                                    .flex_col()
                                    // Past the design class the column stops growing and
                                    // centres, so a maximized window never stretches the
                                    // cards to the full screen width.
                                    .items_center()
                                    .py(px(m.gap))
                                    .child(
                                        // The gutter lives on the content, not on the
                                        // scroll box: padding on a scroll container is
                                        // not subtracted from its child's width, and the
                                        // cards would run off the right edge.
                                        // The pane is measured from the window and
                                        // given an exact width: a stretched child keeps
                                        // its unpadded width here and would push the
                                        // right gutter off the glass.
                                        div().w(px(m.content)).mx(px(m.gutter)).child(match page {
                                            Page::Home => self.home(&m, p, cx),
                                            Page::Settings => self.settings(&m, p, cx),
                                        }),
                                    ),
                            )
                            .children(scroll_thumb(&self.scroll, p)),
                    ),
            )
    }
}

/// Tab order for the frame being built: numbers are handed out in build order,
/// so Tab walks the page the way it reads instead of the order the trees mount.
static TAB_STOP: AtomicIsize = AtomicIsize::new(0);
/// Caption buttons sort after the page, so Tab leaves the window controls last.
static CAPTION_TAB: AtomicIsize = AtomicIsize::new(100);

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
struct Metrics {
    sidebar: f32,
    gutter: f32,
    content: f32,
    columns: usize,
    display: u32,
    gap: f32,
    rail: bool,
}

impl Metrics {
    fn new(width: f32, height: f32) -> Self {
        // One ladder, four classes: icon rail, single column, two columns, and
        // a wider measure for a maximized display. The sidebar label is the
        // first thing to go when width is short, because the page matters more.
        let (sidebar, gutter, max, columns, display, rail) = if width < 900.0 {
            (76.0, 18.0, 760.0, 1, 40, true)
        } else if width < 1100.0 {
            (220.0, 24.0, 900.0, 1, 52, false)
        } else if width < 1600.0 {
            (220.0, 28.0, 1120.0, 2, 52, false)
        } else {
            (240.0, 32.0, 1180.0, 2, 56, false)
        };
        let content = (width - sidebar - gutter * 2.0).clamp(320.0, max);
        // A short window tightens the page before it starts scrolling, so the
        // top of Home survives the minimum height in one screen.
        let (gap, display) = if height < 620.0 {
            (12.0, display.min(44))
        } else {
            (16.0, display)
        };
        Self {
            sidebar,
            gutter,
            content,
            columns,
            display,
            gap,
            rail,
        }
    }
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

fn nav_item(
    id: &'static str,
    glyph: &'static str,
    page: Page,
    active: bool,
    labels: bool,
    p: Palette,
    cx: &mut Context<WinBattery>,
) -> Stateful<Div> {
    let button = div()
        .id(ElementId::Name(id.into()))
        .tab_index(next_tab())
        .w_full()
        .flex()
        .items_center()
        .gap_3()
        // One pixel less than the design, because the reserved hairline owns it:
        // the row keeps its exact size and the ring costs no layout.
        .px(px(if labels { 9.0 } else { 0.0 }))
        .py(px(if labels { 7.0 } else { 8.0 }))
        .rounded(px(7.0))
        .border_1()
        .border_color(rgba(0x00000000))
        .cursor_pointer()
        .focus(move |style| style.border_color(rgba(p.text)))
        .when(!labels, |this| this.justify_center())
        .when(active, |this| {
            this.bg(rgba(p.surface)).text_color(rgba(p.text))
        })
        .when(!active, |this| {
            this.text_color(rgba(p.muted))
                .hover(move |style| style.bg(rgba(p.surface)).text_color(rgba(p.text)))
        })
        .child(
            div()
                .font_family("Segoe Fluent Icons")
                .text_size(px(13.0))
                .child(glyph),
        )
        .when(labels, |this| {
            this.child(div().text_size(px(12.0)).child(id))
        });

    activate(
        button,
        cx,
        Rc::new(move |this: &mut WinBattery, cx: &mut Context<WinBattery>| {
            this.page = page;
            cx.notify();
        }),
    )
}

fn hero(status: &StatusSnapshot, p: Palette, display: u32) -> Div {
    let state = status.state.as_ref();
    let percent = state.map(|state| state.percent).unwrap_or(0);
    let mode = state.map(|state| state.mode).unwrap_or(ChargeMode::Auto);
    let ac_online = state.map(|state| state.ac_online).unwrap_or(false);
    // No state means no measurement: an em dash, never a confident zero.
    let percent_known = state.map(|state| state.percent_known).unwrap_or(false);
    let report = &status.charging;
    // A service that predates the detector sends no report; fall back to the
    // firmware bit rather than claiming the pack is quiet.
    let measured = report.at_ms > 0;
    let charging = if measured {
        report.flow == ChargeFlow::Charging
    } else {
        state.map(|state| state.charging).unwrap_or(false)
    };
    let discharging = measured && report.flow == ChargeFlow::Discharging;
    let stop = status.band_stop;
    let resume = status.band_resume;
    let holding = mode == ChargeMode::Inhibit;
    let monitoring = status.effective == EffectiveMode::Monitor;
    let above = percent_known && percent > stop;
    // A reading older than three poll intervals means the worker stopped
    // reading the pack. What is on screen is then history, and it has to say
    // so instead of passing for the current charge.
    let age_ms = winbattery_core::now_ms().saturating_sub(status.updated_at_ms);
    let current_reading = status.reading_is_current(winbattery_core::now_ms());

    // The chip reports the outcome, not the intent. A stop that was written and
    // did not take is a failure the owner must see at a glance, so "charging"
    // while inhibited reads as a fault, not as success.
    let headline = if state.is_none() {
        "No battery data"
    } else if status.last_error.is_some() {
        "Battery state unverified"
    } else if !current_reading {
        "Battery data is stale"
    } else if monitoring {
        "Monitoring only"
    } else if holding && charging && above {
        "Charging above limit"
    } else if holding && charging {
        "Charging while held"
    } else if holding && !discharging {
        "Charging stopped"
    } else if charging {
        "Charging"
    } else if discharging || !ac_online {
        "On battery"
    } else {
        "Ready"
    };
    let headline_color = if state.is_none() {
        p.muted
    } else if !current_reading || monitoring {
        p.warning
    } else if holding && charging {
        p.danger
    } else if holding {
        p.success
    } else if charging {
        p.accent
    } else if discharging || !ac_online {
        p.muted
    } else {
        p.text
    };

    // Percentages, not pixels: the bar has to survive the minimum window width.
    let fill = percent.min(100) as f32 / 100.0;
    let stop_fraction = stop.min(100) as f32 / 100.0;
    // The bar reports charge, not the state: the chip already carries the
    // state word, and a warning-yellow bar at 100% reads as a fault.
    let bar_color = p.accent;
    let percent_text = if percent_known {
        format!("{percent}")
    } else {
        "—".to_string()
    };

    card(p).child(
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(display as f32))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(percent_text),
                            )
                            .child(txt("%", (display as f32 * 0.42).round() as u32, p.muted)),
                    )
                    .child(chip(headline, headline_color)),
            )
            .child(
                div()
                    .relative()
                    .w_full()
                    .h(px(18.0))
                    .child(
                        div()
                            .absolute()
                            .top(px(4.0))
                            .left(px(0.0))
                            .right(px(0.0))
                            .h(px(10.0))
                            .bg(rgba(p.border))
                            .rounded_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(4.0))
                            .left(px(0.0))
                            .w(gpui::relative(fill))
                            .h(px(10.0))
                            .bg(rgba(bar_color))
                            .rounded_full(),
                    )
                    // The limit marker needs its own outline: a bare 2 px
                    // line disappears into the fill once the battery is full.
                    .child(
                        div()
                            .absolute()
                            .top(px(3.0))
                            .left(gpui::relative(stop_fraction))
                            .ml(px(-1.5))
                            .w(px(5.0))
                            .h(px(12.0))
                            .bg(rgba(p.bg))
                            .rounded_full(),
                    )
                    .child(
                        div()
                            .absolute()
                            .top(px(3.0))
                            .left(gpui::relative(stop_fraction))
                            .w(px(2.0))
                            .h(px(12.0))
                            .bg(rgba(p.text))
                            .rounded_full(),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .child(txt("0%", 11, p.muted))
                    .child(txt(
                        if !current_reading {
                            format!("Limit {stop}% · unverified")
                        } else if monitoring {
                            // "HP controls charging" claimed a limit that was
                            // not applied: at 100% under an 80% limit it read
                            // as a promise beside a bar full past the marker.
                            format!("Limit {stop}% · not enforced")
                        } else {
                            format!("Stop {stop}% · resume {resume}%")
                        },
                        11,
                        p.muted,
                    ))
                    .child(txt("100%", 11, p.muted)),
            )
            .when(!current_reading && state.is_some(), |this| {
                this.child(txt(
                    format!("Last battery reading is {}s old", age_ms / 1000),
                    11,
                    p.warning,
                ))
            })
            .when_some(status.last_error.clone(), |this, error| {
                this.child(txt(error, 11, p.warning))
            })
            // The rule card below already quotes Windows when the two agree.
            // Here it is printed only when they do not, because that is the one
            // case the owner cannot see anywhere else.
            .when(
                current_reading
                    && report
                        .evidence
                        .iter()
                        .any(|signal| matches!(signal, Signal::WindowsDisagrees { .. })),
                |this| {
                    this.child(txt(
                        windows_disagreement_line(report, charging),
                        11,
                        p.warning,
                    ))
                },
            )
            .when(current_reading && report.contradicted, |this| {
                this.child(txt(contradiction_line(report), 11, p.danger))
            }),
    )
}

/// Windows' own word, quoted rather than paraphrased, so the owner can compare
/// it with the app instead of trusting either.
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

fn windows_disagreement_line(report: &ChargingReport, firmware_charging: bool) -> String {
    let firmware = if firmware_charging {
        "charging"
    } else {
        "not charging"
    };
    let windows = match report.windows_code {
        Some(6..=9) => "charging",
        Some(1) => "on battery",
        Some(3) => "fully charged",
        _ => "not charging",
    };
    format!("Windows: {windows} · firmware reports {firmware}")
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
fn rate_card(status: &StatusSnapshot, p: Palette) -> Div {
    let series = &status.rate;
    let current = series.points.last().map(|point| point.percent_per_hour);
    let (value, unit) = match current {
        Some(value) => (format!("{value:.1}"), "%/h"),
        None => ("Collecting".to_string(), ""),
    };
    let color = match current {
        Some(value) if value >= 0.0 => p.accent,
        Some(_) => p.text,
        None => p.muted,
    };
    let state = match status.charging.flow {
        ChargeFlow::Charging => "charging",
        ChargeFlow::Held => "held at the limit",
        ChargeFlow::Discharging => "on battery",
        ChargeFlow::Idle => "idle",
        ChargeFlow::Unknown => "measuring",
    };
    let subtitle = if status.state.is_none() {
        "No battery reading yet.".to_string()
    } else if !status.reading_is_current(winbattery_core::now_ms()) {
        "Last measured rate; current battery state is unavailable.".to_string()
    } else if current.is_some() {
        format!("{state} · measured over the last 15 minutes")
    } else {
        format!("{state} · a rate needs a few minutes of readings")
    };

    card(p).child(
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .child(txt("Charge rate", 14, p.text).font_weight(FontWeight::MEDIUM))
                    .child(
                        div()
                            .flex()
                            .items_end()
                            .gap_1()
                            .child(txt(value, 20, color).font_weight(FontWeight::SEMIBOLD))
                            .child(txt(unit, 13, p.muted)),
                    ),
            )
            .child(rate_chart(series, p))
            .child(txt(subtitle, 11, p.muted)),
    )
}

/// Bars either side of a zero line: gains above, losses below. The scale is
/// floored so a quiet pack is not drawn as a violent one.
fn rate_chart(series: &RateSeries, p: Palette) -> Div {
    const BARS: usize = 48;
    const HALF: f32 = 30.0;

    let mut slots: Vec<Option<f32>> = vec![None; BARS];
    if let Some(newest) = series.points.last().map(|point| point.at_ms) {
        let window = series.window_ms.max(1);
        for point in &series.points {
            let age = newest.saturating_sub(point.at_ms);
            if age > window {
                continue;
            }
            let index = BARS - 1 - ((age * BARS as u64 / window) as usize).min(BARS - 1);
            slots[index] = Some(point.percent_per_hour);
        }
    }
    let peak = slots
        .iter()
        .flatten()
        .fold(0.0f32, |peak, value| peak.max(value.abs()))
        .max(5.0);

    div()
        .relative()
        .w_full()
        .h(px(64.0))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .h_full()
                .w_full()
                .children(slots.into_iter().map(|slot| {
                    let (up, down) = match slot {
                        Some(value) if value > 0.0 => ((value / peak * HALF).max(2.0), 0.0),
                        Some(value) if value < 0.0 => (0.0, ((-value) / peak * HALF).max(2.0)),
                        Some(_) => (0.0, 0.0),
                        None => (0.0, 0.0),
                    };
                    div()
                        .flex_1()
                        .h_full()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .flex_1()
                                .w_full()
                                .flex()
                                .flex_col()
                                .justify_end()
                                .child(
                                    div().w_full().h(px(up)).rounded(px(2.0)).bg(rgba(p.accent)),
                                ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .w_full()
                                .flex()
                                .flex_col()
                                .justify_start()
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(down))
                                        .rounded(px(2.0))
                                        .bg(rgba(p.muted)),
                                ),
                        )
                })),
        )
        .child(
            div()
                .absolute()
                .top(px(31.0))
                .left(px(0.0))
                .right(px(0.0))
                .h(px(1.0))
                .bg(rgba(p.border)),
        )
}

/// The daily card. One column per calendar day, gains above the line and
/// losses below it. A day the service did not run is drawn empty and labelled
/// dim: a zero bar would claim the pack did nothing, and it was not watching.
fn daily_card(status: &StatusSnapshot, p: Palette) -> Div {
    const HALF: f32 = 44.0;
    let days = &status.history;
    let peak = days
        .iter()
        .filter(|day| day.samples > 0)
        .map(|day| day.charged.max(day.discharged))
        .fold(0.0f32, f32::max)
        .max(5.0);
    let count = days.len();

    let chart = div()
        .relative()
        .flex()
        .items_center()
        .gap(px(8.0))
        .h(px(96.0))
        .w_full()
        .children(days.iter().map(|day| {
            let (up, down) = if day.samples == 0 {
                (0.0, 0.0)
            } else {
                (
                    (day.charged / peak * HALF).max(if day.charged > 0.0 { 2.0 } else { 0.0 }),
                    (day.discharged / peak * HALF).max(if day.discharged > 0.0 {
                        2.0
                    } else {
                        0.0
                    }),
                )
            };
            div()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_end()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(34.0))
                                .h(px(up))
                                .rounded(px(3.0))
                                .bg(rgba(p.accent)),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_start()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(34.0))
                                .h(px(down))
                                .rounded(px(3.0))
                                .bg(rgba(p.muted)),
                        ),
                )
        }))
        .child(
            div()
                .absolute()
                .top(px(47.5))
                .left(px(0.0))
                .right(px(0.0))
                .h(px(1.0))
                .bg(rgba(p.border)),
        );

    let labels =
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .w_full()
            .children(days.iter().enumerate().map(|(index, day)| {
                let today = index + 1 == count;
                let label = if today {
                    "Today".to_string()
                } else {
                    day_of_month(&day.day)
                };
                let color = if day.samples == 0 {
                    p.muted
                } else if today {
                    p.text
                } else {
                    p.muted
                };
                div()
                    .flex_1()
                    .flex()
                    .justify_center()
                    .child(txt(label, 10, color))
            }));

    let caption = match days.last() {
        None => "No day recorded yet.".to_string(),
        Some(day) if day.samples == 0 => {
            "Today is not recorded yet; the record fills as the service reads.".to_string()
        }
        Some(day) => format!(
            "Today +{:.0} % charged · {:.0} % discharged · {}",
            day.charged,
            day.discharged,
            on_battery(day.bat_ms),
        ),
    };
    // The record is written only by the service, and the seal proves it was
    // not edited afterwards. When that proof fails, the card says so instead
    // of quietly drawing a line the owner cannot trust.
    let integrity = match status.record.state {
        RecordState::Modified | RecordState::Unreadable => Some(
            "The saved record did not match its seal. The old file was kept aside and a new record started, so earlier days are not shown."
                .to_string(),
        ),
        _ if status.record.incident_at_ms > 0 => Some(
            "The saved record was changed outside WinBattery. The old file was kept aside; only the days after that change are shown."
                .to_string(),
        ),
        _ => None,
    };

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
                    .child(txt("Daily charge", 14, p.text).font_weight(FontWeight::MEDIUM))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(legend("charged", p.accent, p))
                            .child(legend("discharged", p.muted, p)),
                    ),
            )
            .child(chart)
            .child(labels)
            .child(txt(caption, 11, p.muted))
            .when_some(integrity, |this, line| this.child(txt(line, 11, p.muted))),
    )
}

fn legend(label: &'static str, color: u32, p: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(div().w(px(8.0)).h(px(8.0)).rounded(px(2.0)).bg(rgba(color)))
        .child(txt(label, 10, p.muted))
}

fn day_of_month(day: &str) -> String {
    day.rsplit('-')
        .next()
        .and_then(|part| part.parse::<u32>().ok())
        .map(|date| date.to_string())
        .unwrap_or_default()
}

fn on_battery(ms: u64) -> String {
    let minutes = ms / 60_000;
    if minutes >= 60 {
        format!("{} h {:02} m on battery", minutes / 60, minutes % 60)
    } else {
        format!("{minutes} m on battery")
    }
}
fn band_card(
    status: &StatusSnapshot,
    busy: bool,
    confirm: Option<u8>,
    p: Palette,
    cx: &mut Context<WinBattery>,
) -> Div {
    let stop = status.band_stop;
    let resume = status.band_resume;
    let current_reading = status.reading_is_current(winbattery_core::now_ms());
    let above = status
        .state
        .as_ref()
        .map(|state| state.percent_known && state.percent > stop)
        .unwrap_or(false);
    // What the OS measured, not what the service asked for: the pack can sit
    // above the limit with the adapter still connected, and the owner needs
    // those two facts side by side to tell a working stop from a stuck one.
    let charging = status
        .state
        .as_ref()
        .map(|state| state.charging)
        .unwrap_or(false);
    let ac_online = status
        .state
        .as_ref()
        .map(|state| state.ac_online)
        .unwrap_or(false);
    // The rule in the numbers that are running, plus what it means right now.
    // Above the limit the sentence is a status, not a promise: a stop the pack
    // has not obeyed reads as a fault, and a stop that holds says so.
    let percent = status
        .state
        .as_ref()
        .filter(|state| state.percent_known)
        .map(|state| state.percent);
    let detail = if !current_reading {
        format!("Saved limit {stop}% · enforcement unverified until a fresh reading.")
    } else if status.effective == EffectiveMode::Monitor {
        format!("Monitor only: your {stop}% limit is not enforced.")
    } else if above && charging {
        format!("Above {stop}%: still charging. The firmware has not stopped it yet.")
    } else if above {
        format!("Above {stop}%: charging is stopped.")
    } else {
        format!("Stops at {stop}% and resumes at {resume}%.")
    };
    // The stop is not the settle. Nothing on the adapter lowers a pack, so the
    // only sentence that answers "why is it still at 82?" is the one that says
    // where the drop will come from.
    let settles = (current_reading && above && !charging && status.effective != EffectiveMode::Monitor).then(|| {
        format!(
            "It rests here on the adapter and settles only on battery; charging resumes below {resume}%."
        )
    });
    // Windows' own words, quoted: AC stays connected by design, so a stopped
    // charge reads as "not charging", never as "on battery".
    let measured = if !current_reading {
        String::new()
    } else if charging {
        "Windows: AC connected, charging".to_string()
    } else if ac_online {
        "Windows: AC connected, not charging".to_string()
    } else {
        "Windows: on battery".to_string()
    };

    card(p).child(
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(txt("Charge limit", 14, p.text).font_weight(FontWeight::MEDIUM))
            .child(
                div().flex().items_center().gap_1().children(
                    [80u8, 85, 90, 95]
                        .into_iter()
                        .map(|value| preset_button(value, value == stop, p, cx, busy)),
                ),
            )
            // One sentence, with the numbers that are actually running:
            // the rule and its values belong together, once.
            .child(txt(detail, 11, p.muted))
            .when_some(settles, |this, line| this.child(txt(line, 11, p.muted)))
            // A pre-set below the pack changes the rule but not the charge: ask
            // once, with the consequence in the sentence that asks.
            .when_some(confirm, |this, value| {
                let consequence = format!(
                    "Set the limit to {value}%? The pack is at {}% and will rest there until it drains below {}% on battery.",
                    percent.unwrap_or(stop),
                    value.saturating_sub(5),
                );
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(txt(consequence, 11, p.warning))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(secondary_button("Cancel", p, cx, busy, |this, cx| {
                                    this.confirm_stop = None;
                                    cx.notify();
                                }))
                                .child(primary_button("Set limit", p, cx, busy, |this, cx| {
                                    this.confirm_stop(cx);
                                })),
                        ),
                )
            })
            .when(!measured.is_empty(), |this| {
                this.child(txt(measured, 11, p.muted))
            }),
    )
}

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

fn conflict_banner(
    status: &StatusSnapshot,
    busy: bool,
    p: Palette,
    cx: &mut Context<WinBattery>,
) -> Option<Div> {
    match &status.conflict {
        ConflictState::Degraded { reason, .. } => {
            let (title, body) = match reason {
                DegradedReason::WriteRejected => (
                    "Firmware ignored the change",
                    "The last write did not stick. WinBattery has stopped enforcing.",
                ),
                DegradedReason::BiosOverride => (
                    "Firmware is overriding the limit",
                    "Charging rose past your limit. WinBattery has paused.",
                ),
            };
            Some(
                div()
                    .bg(rgba((p.danger & 0xFFFF_FF00) | 0x1A))
                    .border_1()
                    .border_color(rgba((p.danger & 0xFFFF_FF00) | 0x33))
                    .rounded(px(12.0))
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(txt(title, 13, p.danger).font_weight(FontWeight::MEDIUM))
                    .child(txt(body, 11, p.muted))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(primary_button("Use BIOS", p, cx, busy, |this, cx| {
                                this.resolve(ConflictResolution::UseBios, cx)
                            }))
                            .child(secondary_button("Retry", p, cx, busy, |this, cx| {
                                this.resolve(ConflictResolution::Retry, cx)
                            })),
                    ),
            )
        }
        ConflictState::OverrideSuspected { percent, .. } => Some(
            div()
                .bg(rgba((p.warning & 0xFFFF_FF00) | 0x1A))
                .border_1()
                .border_color(rgba((p.warning & 0xFFFF_FF00) | 0x33))
                .rounded(px(12.0))
                .p(px(16.0))
                .flex()
                .flex_col()
                .gap_1()
                .child(txt("Charging above the limit", 13, p.warning).font_weight(FontWeight::MEDIUM))
                .child(txt(
                    format!("Battery is at {percent}% while inhibit is active. Watching for firmware interference."),
                    11,
                    p.muted,
                )),
        ),
        _ => None,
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

fn service_chip(status: Option<&StatusSnapshot>, error: Option<&String>, p: Palette) -> Div {
    let (label, color) = if status.is_some() {
        ("Service connected", p.success)
    } else if error.is_some() {
        ("Service offline", p.danger)
    } else {
        ("Connecting…", p.warning)
    };

    div()
        .flex()
        .items_center()
        .gap_2()
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(7.0))
        .bg(rgba(p.surface))
        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(rgba(color)))
        .child(txt(label, 10, p.muted))
}

fn battery_mark(p: Palette) -> Div {
    div()
        .w(px(30.0))
        .h(px(30.0))
        .rounded(px(8.0))
        .bg(rgba(p.accent))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(15.0))
                .h(px(9.0))
                .border_1()
                .border_color(rgba(p.accent_text))
                .rounded(px(2.0))
                .p(px(1.0))
                .child(
                    div()
                        .h_full()
                        .w(px(8.0))
                        .bg(rgba(p.accent_text))
                        .rounded(px(1.0)),
                ),
        )
}

/// A caption button the platform owns. `window_control_area` makes the hit
/// test answer HTMINBUTTON / HTMAXBUTTON / HTCLOSE, so the OS performs the
/// click exactly as it does for a system caption: minimize, maximize/restore
/// with the snap-layout hover, and WM_CLOSE for close. The keyboard route posts
/// the same command, so pointer and keyboard converge on one implementation
/// instead of running two.
fn caption_button(
    area: WindowControlArea,
    glyph: &'static str,
    name: &'static str,
    hover: u32,
    p: Palette,
    cx: &mut Context<WinBattery>,
) -> Stateful<Div> {
    div()
        .id(ElementId::Name(SharedString::from(format!(
            "caption-{name}"
        ))))
        // After the page: window controls are the last stop, not the first thing
        // Tab finds on the way in from the sidebar.
        .tab_index(CAPTION_TAB.fetch_add(1, Ordering::Relaxed))
        .w(px(34.0))
        .h(px(30.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.0))
        .border_1()
        .border_color(rgba(0x00000000))
        .font_family("Segoe Fluent Icons")
        .text_size(px(11.0))
        .text_color(rgba(p.muted))
        .window_control_area(area)
        .focus(move |style| style.border_color(rgba(p.text)))
        .hover(move |style| style.bg(rgba(hover)).text_color(rgba(0xFFFFFFFF)))
        .child(glyph)
        // Pointer and keyboard run the same three actions. The window also
        // answers HTMINBUTTON/HTMAXBUTTON/HTCLOSE, so a click handled by the
        // OS never reaches this handler and a click handled here is the only
        // one that runs.
        .on_click(move |_, window, _| match area {
            WindowControlArea::Min => window.minimize_window(),
            WindowControlArea::Max => toggle_maximize(window),
            WindowControlArea::Close => post_close(window),
            WindowControlArea::Drag => {}
        })
        .on_key_down(
            cx.listener(move |_this, event: &gpui::KeyDownEvent, window, _cx| {
                if !activation_key(&event.keystroke.key) {
                    return;
                }
                match area {
                    WindowControlArea::Min => window.minimize_window(),
                    WindowControlArea::Max => toggle_maximize(window),
                    WindowControlArea::Close => post_close(window),
                    WindowControlArea::Drag => {}
                }
            }),
        )
}

/// Maximize and restore are two commands, not one. GPUI's zoom_window() only
/// ever asks for SW_MAXIMIZE, so a second press did nothing: the button has to
/// read the window state and ask for SC_RESTORE itself.
fn toggle_maximize(window: &Window) {
    if window.is_maximized() {
        post_syscommand(window, 0xF120); // SC_RESTORE
    } else {
        window.zoom_window();
    }
}

/// Posts one system-menu command, the same message the window menu sends.
fn post_syscommand(window: &Window, command: usize) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_SYSCOMMAND};

    let Some(hwnd) = native_hwnd(window) else {
        return;
    };
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(command), LPARAM(0));
    }
}

/// Sends the window the same WM_CLOSE the caption button sends, so the owner's
/// close preference is applied once, on the path the system menu also uses.
fn post_close(window: &Window) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

    let Some(hwnd) = native_hwnd(window) else {
        return;
    };
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// The one button that changes firmware ownership: red, never primary until
/// the owner has already been asked.
fn danger_button(
    label: &'static str,
    p: Palette,
    cx: &mut Context<WinBattery>,
    disabled: bool,
    action: impl Fn(&mut WinBattery, &mut Context<WinBattery>) + 'static,
) -> Stateful<Div> {
    let button = div()
        .id(ElementId::Name(SharedString::from(format!(
            "danger-{label}"
        ))))
        .tab_index(next_tab())
        .px(px(13.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(rgba(0x00000000))
        .bg(rgba(p.danger))
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .child(label);

    if disabled {
        return button.text_color(rgba(p.muted)).opacity(0.6);
    }

    activate(
        button
            .text_color(rgba(0xFFFFFFFF))
            .cursor_pointer()
            .focus(move |style| style.border_color(rgba(p.text)))
            .hover(move |style| style.opacity(0.9)),
        cx,
        Rc::new(action),
    )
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
            .focus(move |style| style.border_color(rgba(p.text)))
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
            .focus(move |style| style.border_color(rgba(p.text)))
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
            .focus(move |style| style.border_color(rgba(p.text)))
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
            .focus(move |style| style.border_color(rgba(p.text)))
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

fn preset_button(
    value: u8,
    selected: bool,
    p: Palette,
    cx: &mut Context<WinBattery>,
    disabled: bool,
) -> Stateful<Div> {
    let button = div()
        .id(ElementId::named_usize("preset", value as usize))
        .tab_index(next_tab())
        .px(px(13.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(rgba(if selected { p.accent } else { p.border }))
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .child(format!("{value}%"));

    if disabled {
        return button
            .bg(rgba(if selected { p.accent } else { p.surface }))
            .text_color(rgba(if selected { p.accent_text } else { p.muted }))
            .opacity(0.6);
    }

    activate(
        button
            .cursor_pointer()
            .focus(move |style| style.border_color(rgba(p.text)))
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
            this.request_stop(value, cx);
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
            .bg(rgba((p.muted & 0x00FF_FFFF) | 0x5900_0000)),
    )
}

fn main() {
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
        tray::activate_existing();
        return;
    }

    // The app installs and starts a LocalSystem service, so it has to hold
    // administrator rights before anything else happens. A non-elevated launch
    // hands off to an elevated copy of itself and exits — and lets go of the
    // claim first, because that copy starts while this one is still alive.
    if !bootstrap::elevated() {
        single::release();
        bootstrap::ensure_elevated();
        return;
    }

    Application::new().run(|cx: &mut gpui::App| {
        // Bounds are logical: GPUI multiplies by the display scale itself.
        // Pre-scaling them opened the window a quarter larger than its class
        // at 125%, which put a 980-wide design into a 1225-wide window and
        // left the extra band unpainted.
        let bounds = Bounds::centered(None, size(px(980.0), px(560.0)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(820.0), px(520.0))),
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
                // The title-bar close button defers to the owner's choice: the
                // window hides and the icon keeps the app reachable.
                window.on_window_should_close(cx, |_window, _cx| {
                    if tray::close_hides_window() {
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
                cx.new(WinBattery::new)
            },
        )
        .expect("failed to open WinBattery window");
        cx.activate(true);
    });
}
#[cfg(test)]
mod palette_tests {
    use super::palette;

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
