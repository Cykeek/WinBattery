use std::sync::Arc;

use gpui::{Div, RenderImage, Window, div, prelude::*, px};

pub(crate) struct Snapshot {
    images: Vec<Arc<RenderImage>>,
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    client: (f32, f32),
}

impl Snapshot {
    pub(crate) fn view(&self, progress: f32) -> Div {
        let index = (progress * (self.images.len() - 1) as f32).round() as usize;
        div()
            .absolute()
            .left(px(self.x))
            .top(px(self.y))
            .w(px(self.width))
            .h(px(self.height))
            .child(gpui::img(self.images[index].clone()).absolute().size_full())
    }

    pub(crate) fn matches_size(&self, client: (f32, f32)) -> bool {
        self.client == client
    }

    pub(crate) fn release(self, window: &mut Window) {
        for image in self.images {
            if let Err(error) = window.drop_image(image) {
                crate::log::warn("app.startup_image_release", error.to_string());
            }
        }
    }
}

pub(crate) fn capture(
    handle: usize,
    client: (f32, f32),
    scale: f32,
    mut decode: impl FnMut(gpui::Image) -> anyhow::Result<Arc<RenderImage>>,
) -> anyhow::Result<Snapshot> {
    let started = std::time::Instant::now();
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowThreadProcessId};

    #[link(name = "user32")]
    unsafe extern "system" {
        fn PrintWindow(
            hwnd: HWND,
            hdc: windows::Win32::Graphics::Gdi::HDC,
            flags: u32,
        ) -> windows::core::BOOL;
    }

    let hwnd = HWND(handle as *mut _);
    let mut rect = RECT::default();
    let mut owner = 0;
    // SAFETY: the window handle is validated against this process before pixels are read.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut owner));
        anyhow::ensure!(
            owner == std::process::id(),
            "capture target is not this app"
        );
        GetClientRect(hwnd, &mut rect)?;
    }
    let (width, height) = (rect.right, rect.bottom);
    anyhow::ensure!(
        width > 0 && height > 0 && i64::from(width) * i64::from(height) <= 8_294_400,
        "capture size exceeds bounded window budget"
    );
    anyhow::ensure!(
        client == (width as f32, height as f32) && scale.is_finite() && scale > 0.0,
        "window changed before capture"
    );
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    // SAFETY: DIB size is validated; selected objects are restored, every DC/bitmap released on every path.
    let captured = unsafe {
        let screen = GetDC(Some(hwnd));
        anyhow::ensure!(!screen.is_invalid(), "window DC unavailable");
        let dc = CreateCompatibleDC(Some(screen));
        ReleaseDC(Some(hwnd), screen);
        anyhow::ensure!(!dc.is_invalid(), "capture DC unavailable");
        let result = (|| -> anyhow::Result<Vec<u8>> {
            let bitmap = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let previous = SelectObject(dc, bitmap.into());
            let result = if previous.is_invalid() || bits.is_null() {
                Err(anyhow::anyhow!("capture bitmap unavailable"))
            } else if PrintWindow(hwnd, dc, 3).as_bool() {
                Ok(std::slice::from_raw_parts(
                    bits.cast::<u8>(),
                    width as usize * height as usize * 4,
                )
                .to_vec())
            } else {
                Err(anyhow::anyhow!("own-window capture failed"))
            };
            if !previous.is_invalid() {
                SelectObject(dc, previous);
            }
            let _ = DeleteObject(bitmap.into());
            result
        })();
        let _ = DeleteDC(dc);
        result?
    };
    let background = [captured[0], captured[1], captured[2]];
    let capture_ms = started.elapsed().as_millis();
    anyhow::ensure!(
        background != [0, 0, 0] && captured.chunks_exact(4).any(|p| p[..3] != background),
        "capture contains no rendered content"
    );
    let margin = (12.0 * scale).ceil() as i32;
    let crop_width =
        ((crate::tokens::startup::WIDTH * scale).ceil() as i32 + 2 * margin).min(width);
    let crop_height =
        ((crate::tokens::startup::LOADING_HEIGHT * scale).ceil() as i32 + 2 * margin).min(height);
    let (x, y) = ((width - crop_width) / 2, (height - crop_height) / 2);
    let mut crop = Vec::with_capacity(crop_width as usize * crop_height as usize * 4);
    for row in y..y + crop_height {
        let start = (row as usize * width as usize + x as usize) * 4;
        crop.extend_from_slice(&captured[start..start + crop_width as usize * 4]);
    }
    let original = foreground(&crop, background);
    let foreground_ms = started.elapsed().as_millis();
    let mut images = Vec::with_capacity(5);
    let mut filter_ms = 0;
    let mut decode_ms = 0;
    let blurred_width = (crop_width as f32 / scale.max(1.0)).ceil() as usize;
    let blurred_height = (crop_height as f32 / scale.max(1.0)).ceil() as usize;
    let reduced = downsample(
        &original,
        crop_width as usize,
        crop_height as usize,
        blurred_width,
        blurred_height,
    );
    for radius in 0..=4 {
        let step = std::time::Instant::now();
        let (pixels, width, height) = if radius == 0 {
            (&original, crop_width as usize, crop_height as usize)
        } else {
            (&reduced, blurred_width, blurred_height)
        };
        let filtered = box_blur(pixels, width, height, radius);
        filter_ms += step.elapsed().as_millis();
        let step = std::time::Instant::now();
        images.push(decode(gpui::Image::from_bytes(
            gpui::ImageFormat::Bmp,
            encode_bmp(width as u32, height as u32, &filtered),
        ))?);
        decode_ms += step.elapsed().as_millis();
    }
    crate::log::detailed(
        winbattery_core::devlog::Level::Info,
        "app.startup_snapshot_cost",
        "own-window snapshot preparation stages",
        None,
        Some(started.elapsed().as_millis() as u64),
        Some("ready"),
        serde_json::json!({"capture_ms":capture_ms,"foreground_ms":foreground_ms-capture_ms,"filter_ms":filter_ms,"decode_ms":decode_ms}),
    );
    Ok(Snapshot {
        images,
        x: x as f32 / scale,
        y: y as f32 / scale,
        width: crop_width as f32 / scale,
        height: crop_height as f32 / scale,
        client,
    })
}

fn foreground(pixels: &[u8], background: [u8; 3]) -> Vec<u8> {
    let mut result = pixels.to_vec();
    for pixel in result.chunks_exact_mut(4) {
        let alpha = (0..3)
            .map(|c| {
                let (value, bg) = (u32::from(pixel[c]), u32::from(background[c]));
                if value >= bg {
                    (value - bg) * 255 / (255 - bg).max(1)
                } else {
                    (bg - value) * 255 / bg.max(1)
                }
            })
            .max()
            .unwrap_or(0);
        for c in 0..3 {
            pixel[c] = (i32::from(pixel[c])
                - (u32::from(background[c]) * (255 - alpha) / 255) as i32)
                .clamp(0, alpha as i32) as u8;
        }
        pixel[3] = alpha as u8;
    }
    result
}

fn downsample(
    pixels: &[u8],
    width: usize,
    height: usize,
    target_width: usize,
    target_height: usize,
) -> Vec<u8> {
    let mut output = Vec::with_capacity(target_width * target_height * 4);
    for y in 0..target_height {
        for x in 0..target_width {
            let (left, right) = (x * width / target_width, (x + 1) * width / target_width);
            let (top, bottom) = (y * height / target_height, (y + 1) * height / target_height);
            let count = ((right - left) * (bottom - top)) as u32;
            for channel in 0..4 {
                let mut sum = 0;
                for row in top..bottom {
                    for column in left..right {
                        sum += u32::from(pixels[(row * width + column) * 4 + channel]);
                    }
                }
                output.push((sum / count) as u8);
            }
        }
    }
    output
}

fn box_blur(pixels: &[u8], width: usize, height: usize, radius: usize) -> Vec<u8> {
    if radius == 0 {
        return pixels.to_vec();
    }
    let mut horizontal = vec![0; pixels.len()];
    let mut output = vec![0; pixels.len()];
    for row in 0..height {
        for channel in 0..4 {
            let mut sum = 0u32;
            for column in 0..width + radius {
                if column < width {
                    sum += u32::from(pixels[(row * width + column) * 4 + channel]);
                }
                if column > 2 * radius {
                    sum -= u32::from(pixels[(row * width + column - 2 * radius - 1) * 4 + channel]);
                }
                if column >= radius {
                    let at = column - radius;
                    let count = (at + radius + 1).min(width) - at.saturating_sub(radius);
                    horizontal[(row * width + at) * 4 + channel] = (sum / count as u32) as u8;
                }
            }
        }
    }
    for column in 0..width {
        for channel in 0..4 {
            let mut sum = 0u32;
            for row in 0..height + radius {
                if row < height {
                    sum += u32::from(horizontal[(row * width + column) * 4 + channel]);
                }
                if row > 2 * radius {
                    sum -= u32::from(
                        horizontal[((row - 2 * radius - 1) * width + column) * 4 + channel],
                    );
                }
                if row >= radius {
                    let at = row - radius;
                    let count = (at + radius + 1).min(height) - at.saturating_sub(radius);
                    output[(at * width + column) * 4 + channel] = (sum / count as u32) as u8;
                }
            }
        }
    }
    output
}

fn encode_bmp(width: u32, height: u32, premultiplied: &[u8]) -> Vec<u8> {
    let mut out = vec![0; 122];
    out[0..2].copy_from_slice(b"BM");
    out[2..6].copy_from_slice(&(122 + premultiplied.len() as u32).to_le_bytes());
    out[10..14].copy_from_slice(&122u32.to_le_bytes());
    for (offset, value) in [
        (14, 108),
        (18, width),
        (22, height),
        (30, 3),
        (34, premultiplied.len() as u32),
        (54, 0x00FF0000),
        (58, 0x0000FF00),
        (62, 0x000000FF),
        (66, 0xFF000000),
        (70, 0x73524742),
    ] {
        out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    out[26..28].copy_from_slice(&1u16.to_le_bytes());
    out[28..30].copy_from_slice(&32u16.to_le_bytes());
    for row in premultiplied.chunks_exact(width as usize * 4).rev() {
        for pixel in row.chunks_exact(4) {
            for &channel in &pixel[..3] {
                out.push((u32::from(channel) * 255 / u32::from(pixel[3]).max(1)).min(255) as u8);
            }
            out.push(pixel[3]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blurred_levels_reduce_pixel_work_without_changing_logical_bounds() {
        let pixels = [
            0, 0, 0, 0, 100, 100, 100, 100, 200, 200, 200, 200, 100, 100, 100, 100,
        ];
        assert_eq!(downsample(&pixels, 2, 2, 1, 1), [100, 100, 100, 100]);
        assert_eq!(downsample(&pixels, 2, 2, 2, 2), pixels);
        assert_eq!(downsample(&[42; 8 * 6 * 4], 8, 6, 4, 3), [42; 4 * 3 * 4]);
    }

    #[test]
    fn filter_removes_only_background_preserves_composite_and_spreads_real_pixels() {
        let mut pixels = [26, 26, 26, 255].repeat(25);
        pixels[12 * 4..13 * 4].copy_from_slice(&[255, 255, 255, 255]);
        let clear = foreground(&pixels, [26, 26, 26]);
        assert_eq!(&clear[0..4], &[0, 0, 0, 0]);
        assert_eq!(&clear[48..52], &[255, 255, 255, 255]);
        let blurred = box_blur(&clear, 5, 5, 1);
        assert!(blurred[48] < 255 && blurred[48] > 0);
        assert!(blurred[44] > 0);
        assert_eq!(box_blur(&clear, 5, 5, 0), clear);
        for background in [[26, 26, 26], [240, 240, 240]] {
            for color in [[131, 131, 131], [0, 96, 206], [218, 0, 0], [0, 0, 0]] {
                let source = [color[0], color[1], color[2], 255];
                let premult = foreground(&source, background);
                for channel in 0..3 {
                    let reconstructed = u32::from(premult[channel])
                        + u32::from(background[channel]) * (255 - u32::from(premult[3])) / 255;
                    assert!(reconstructed.abs_diff(u32::from(color[channel])) <= 1);
                }
            }
        }
    }
}
