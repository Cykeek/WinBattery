use std::borrow::Cow;

use anyhow::Result;
use gpui::{AssetSource, SharedString};

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(count) = path
            .strip_prefix("health/")
            .and_then(|s| s.strip_suffix(".svg"))
        {
            let Some(count) = count.parse::<usize>().ok().filter(|count| *count <= 37) else {
                return Ok(None);
            };
            let source = include_str!("../assets/icons/health-vector.svg");
            let definitions = source.split_once("<defs>").unwrap().1;
            let mut svg = String::from(
                "<svg width=\"342\" height=\"178.799\" viewBox=\"0 0 342 178.799\" xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\"><g fill=\"white\">",
            );
            for index in (37 - count..37).rev() {
                svg.push_str(&format!("<use xlink:href=\"#stroke{index}_0_103\"/>"));
            }
            svg.push_str("</g><defs>");
            svg.push_str(definitions);
            return Ok(Some(Cow::Owned(svg.into_bytes())));
        }
        let bytes = match path {
            "icons/laptop-remove.svg" => &include_bytes!("../assets/icons/laptop-remove.svg")[..],
            "icons/circle-check.svg" => &include_bytes!("../assets/icons/circle-check.svg")[..],
            "icons/alert-02.svg" => &include_bytes!("../assets/icons/alert-02.svg")[..],
            "icons/cancel-01.svg" => &include_bytes!("../assets/icons/cancel-01.svg")[..],
            "icons/battery-charging-02.svg" => {
                &include_bytes!("../assets/icons/battery-charging-02.svg")[..]
            }
            "icons/grid-line.svg" => &include_bytes!("../assets/icons/grid-line.svg")[..],
            "icons/health-vector.svg" => &include_bytes!("../assets/icons/health-vector.svg")[..],
            "icons/home-03.svg" => &include_bytes!("../assets/icons/home-03.svg")[..],
            "icons/settings-01.svg" => &include_bytes!("../assets/icons/settings-01.svg")[..],
            "icons/window-minimize.svg" => {
                &include_bytes!("../assets/icons/window-minimize.svg")[..]
            }
            "icons/window-maximize.svg" => {
                &include_bytes!("../assets/icons/window-maximize.svg")[..]
            }
            "icons/window-close.svg" => &include_bytes!("../assets/icons/window-close.svg")[..],
            _ => return Ok(None),
        };
        Ok(Some(Cow::Borrowed(bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        if path == "icons" {
            Ok(vec![
                "laptop-remove.svg".into(),
                "circle-check.svg".into(),
                "alert-02.svg".into(),
                "cancel-01.svg".into(),
                "battery-charging-02.svg".into(),
                "grid-line.svg".into(),
                "health-vector.svg".into(),
                "home-03.svg".into(),
                "settings-01.svg".into(),
                "window-minimize.svg".into(),
                "window-maximize.svg".into(),
                "window-close.svg".into(),
            ])
        } else {
            Ok(Vec::new())
        }
    }
}

pub fn load_fonts(cx: &mut gpui::App) -> Result<()> {
    use std::borrow::Cow;

    cx.text_system().add_fonts(vec![
        Cow::Borrowed(include_bytes!(
            "../assets/fonts/StackSansHeadline-Regular.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../assets/fonts/StackSansHeadline-Light.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../assets/fonts/StackSansHeadline-Medium.ttf"
        )),
        Cow::Borrowed(include_bytes!(
            "../assets/fonts/StackSansHeadline-SemiBold.ttf"
        )),
        Cow::Borrowed(include_bytes!("../assets/fonts/StackSansHeadline-Bold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-Medium.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/IBMPlexMono-SemiBold.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/NataSans-Regular.ttf")),
        Cow::Borrowed(include_bytes!("../assets/fonts/NataSans-Medium.ttf")),
    ])?;
    Ok(())
}

pub(super) fn design_font(family: &'static str) -> gpui::Font {
    let mut font = gpui::font(family);
    font.features = gpui::FontFeatures(std::sync::Arc::new(vec![("kern".into(), 1)]));
    font
}

// GPUI 0.2 has no letter spacing. Shape once, then space the glyphs of short
// English controls. Leave arbitrary service text to native wrapping and shaping.
pub(super) fn tracked_label(
    text: &str,
    family: &'static str,
    size: u32,
    height: f32,
    window: &gpui::Window,
) -> gpui::Div {
    use gpui::{div, prelude::*, px};
    let text = SharedString::from(text.to_owned());
    let tracking = size as f32 * crate::tokens::LABEL_TRACKING;
    let line = window.text_system().shape_line(
        text.clone(),
        px(size as f32),
        &[gpui::TextRun {
            len: text.len(),
            font: design_font(family),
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
        .h(px(height))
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
                        + px(1.0);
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
                                crate::log::error("app.label_text", error.to_string());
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
    fn dynamic_health_asset_reuses_exact_segments_left_to_right() {
        for count in [0, 1, 4, 19, 37] {
            let path = format!("health/{count}.svg");
            let bytes = Assets.load(&path).unwrap().unwrap();
            let svg = std::str::from_utf8(&bytes).unwrap();
            assert_eq!(svg.matches("<use ").count(), count);
            if count > 0 {
                assert!(svg.contains("href=\"#stroke36_0_103\""));
            }
            assert_eq!(svg.contains("href=\"#stroke0_0_103\""), count == 37);
            assert!(svg.contains("viewBox=\"0 0 342 178.799\""));
        }
        for path in ["health/38.svg", "health/-1.svg", "health/foo.svg"] {
            assert!(Assets.load(path).unwrap().is_none());
        }
    }
}
