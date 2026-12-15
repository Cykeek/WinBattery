pub(crate) const BG_APP: u32 = 0x1A1A1AFF;
pub(crate) const SURFACE_CARD: u32 = 0x212121FF;
pub(crate) const SURFACE_HOVERED: u32 = 0x282828FF;
pub(crate) const BORDER_SUBTLE: u32 = 0x2B2B2BFF;
pub(crate) const ACCENT_PRIMARY: u32 = 0x0060CEFF;
pub(crate) const TEXT_PRIMARY: u32 = 0xFFFFFFFF;
pub(crate) const TEXT_SECONDARY: u32 = 0x838383FF;
pub(crate) const TEXT_SECONDARY_ACCESSIBLE: u32 = 0x929292FF;
pub(crate) const TEXT_DISABLED: u32 = 0x737373FF;
pub(crate) const STATE_DANGER: u32 = 0xDA0000FF;
pub(crate) const LIMIT_MARKER: u32 = 0x535353FF;

pub(crate) const SPACING_7: f32 = 7.0;
pub(crate) const SPACING_13: f32 = 13.0;
pub(crate) const SPACING_17: f32 = 17.0;
pub(crate) const SPACING_20: f32 = 20.0;
pub(crate) const SPACING_22: f32 = 22.0;
pub(crate) const SPACING_40: f32 = 40.0;
pub(crate) const RADIUS_8: f32 = 8.0;

pub(crate) const FONT_TEXT: &str = "Stack Sans Headline";
pub(crate) const FONT_BODY: &str = "Nata Sans";
pub(crate) const FONT_NUMBER: &str = "IBM Plex Mono";
pub(crate) const LABEL_TRACKING: f32 = 0.02;
pub(crate) const LINE_HEIGHT: f32 = 1.2;

pub(crate) mod settings {
    pub(crate) const GUTTER: f32 = 32.0;
    pub(crate) const SECTION_GAP: f32 = 18.0;
    pub(crate) const CARD_PADDING: f32 = 16.0;
    pub(crate) const LABEL_WIDTH: f32 = 380.0;
    pub(crate) const ROW_PADDING: f32 = 12.0;
    pub(crate) const OPTION_HEIGHT: f32 = 36.0;
    pub(crate) const SCALE_WIDTH: f32 = 57.0;
    pub(crate) const OPTION_GAP: f32 = 8.0;
    pub(crate) const TRACK_PADDING: f32 = 5.0;
    pub(crate) const TRACK_GAP: f32 = 2.0;
    pub(crate) const SEGMENT_PADDING: f32 = 18.0;
    pub(crate) const SEGMENT_WIDTHS: [f32; 2] = [88.0, 85.0];
    pub(crate) const CLOSE_WIDTHS: [f32; 2] = [63.0, 59.0];
}

pub(crate) mod startup {
    pub(crate) const WIDTH: f32 = 400.0;
    pub(crate) const CIRCLE: f32 = 74.0;
    pub(crate) const ICON: f32 = 24.0;
    pub(crate) const TITLE: u32 = 18;
    pub(crate) const TITLE_HEIGHT: f32 = 22.0;
    pub(crate) const BODY: u32 = 13;
    pub(crate) const BODY_HEIGHT: f32 = 16.0;
    pub(crate) const ELAPSED: u32 = 12;
    pub(crate) const ELAPSED_HEIGHT: f32 = 15.0;
    pub(crate) const TRACK_HEIGHT: f32 = 4.0;
    pub(crate) const TRACK_RADIUS: f32 = 2.0;
    pub(crate) const ROW_GAP: f32 = 12.0;
    pub(crate) const BUTTON_HEIGHT: f32 = 44.0;
    pub(crate) const RETRY_WIDTH: f32 = 80.0;
    pub(crate) const EXIT_WIDTH: f32 = 69.0;
    pub(crate) const LOADING_HEIGHT: f32 = 292.0;
    pub(crate) const FAILURE_HEIGHT: f32 = 385.0;
}

pub(crate) mod unsupported {
    pub(crate) const TITLE_SIZE: u32 = 18;
    pub(crate) const TITLE_HEIGHT: f32 = 22.0;
    pub(crate) const BODY_SIZE: f32 = 13.0;
    pub(crate) const BODY_HEIGHT: f32 = 16.0;
    pub(crate) const BODY_TRACKING: f32 = BODY_SIZE * super::LABEL_TRACKING;
    pub(crate) const ICON_SIZE: f32 = 34.0;
    pub(crate) const CIRCLE_SIZE: f32 = ICON_SIZE + super::SPACING_20 * 2.0;
    pub(crate) const REASON_WIDTH: f32 = 500.0;
    pub(crate) const CLOSE_WIDTH: f32 = 122.0;
    pub(crate) const REPORT_WIDTH: f32 = 126.0;
    pub(crate) const BUTTON_HEIGHT: f32 = 44.0;
    pub(crate) const COUNTDOWN_WIDTH: f32 = 130.0;
    pub(crate) const BORDER_WIDTH: f32 = 1.0;
    pub(crate) const FIXED_HEIGHT: f32 = CIRCLE_SIZE
        + super::SPACING_17
        + TITLE_HEIGHT
        + super::SPACING_7
        + super::SPACING_22 * 2.0
        + BUTTON_HEIGHT
        + BODY_HEIGHT;
}
