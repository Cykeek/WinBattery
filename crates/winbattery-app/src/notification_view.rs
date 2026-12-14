use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Div, Element, ElementId, FontWeight, GlobalElementId,
    InspectorElementId, LayoutId, Pixels, ScrollHandle, SharedString, Stateful, Window, div, point,
    px, rgba,
};

use crate::notifications::{Notice, NoticeAction, Severity};
use crate::{Palette, WinBattery, measured_height, mono_text, next_tab, txt};

const WIDTH: f32 = 415.0;
const PADDING: f32 = 21.0;
const INSET: f32 = 12.0;
const STACK_OFFSET: f32 = 12.0;
use crate::motion;

const MOTION: Duration = motion::NOTICE_ENTER;

#[derive(Clone, Copy)]
struct AlertLayout {
    width: f32,
    padding: f32,
    gap: f32,
    title_size: u32,
    body_size: u32,
    detail_size: u32,
    icon_size: f32,
    radius: f32,
    action_padding_x: f32,
    action_padding_y: f32,
    action_size: f32,
    close_size: f32,
    stack_offset: f32,
}

impl AlertLayout {
    fn new(root_w: f32, root_h: f32) -> Self {
        let metrics = crate::Metrics::new(root_w, root_h);
        Self {
            width: metrics
                .lerp(360.0, WIDTH)
                .min((root_w - INSET * 2.0).max(1.0)),
            padding: metrics.lerp(12.0, PADDING),
            gap: metrics.lerp(5.0, 7.0),
            title_size: metrics.type_lerp(13, 16),
            body_size: metrics.type_lerp(10, 12),
            detail_size: metrics.type_lerp(9, 10),
            icon_size: metrics.lerp(20.0, 24.0),
            radius: metrics.lerp(12.0, 18.0),
            action_padding_x: metrics.lerp(12.0, 16.0),
            action_padding_y: metrics.lerp(8.0, 12.0),
            action_size: metrics.type_lerp(12, 13).max(12) as f32,
            close_size: metrics.lerp(16.0, 18.0),
            stack_offset: metrics.lerp(8.0, STACK_OFFSET),
        }
    }
}

struct StackViewport {
    height: f32,
    scrollable: bool,
}

fn stack_viewport(stack_height: f32, root_h: f32) -> StackViewport {
    let available = (root_h - INSET * 2.0).max(1.0);
    StackViewport {
        height: stack_height.min(available).max(1.0),
        scrollable: stack_height > available,
    }
}

thread_local! {
    static ALERT_SCROLL: ScrollHandle = ScrollHandle::new();
}

#[derive(Clone, Copy)]
pub(crate) struct PaintedNotice {
    bounds: Bounds<Pixels>,
    clip: Bounds<Pixels>,
    layout: AlertLayout,
    content: bool,
    opacity: f32,
}

pub(crate) struct NoticePresentation {
    notice: Notice,
    painted: Option<PaintedNotice>,
    motion: Option<Position>,
    opacity: f32,
}

pub(crate) struct NoticeExit {
    notice: Notice,
    pub(crate) at: Instant,
    painted: PaintedNotice,
    fade: RefCell<Option<ExitFade>>,
}

struct ExitFade {
    from: f32,
    at: Instant,
    reduced: bool,
}

impl ExitFade {
    fn sample(&mut self, now: Instant, reduced: bool) -> f32 {
        let opacity = self.from
            * (1.0
                - motion::ease(
                    now.saturating_duration_since(self.at).as_secs_f32()
                        / motion::duration(motion::NOTICE_EXIT, self.reduced).as_secs_f32(),
                    motion::FADE,
                    self.reduced,
                ));
        if self.reduced != reduced {
            self.from = opacity;
            self.at = now;
            self.reduced = reduced;
        }
        opacity
    }
}

impl NoticeExit {
    fn new(notice: Notice, at: Instant, painted: PaintedNotice) -> Option<Self> {
        painted.content.then_some(Self {
            notice,
            at,
            painted,
            fade: RefCell::new(None),
        })
    }

    fn opacity(&self, now: Instant, reduced: bool) -> f32 {
        self.fade
            .borrow_mut()
            .get_or_insert(ExitFade {
                from: self.painted.opacity,
                at: self.at,
                reduced,
            })
            .sample(now, reduced)
    }

    pub(crate) fn active(&self) -> bool {
        self.fade.borrow().as_ref().map_or_else(
            || self.at.elapsed() < motion::NOTICE_EXIT,
            |fade| fade.at.elapsed() < motion::duration(motion::NOTICE_EXIT, fade.reduced),
        )
    }
}

impl WinBattery {
    pub(crate) fn sync_popup(
        &mut self,
        topic: crate::notifications::Topic,
        body: Option<String>,
        action: Option<NoticeAction>,
    ) {
        let now = Instant::now();
        let before = self
            .notifications
            .items()
            .iter()
            .map(|notice| notice.id)
            .collect::<Vec<_>>();
        let removed = self.notifications.sync_condition(topic, body, action, now);
        for notice in removed {
            self.notification_hovered_cards
                .retain(|id| *id != notice.id);
            self.record_notification_exit(notice, now);
        }
        let after = self
            .notifications
            .items()
            .iter()
            .map(|notice| notice.id)
            .collect::<Vec<_>>();
        if before != after {
            crate::log::debug(
                "notification.condition",
                format!("{topic:?}: visible IDs {after:?}"),
            );
        }
    }

    fn notification_action_enabled(&self, action: &NoticeAction) -> bool {
        if matches!(
            action,
            NoticeAction::Acknowledge
                | NoticeAction::CopyError
                | NoticeAction::Cancel
                | NoticeAction::Settings
        ) {
            return true;
        }
        if self.busy {
            return false;
        }
        if matches!(action, NoticeAction::Refresh | NoticeAction::RetryService) {
            return self.startup != crate::Startup::Starting;
        }
        if self.startup != crate::Startup::Ready {
            return false;
        }
        let now = winbattery_core::now_ms();
        if !self.status.as_ref().is_some_and(|status| {
            status.updated_at_ms > 0
                && status.updated_at_ms <= now
                && now - status.updated_at_ms <= 15_000
        }) {
            return false;
        }
        match action {
            NoticeAction::SetLimit(stop) => {
                winbattery_core::band::ChargeBand::new(*stop, 5).is_ok()
                    && crate::band_change_allowed(
                        self.status.as_ref(),
                        self.busy,
                        winbattery_core::now_ms(),
                    )
            }
            NoticeAction::Restore => {
                crate::bios_controls::restore_block(self.status.as_ref()).is_none()
            }
            NoticeAction::ConfirmBios(edit) => self.bios_edit_allowed(edit),
            NoticeAction::RetryFirmware => self
                .status
                .as_ref()
                .is_some_and(crate::bios_controls::retry_available),
            NoticeAction::RetryConflict | NoticeAction::UseBios => {
                self.status.as_ref().is_some_and(|status| {
                    matches!(
                        status.conflict,
                        winbattery_core::conflict::ConflictState::Degraded { .. }
                    )
                })
            }
            _ => false,
        }
    }

    pub(crate) fn record_notification_exit(&mut self, notice: Notice, at: Instant) {
        let painted = self
            .notification_positions
            .iter()
            .find(|(id, _)| *id == notice.id)
            .and_then(|(_, position)| position.borrow().painted);
        if let Some(painted) = painted.filter(|_| {
            !self
                .notification_exits
                .iter()
                .any(|exit| exit.notice.id == notice.id)
        }) {
            self.notification_exits
                .extend(NoticeExit::new(notice, at, painted));
        }
    }

    pub(crate) fn dismiss_notification(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let focused = self.notification_focus.contains_focused(window, cx);
        let notice = self
            .notifications
            .items()
            .iter()
            .find(|notice| notice.id == id)
            .cloned();
        if self.notifications.dismiss(id) {
            self.notification_hovered_cards.retain(|item| *item != id);
            if let Some(notice) = notice {
                self.record_notification_exit(notice, Instant::now());
            }
            self.notifications.tick(Instant::now());
            self.notifications.set_paused(
                self.notification_hovered
                    || !self.notification_hovered_cards.is_empty()
                    || self.notification_focused
                    || !window.is_window_active(),
                Instant::now(),
            );
            if focused {
                if self.notifications.items().is_empty() {
                    let focus = self
                        .notification_return_focus
                        .take()
                        .filter(|focus| {
                            self.focus.contains(focus, window)
                                && !self.notification_focus.contains(focus, window)
                        })
                        .unwrap_or_else(|| self.focus.clone());
                    window.focus(&focus);
                } else {
                    window.focus(&self.notification_focus);
                }
            }
            cx.notify();
        }
    }

    fn notification_action(
        &mut self,
        id: u64,
        action: NoticeAction,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if !self.notifications.items().iter().any(|notice| {
            notice.id == id
                && (notice.action.as_ref() == Some(&action)
                    || notice
                        .action
                        .as_ref()
                        .and_then(NoticeAction::secondary)
                        .as_ref()
                        == Some(&action))
        }) || !self.notification_action_enabled(&action)
        {
            return;
        }
        crate::log::debug(
            "notification.action",
            format!("notice {id}: {}", action.label()),
        );
        match action {
            NoticeAction::Acknowledge | NoticeAction::Cancel => {}
            NoticeAction::CopyError => {
                if let Some(notice) = self
                    .notifications
                    .items()
                    .iter()
                    .find(|notice| notice.id == id)
                {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(notice.clipboard_text()));
                }
                return;
            }
            NoticeAction::SetLimit(stop) => self.set_band(stop, cx),
            NoticeAction::Restore => self.restore(cx),
            NoticeAction::ConfirmBios(edit) => self.confirm_bios_edit(edit, cx),
            NoticeAction::RetryService => {
                if self.startup == crate::Startup::Ready {
                    self.refresh(cx);
                } else {
                    self.busy = true;
                    self.ensure_service(cx);
                }
            }
            NoticeAction::Refresh => self.refresh(cx),
            NoticeAction::RetryFirmware => self.retry_firmware(cx),
            NoticeAction::RetryConflict => {
                self.resolve(winbattery_core::conflict::ConflictResolution::Retry, cx)
            }
            NoticeAction::UseBios => {
                self.resolve(winbattery_core::conflict::ConflictResolution::UseBios, cx)
            }
            NoticeAction::Settings => {
                self.page = crate::Page::Settings;
                self.scroll.set_offset(point(px(0.0), px(0.0)));
            }
        }
        self.dismiss_notification(id, window, cx);
    }

    fn notification_card(
        &self,
        notice: &Notice,
        layout: &AlertLayout,
        interactive: bool,
        p: Palette,
        cx: &mut gpui::Context<Self>,
    ) -> Stateful<Div> {
        let id = notice.id;
        let color = match notice.severity {
            Severity::Success => p.success,
            Severity::Warning => p.warning,
            Severity::Error => p.danger,
            Severity::Info => p.accent,
        };
        let mut text = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(layout.gap))
            .child(
                txt(notice.title.clone(), layout.title_size, p.text)
                    .font_weight(FontWeight::MEDIUM)
                    .pr(px(layout.close_size))
                    .line_clamp(2),
            )
            .child(mono_text(notice.body.clone(), layout.body_size, p.muted).whitespace_normal());
        if let Some(detail) = &notice.detail {
            text = text.child(txt(detail.clone(), layout.detail_size, p.muted).line_clamp(2));
        }
        if notice.action.as_ref().is_some_and(|action| {
            matches!(
                action,
                NoticeAction::SetLimit(_) | NoticeAction::Restore | NoticeAction::ConfirmBios(_)
            ) && !self.notification_action_enabled(action)
        }) {
            text = text.child(txt(
                if self.busy {
                    "Waiting for the current request…"
                } else {
                    "State changed or unavailable. Cancel, refresh, then choose again."
                },
                layout.detail_size,
                p.muted,
            ));
        }
        if let Some(action) = &notice.action {
            let mut buttons = div()
                .flex()
                .flex_wrap()
                .gap(px(layout.gap))
                .pt(px(layout.action_padding_y));
            for (index, action) in action
                .secondary()
                .into_iter()
                .chain([action.clone()])
                .enumerate()
            {
                let label = action.label();
                let mut button = div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "notice-action-{id}-{index}"
                    ))))
                    .px(px(layout.action_padding_x))
                    .py(px(layout.action_padding_y))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(rgba(p.border))
                    .bg(rgba(p.surface))
                    .text_size(px(layout.action_size))
                    .text_color(rgba(p.text))
                    .child(label);
                let enabled = interactive && self.notification_action_enabled(&action);
                if enabled {
                    button = button
                        .tab_index(next_tab())
                        .cursor_pointer()
                        .map(|button| crate::focus_ring(button, p))
                        .hover(move |s| s.bg(rgba(p.surface_hover)))
                        .active(move |s| s.bg(rgba(p.bg)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.notification_action(id, action.clone(), window, cx)
                        }));
                } else if interactive {
                    button = button.opacity(0.5);
                }
                buttons = buttons.child(button);
            }
            text = text.child(buttons);
        }
        let mut close = div()
            .id(ElementId::Name(SharedString::from(format!(
                "notice-close-{id}"
            ))))
            .absolute()
            .right(px(layout.padding))
            .top(px(layout.padding))
            .w(px(layout.close_size))
            .h(px(layout.close_size))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(8.0))
            .border_1()
            .border_color(rgba(0))
            .text_color(rgba(p.muted))
            .child(
                gpui::svg()
                    .path("icons/cancel-01.svg")
                    .size(px(layout.close_size))
                    .text_color(rgba(p.text)),
            );
        if interactive {
            close = close
                .tab_index(next_tab())
                .cursor_pointer()
                .map(|button| crate::focus_ring(button, p))
                .hover(move |s| s.bg(rgba(p.surface_hover)))
                .active(move |s| s.bg(rgba(p.bg)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.dismiss_notification(id, window, cx)
                }));
        }
        let card = div()
            .id(ElementId::Name(SharedString::from(format!("notice-{id}"))))
            .w(px(layout.width))
            .p(px(layout.padding))
            .flex()
            .gap(px(layout.icon_size / 2.0))
            .items_start()
            .rounded(px(layout.radius))
            .border_1()
            .border_color(rgba(p.border))
            .bg(rgba(p.surface))
            .block_mouse_except_scroll()
            .child(
                gpui::svg()
                    .path(if notice.severity == Severity::Success {
                        "icons/circle-check.svg"
                    } else {
                        "icons/alert-02.svg"
                    })
                    .size(px(layout.icon_size))
                    .flex_shrink_0()
                    .text_color(rgba(color)),
            )
            .child(text)
            .when(notice.action != Some(NoticeAction::Acknowledge), |this| {
                this.child(close)
            });
        let card = if interactive {
            card.on_hover(cx.listener(move |this, hovered, window, cx| {
                this.notification_card_hover(id, *hovered, window, cx);
            }))
        } else {
            card
        };
        if interactive {
            card.on_key_down(
                cx.listener(move |this, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.key == "escape" {
                        this.dismiss_notification(id, window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
        } else {
            card
        }
    }

    pub(crate) fn notification_overlay(
        &mut self,
        root_w: f32,
        root_h: f32,
        p: Palette,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> Div {
        let removed: Vec<_> = self
            .notification_positions
            .iter()
            .filter(|(id, _)| {
                !self
                    .notifications
                    .items()
                    .iter()
                    .any(|notice| notice.id == *id)
            })
            .map(|(_, presentation)| presentation.borrow().notice.clone())
            .collect();
        for notice in removed {
            self.record_notification_exit(notice, Instant::now());
        }
        self.notification_positions.retain(|(id, _)| {
            self.notifications
                .items()
                .iter()
                .any(|notice| notice.id == *id)
        });
        for notice in self.notifications.items() {
            if !self
                .notification_positions
                .iter()
                .any(|(id, _)| *id == notice.id)
            {
                self.notification_positions.push((
                    notice.id,
                    Rc::new(RefCell::new(NoticePresentation {
                        notice: notice.clone(),
                        painted: None,
                        motion: None,
                        opacity: 0.0,
                    })),
                ));
            }
        }
        let items = self.notifications.items();
        if items.is_empty() && self.notification_exits.is_empty() {
            return div().absolute();
        }
        let layout = AlertLayout::new(root_w, root_h);
        let expanded = self.notification_hovered
            || !self.notification_hovered_cards.is_empty()
            || self.notification_focused;
        let reduced = motion::reduced_motion();
        let tab = crate::TAB_STOP.load(std::sync::atomic::Ordering::Relaxed);
        let heights: Vec<f32> = items
            .iter()
            .map(|notice| {
                measured_height(
                    div().child(self.notification_card(notice, &layout, false, p, cx)),
                    layout.width,
                    window,
                    cx,
                )
            })
            .collect();
        crate::TAB_STOP.store(tab, std::sync::atomic::Ordering::Relaxed);
        let cards_height = if expanded {
            heights.iter().sum::<f32>() + layout.gap * heights.len().saturating_sub(1) as f32
        } else {
            heights.last().copied().unwrap_or(0.0)
                + layout.stack_offset * heights.len().saturating_sub(1) as f32
        };
        let pending = (self.notifications.pending_count() > 0).then(|| {
            txt(
                format!("{} more notifications", self.notifications.pending_count()),
                layout.detail_size,
                p.muted,
            )
        });
        let pending_height = pending
            .as_ref()
            .map_or(0.0, |_| layout.detail_size as f32 * 1.2 + layout.gap);
        let content_height = cards_height + pending_height;
        let viewport = stack_viewport(content_height, root_h);
        let scroll = ALERT_SCROLL.with(Clone::clone);
        let mut stack = div()
            .relative()
            .w_full()
            .h(px(content_height.max(viewport.height)))
            .flex_shrink_0()
            .when(viewport.scrollable, |this| {
                this.flex().flex_col().gap(px(layout.gap))
            });
        if let Some(pending) = pending {
            stack = stack.child(pending);
        }
        let shell = div()
            .absolute()
            .right(px(INSET))
            .bottom(px(INSET))
            .w(px(layout.width))
            .h(px(viewport.height))
            .id("notification-stack")
            .occlude()
            .track_focus(
                &self
                    .notification_focus
                    .clone()
                    .tab_index(next_tab())
                    .tab_stop(false),
            )
            .on_hover(cx.listener(|this, hovered, window, cx| {
                this.notification_hovered = *hovered;
                this.notifications.set_paused(
                    *hovered
                        || !this.notification_hovered_cards.is_empty()
                        || this.notification_focused
                        || !window.is_window_active(),
                    Instant::now(),
                );
                cx.notify();
            }));
        let overlay = div()
            .id("notification-scroll")
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .when(viewport.scrollable, |this| {
                this.track_scroll(&scroll)
                    .overflow_y_scroll()
                    .scrollbar_width(px(4.0))
            });
        let mut offset = 0.0;
        let mut cards = Vec::new();
        if viewport.scrollable {
            for notice in items {
                stack = stack.child(NoticeMotion {
                    id: ElementId::Name(format!("notice-motion-{}", notice.id).into()),
                    child: Some(self.positioned_notification(
                        notice.id,
                        self.notification_card(notice, &layout, true, p, cx),
                        layout,
                        true,
                    )),
                    target_y: 0.0,
                    presentation: self
                        .notification_positions
                        .iter()
                        .find(|(id, _)| *id == notice.id)
                        .unwrap()
                        .1
                        .clone(),
                    scrollable: true,
                    reduced,
                });
            }
        }
        for (index, notice) in items.iter().enumerate().rev() {
            if viewport.scrollable {
                break;
            }
            let top = index + 1 == items.len();
            let height = heights[index];
            let y = if expanded {
                -offset
            } else {
                -((items.len() - 1 - index) as f32) * layout.stack_offset
            };
            let card = if expanded || top {
                self.notification_card(notice, &layout, true, p, cx)
            } else {
                div()
                    .id(ElementId::Name(SharedString::from(format!(
                        "notice-{}",
                        notice.id
                    ))))
                    .w(px(layout.width))
                    .h(px(heights.last().copied().unwrap_or(height)))
                    .rounded(px(layout.radius))
                    .border_1()
                    .border_color(rgba(p.border))
                    .bg(rgba(p.surface))
                    .occlude()
                    .on_hover(cx.listener({
                        let id = notice.id;
                        move |this, hovered, window, cx| {
                            this.notification_card_hover(id, *hovered, window, cx);
                        }
                    }))
            };
            cards.push(NoticeMotion {
                id: ElementId::Name(SharedString::from(format!("notice-motion-{}", notice.id))),
                child: Some(self.positioned_notification(notice.id, card, layout, expanded || top)),
                target_y: y,
                presentation: self
                    .notification_positions
                    .iter()
                    .find(|(id, _)| *id == notice.id)
                    .unwrap()
                    .1
                    .clone(),
                scrollable: false,
                reduced,
            });
            offset += height + layout.gap;
        }
        for card in cards.into_iter().rev() {
            stack = stack.child(card);
        }
        let overlay = overlay.child(stack);
        let shell = shell.child(overlay).when(viewport.scrollable, |this| {
            this.children(crate::scroll_thumb(&scroll, p))
        });
        let mut overlay = div()
            .absolute()
            .left_0()
            .top_0()
            .w(px(root_w))
            .h(px(root_h))
            .child(shell);
        for exit in &self.notification_exits {
            let painted = exit.painted;
            let clip = painted.clip;
            overlay = overlay.child(
                div()
                    .absolute()
                    .left(clip.origin.x)
                    .top(clip.origin.y)
                    .w(clip.size.width)
                    .h(clip.size.height)
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .left(painted.bounds.origin.x - clip.origin.x)
                            .top(
                                painted.bounds.origin.y - clip.origin.y
                                    + px((if reduced { 0.0 } else { INSET })
                                        * motion::ease(
                                            exit.at.elapsed().as_secs_f32()
                                                / motion::duration(motion::NOTICE_EXIT, reduced)
                                                    .as_secs_f32(),
                                            motion::FADE,
                                            reduced,
                                        )),
                            )
                            .w(painted.bounds.size.width)
                            .h(painted.bounds.size.height)
                            .opacity(exit.opacity(Instant::now(), reduced))
                            .child(self.notification_card(
                                &exit.notice,
                                &painted.layout,
                                false,
                                p,
                                cx,
                            )),
                    ),
            );
        }
        if !self.notification_exits.is_empty() {
            window.request_animation_frame();
        }
        overlay
    }

    fn positioned_notification(
        &self,
        id: u64,
        card: Stateful<Div>,
        layout: AlertLayout,
        content: bool,
    ) -> Div {
        let position = self
            .notification_positions
            .iter()
            .find(|(notice_id, _)| *notice_id == id)
            .unwrap()
            .1
            .clone();
        div()
            .relative()
            .w(px(layout.width))
            .flex_shrink_0()
            .child(card)
            .on_children_prepainted(move |bounds, window, _| {
                if let Some(bounds) = bounds.first() {
                    let mut presentation = position.borrow_mut();
                    presentation.painted = Some(PaintedNotice {
                        bounds: *bounds,
                        clip: window.content_mask().bounds,
                        layout,
                        content,
                        opacity: presentation.opacity,
                    });
                }
            })
    }
}

impl WinBattery {
    fn notification_card_hover(
        &mut self,
        id: u64,
        hovered: bool,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        self.notification_hovered_cards.retain(|item| {
            *item != id
                && self
                    .notifications
                    .items()
                    .iter()
                    .any(|notice| notice.id == *item)
        });
        if hovered
            && self
                .notifications
                .items()
                .iter()
                .any(|notice| notice.id == id)
        {
            self.notification_hovered_cards.push(id);
        }
        self.notifications.set_paused(
            self.notification_hovered
                || !self.notification_hovered_cards.is_empty()
                || self.notification_focused
                || !window.is_window_active(),
            Instant::now(),
        );
        cx.notify();
    }
}

struct NoticeMotion {
    id: ElementId,
    child: Option<Div>,
    target_y: f32,
    presentation: Rc<RefCell<NoticePresentation>>,
    scrollable: bool,
    reduced: bool,
}

struct Position {
    from: f32,
    to: f32,
    changed_at: Instant,
    opacity_from: f32,
    opacity_at: Instant,
    duration: Duration,
    reduced: bool,
    scrollable: bool,
}

impl Position {
    fn opacity(&self, now: Instant) -> f32 {
        self.opacity_from
            + (1.0 - self.opacity_from)
                * motion::ease(
                    now.saturating_duration_since(self.opacity_at).as_secs_f32()
                        / self.duration.as_secs_f32(),
                    motion::APPEARANCE,
                    self.reduced,
                )
    }

    fn sample(
        &mut self,
        target: f32,
        reduced: bool,
        scrollable: bool,
        now: Instant,
    ) -> (f32, f32, bool) {
        let opacity = self.opacity(now);
        let progress = motion::ease(
            now.saturating_duration_since(self.changed_at).as_secs_f32()
                / motion::NOTICE_MOVE.as_secs_f32(),
            motion::REPOSITION,
            self.reduced,
        );
        let current = self.from + (self.to - self.from) * progress;
        if reduced != self.reduced {
            self.opacity_from = opacity;
            self.opacity_at = now;
            self.duration = motion::duration(MOTION, reduced);
        }
        if target != self.to || scrollable != self.scrollable || reduced != self.reduced {
            self.from = if reduced || scrollable || self.scrollable {
                target
            } else {
                current
            };
            self.to = target;
            self.changed_at = now;
        }
        self.reduced = reduced;
        self.scrollable = scrollable;
        let progress = motion::ease(
            now.saturating_duration_since(self.changed_at).as_secs_f32()
                / motion::NOTICE_MOVE.as_secs_f32(),
            motion::REPOSITION,
            self.reduced,
        );
        let y = self.from + (self.to - self.from) * progress;
        (
            y,
            opacity,
            opacity < 1.0 || (self.from != self.to && progress < 1.0),
        )
    }
}

impl IntoElement for NoticeMotion {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for NoticeMotion {
    type RequestLayoutState = (AnyElement, f32);
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let now = Instant::now();
        let mut presentation = self.presentation.borrow_mut();
        let appeared = now.max(presentation.notice.created_at);
        let state = presentation.motion.get_or_insert_with(|| Position {
            from: self.target_y,
            to: self.target_y,
            changed_at: now,
            opacity_from: 0.0,
            opacity_at: appeared,
            duration: motion::duration(MOTION, self.reduced),
            reduced: self.reduced,
            scrollable: self.scrollable,
        });
        let (y, opacity, active) = state.sample(self.target_y, self.reduced, self.scrollable, now);
        presentation.opacity = opacity;
        let displacement = if self.reduced || self.scrollable {
            0.0
        } else {
            (1.0 - opacity) * INSET
        };
        let mut child = self
            .child
            .take()
            .unwrap()
            .when(!self.scrollable, |child| child.absolute().bottom_0())
            .opacity(opacity)
            .into_any_element();
        let layout = child.request_layout(window, cx);
        if active {
            window.request_animation_frame();
        }
        (layout, (child, y + displacement))
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_element_offset(point(px(0.0), px(state.1)), |window| {
            state.0.prepaint(window, cx);
        });
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        state.0.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notice_entry_and_exit_have_time_to_settle() {
        let now = Instant::now();
        let state = Position {
            from: 0.0,
            to: -100.0,
            changed_at: now,
            opacity_from: 0.0,
            opacity_at: now,
            duration: MOTION,
            reduced: false,
            scrollable: false,
        };
        let middle = state.opacity(now + Duration::from_millis(500));
        assert!(middle > 0.0 && middle < 1.0);
        let mut fade = ExitFade {
            from: 0.5,
            at: now,
            reduced: false,
        };
        let opacity = fade.sample(now + Duration::from_millis(300), false);
        assert!(opacity > 0.0 && opacity < 0.5);
        assert_eq!(fade.sample(now + Duration::from_millis(600), false), 0.0);
    }

    #[test]
    fn collapsed_expiry_never_reveals_hidden_notice_content() {
        let now = Instant::now();
        let mut center = crate::notifications::Center::default();
        center.push(
            "Action Status".into(),
            "Hidden result".into(),
            None,
            Severity::Success,
            Some(NoticeAction::Acknowledge),
            now,
        );
        let notice = center.items()[0].clone();
        let mut painted = PaintedNotice {
            bounds: Bounds::new(
                point(px(595.0), px(158.0)),
                gpui::size(px(375.0), px(129.0)),
            ),
            clip: Bounds::new(point(px(0.0), px(0.0)), gpui::size(px(982.0), px(568.0))),
            layout: AlertLayout::new(982.0, 568.0),
            content: true,
            opacity: 0.25,
        };
        let exit = NoticeExit::new(notice.clone(), now, painted).unwrap();
        assert_eq!(exit.opacity(now, false), 0.25);
        assert_eq!(exit.painted.bounds, painted.bounds);
        assert_eq!(exit.painted.clip, painted.clip);
        painted.content = false;
        assert!(NoticeExit::new(notice, now, painted).is_none());
    }

    #[test]
    fn notification_clock_is_eased_except_for_reduced_motion() {
        assert!(motion::ease(0.5, motion::APPEARANCE, false) > 0.9);
        assert_eq!(motion::ease(0.5, motion::APPEARANCE, true), 0.5);
        assert_eq!(motion::ease(-1.0, motion::APPEARANCE, false), 0.0);
        assert_eq!(motion::ease(2.0, motion::APPEARANCE, false), 1.0);
    }

    #[test]
    fn notice_retarget_and_preference_change_preserve_current_opacity() {
        let now = Instant::now();
        let mut state = Position {
            from: 0.0,
            to: -100.0,
            changed_at: now,
            opacity_from: 0.0,
            opacity_at: now,
            duration: MOTION,
            reduced: false,
            scrollable: false,
        };
        let middle = now + MOTION / 2;
        let expected = -100.0 * motion::ease(0.625, motion::REPOSITION, false);
        let opacity = state.opacity(middle);
        assert_eq!(
            state.sample(-200.0, false, false, middle),
            (expected, opacity, true)
        );
        assert_eq!(
            state.sample(-200.0, false, false, middle),
            (expected, opacity, true)
        );
        assert_eq!(
            state.sample(-200.0, false, false, middle + motion::NOTICE_MOVE),
            (-200.0, 1.0, false)
        );
        let mut fade = ExitFade {
            from: 0.5,
            at: now,
            reduced: false,
        };
        let middle_exit = now + motion::NOTICE_EXIT / 2;
        let remaining = 0.5 * (1.0 - motion::ease(0.5, motion::FADE, false));
        assert_eq!(fade.sample(middle_exit, true), remaining);
        assert_eq!(fade.sample(middle_exit, true), remaining);
        assert_eq!(
            fade.sample(middle_exit + motion::REDUCED / 2, true),
            remaining / 2.0
        );
        let mut state = Position {
            from: 0.0,
            to: 0.0,
            changed_at: now,
            opacity_from: 0.0,
            opacity_at: now,
            duration: MOTION,
            reduced: false,
            scrollable: false,
        };
        assert_eq!(state.sample(0.0, true, true, middle), (0.0, opacity, true));
        assert_eq!(state.sample(0.0, true, true, middle), (0.0, opacity, true));
        assert_eq!(
            state.sample(0.0, true, false, middle + motion::REDUCED),
            (0.0, 1.0, false)
        );
    }

    #[test]
    fn alert_geometry_tracks_home_metrics_at_compact_and_full_sizes() {
        let compact = AlertLayout::new(980.0, 560.0);
        let compact_metrics = crate::Metrics::new(980.0, 560.0);
        assert_eq!(compact.width, compact_metrics.lerp(360.0, 415.0));
        assert_eq!(compact.padding, compact_metrics.lerp(12.0, 21.0));
        assert_eq!(compact.title_size, compact_metrics.type_lerp(13, 16));
        assert_eq!(compact.body_size, compact_metrics.type_lerp(10, 12));
        assert!(compact.action_size >= 12.0);

        let full = AlertLayout::new(1920.0, 1024.0);
        assert_eq!(full.width, 415.0);
        assert_eq!(full.padding, 21.0);
        assert_eq!(full.title_size, 16);
        assert_eq!(full.body_size, 12);
    }

    #[test]
    fn alert_geometry_responds_to_height_and_expanded_stack_scrolls_when_needed() {
        let short = AlertLayout::new(1920.0, 560.0);
        let tall = AlertLayout::new(1920.0, 1024.0);
        assert!(short.padding < tall.padding);
        assert!(short.title_size < tall.title_size);
        assert!(short.icon_size < tall.icon_size);

        let viewport = stack_viewport(900.0, 560.0);
        assert!(viewport.height <= 536.0);
        assert!(viewport.scrollable);
    }
}
