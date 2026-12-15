use std::ops::Range;

use gpui::{Bounds, Context, EntityInputHandler, Pixels, Point, UTF16Selection, Window};
use winbattery_core::ipc::BiosPassword;

use crate::{BiosAuthState, Page, SettingsTab, WinBattery};

// Windows supplies committed characters (including Space and IME results) separately
// from keydown. Never return password text to surrounding-text queries.
impl EntityInputHandler for WinBattery {
    fn text_for_range(
        &mut self,
        _: Range<usize>,
        _: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = self.bios_password.encode_utf16().count();
        Some(UTF16Selection {
            range: end..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        None
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {}

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.bios_auth_open
            || self.page != Page::Settings
            || self.settings_tab != SettingsTab::Charging
            || !window.is_window_active()
            || !self.bios_input_focus.is_focused(window)
            || self.busy
            || !self.can_authenticate_bios()
            || range.is_some()
            || text.is_empty()
            || text.chars().any(char::is_control)
        {
            return;
        }
        if self.bios_password.len() + text.len() > BiosPassword::MAX_BYTES {
            self.bios_password = Default::default();
            self.bios_auth_error = Some("Password too long. Enter it again.".into());
        } else {
            if self.bios_password.is_empty() {
                self.bios_password.reserve_exact(BiosPassword::MAX_BYTES);
            }
            self.bios_password.push_str(text);
        }
        self.bios_auth_state = BiosAuthState::Idle;
        self.bios_auth_error = None;
        cx.notify();
    }

    // Composition previews are transient. Only accept the final commit above.
    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        _: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
