//! Real per-app icons, extracted from each app's own executable.
//!
//! The App Usage row carries the app's measured identity — its exe basename and
//! now its full image path. Windows' shell can hand back the icon embedded in
//! that executable, so the card shows the app's *own* icon rather than a
//! fabricated chip. Extraction runs on the app's background executor, never on
//! the render thread or in the LocalSystem service.
//!
//! The path is `SHGetFileInfoW` → `HICON` → `GetDIBits` color and legacy-mask
//! alpha → a hand-built BITMAPV4HEADER BMP. That header is byte-for-byte what
//! `image`'s own BMP encoder writes for RGBA, so GPUI's decoder (`image` 0.25)
//! reads it back with its alpha intact. Any failure returns `None` and the card
//! keeps its monogram chip — no partial, invented artwork ever renders.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Arc;

use gpui::{Image, ImageFormat};

#[derive(Default)]
struct Cache {
    icons: HashMap<String, Option<Arc<Image>>>,
    pending: bool,
}

impl Cache {
    fn request(&mut self, path: &str) -> bool {
        if path.is_empty() || self.pending || self.icons.contains_key(path) {
            return false;
        }
        self.pending = true;
        true
    }

    fn complete(&mut self, path: String, icon: Option<Arc<Image>>) {
        self.icons.insert(path, icon);
        self.pending = false;
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// The icon extracted from the executable at `exe_path`, or `None` when the
/// shell cannot supply one — the caller then falls back to its monogram chip.
pub fn icon_for(exe_path: &str, cx: &mut gpui::Context<crate::WinBattery>) -> Option<Arc<Image>> {
    if exe_path.is_empty() {
        return None;
    }
    CACHE.with(|cache| {
        if let Some(hit) = cache.borrow().icons.get(exe_path) {
            return hit.clone();
        }
        if cache.borrow_mut().request(exe_path) {
            let path = exe_path.to_string();
            cx.spawn(async move |entity, cx| {
                let (path, icon) = cx
                    .background_executor()
                    .spawn(async move {
                        let started = std::time::Instant::now();
                        let icon = extract_bmp(&path)
                            .map(|bmp| Arc::new(Image::from_bytes(ImageFormat::Bmp, bmp)));
                        crate::log::detailed(
                            winbattery_core::devlog::Level::Info,
                            "app.icon_prepared",
                            "background shell icon extraction completed",
                            None,
                            Some(started.elapsed().as_millis() as u64),
                            Some(if icon.is_some() {
                                "ready"
                            } else {
                                "unavailable"
                            }),
                            serde_json::Value::Null,
                        );
                        (path, icon)
                    })
                    .await;
                CACHE.with(|cache| cache.borrow_mut().complete(path, icon));
                let _ = entity.update(cx, |_, cx| cx.notify());
            })
            .detach();
        }
        None
    })
}

/// Pull the icon out of `path` and encode it as a 32-bpp BMP with alpha.
fn extract_bmp(path: &str) -> Option<Vec<u8>> {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
    use windows::core::PCWSTR;

    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut info = SHFILEINFOW::default();
    // SAFETY: `wide` is a NUL-terminated UTF-16 path; `info` is a correctly
    // sized out-buffer. No `SHGFI_USEFILEATTRIBUTES`: we want the executable's
    // own embedded icon, not the generic icon for its extension.
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if ok == 0 || info.hIcon.is_invalid() {
        return None;
    }
    let hicon: HICON = info.hIcon;
    let bmp = extract_from_icon(hicon);
    // SAFETY: `hicon` came from SHGetFileInfoW and is owned by us.
    unsafe {
        let _ = DestroyIcon(hicon);
    }
    bmp
}

/// Read `hicon`'s pixels into a 32-bpp top-down BGRA buffer and encode it as a
/// BMP. `hbmColor` carries per-pixel alpha for modern icons; a legacy icon
/// leaves it zero, and then the 1-bit `hbmMask` supplies the transparency.
///
/// One `unsafe` block: every handle here is valid for the call, and the GDI
/// objects `GetIconInfo` hands back are deleted before returning.
fn extract_from_icon(hicon: windows::Win32::UI::WindowsAndMessaging::HICON) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetDC, GetObjectW, ReleaseDC};
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

    // SAFETY: `hicon` is a valid icon handle for the duration of this call.
    unsafe {
        let mut ii = ICONINFO::default();
        if GetIconInfo(hicon, &mut ii).is_err() {
            return None;
        }
        let (color, mask) = (ii.hbmColor, ii.hbmMask);

        let mut bm = BITMAP::default();
        let got = GetObjectW(
            color.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut c_void),
        );
        let (w, h) = (bm.bmWidth, bm.bmHeight);

        let pixels = if got != 0 && (1..=256).contains(&w) && (1..=256).contains(&h) {
            let hdc = GetDC(None);
            let result = read_color(hdc, color, w, h).and_then(|mut pixels| {
                if pixels.chunks_exact(4).all(|px| px[3] == 0) {
                    // Legacy icon: take transparency from the AND mask.
                    let alpha = read_mask_alpha(hdc, mask, w, h)?;
                    for (px, a) in pixels.chunks_exact_mut(4).zip(alpha) {
                        px[3] = a;
                    }
                }
                Some(pixels)
            });
            ReleaseDC(None, hdc);
            result
        } else {
            None
        };

        // GDI objects returned by GetIconInfo are ours to delete.
        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        pixels.and_then(|pixels| encode_bmp(w as u32, h as u32, &pixels))
    }
}

/// `GetDIBits` a 32-bpp bitmap into top-down BGRA, matching `hbmColor`.
fn read_color(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    color: windows::Win32::Graphics::Gdi::HBITMAP,
    w: i32,
    h: i32,
) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, GetDIBits,
    };

    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = w;
    bmi.bmiHeader.biHeight = -h; // top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    // SAFETY: `hdc` is live and `pixels`/`bmi` describe its 32-bpp top-down size.
    let lines = unsafe {
        GetDIBits(
            hdc,
            color,
            0,
            h as u32,
            Some(pixels.as_mut_ptr() as *mut c_void),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    (lines == h).then_some(pixels)
}

/// One alpha byte per pixel from a 1-bpp AND mask: mask bit set means the pixel
/// is transparent, clear means opaque.
fn read_mask_alpha(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    mask: windows::Win32::Graphics::Gdi::HBITMAP,
    w: i32,
    h: i32,
) -> Option<Vec<u8>> {
    let pixels = read_color(hdc, mask, w, h)?;
    Some(
        pixels
            .chunks_exact(4)
            .map(|pixel| if pixel[0] == 0 { 255 } else { 0 })
            .collect(),
    )
}

/// Wrap top-down BGRA pixels in a BITMAPV4HEADER BMP (bottom-up rows).
///
/// Returns `None` when all pixels remain transparent after mask conversion.
fn encode_bmp(width: u32, height: u32, top_down_bgra: &[u8]) -> Option<Vec<u8>> {
    if !top_down_bgra.chunks_exact(4).any(|px| px[3] != 0) {
        return None;
    }
    let row = width as usize * 4;
    let pixel_bytes = row * height as usize;
    let mut out = Vec::with_capacity(14 + 108 + pixel_bytes);
    // BITMAPFILEHEADER
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((14 + 108 + pixel_bytes) as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&122u32.to_le_bytes()); // 14 + 108
    // BITMAPV4HEADER (108 bytes): BI_BITFIELDS with an explicit alpha mask, the
    // exact layout `image`'s encoder writes for RGBA and its decoder reads back.
    out.extend_from_slice(&108u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes()); // positive: bottom-up rows
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes()); // x px/m
    out.extend_from_slice(&0i32.to_le_bytes()); // y px/m
    out.extend_from_slice(&0u32.to_le_bytes()); // clr used
    out.extend_from_slice(&0u32.to_le_bytes()); // clr important
    out.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // red mask
    out.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // green mask
    out.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // blue mask
    out.extend_from_slice(&0xFF00_0000u32.to_le_bytes()); // alpha mask
    out.extend_from_slice(&0x7352_4742u32.to_le_bytes()); // sRGB
    for _ in 0..12 {
        out.extend_from_slice(&0u32.to_le_bytes()); // endpoints + gamma
    }
    // File order is bottom-up; the DIB we drew into is top-down.
    for y in (0..height as usize).rev() {
        out.extend_from_slice(&top_down_bgra[y * row..y * row + row]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_icon_mask_converts_black_and_white_without_palette_output() {
        use windows::Win32::Graphics::Gdi::{
            CreateBitmap, DeleteObject, GetDC, HBITMAP, ReleaseDC,
        };

        let bits = [0x40u8, 0];
        // SAFETY: two word-aligned monochrome pixels; both handles are released.
        let (alpha, invalid) = unsafe {
            let mask = CreateBitmap(2, 1, 1, 1, Some(bits.as_ptr().cast()));
            assert!(!mask.is_invalid());
            let hdc = GetDC(None);
            let alpha = read_mask_alpha(hdc, mask, 2, 1);
            let invalid = read_mask_alpha(hdc, HBITMAP::default(), 2, 1);
            let _ = DeleteObject(mask.into());
            ReleaseDC(None, hdc);
            (alpha, invalid)
        };
        assert_eq!(alpha, Some(vec![255, 0]));
        assert_eq!(invalid, None);
    }

    /// Extracts the icon from a real executable on this machine and checks the
    /// bytes form a plausible V4 BMP. Run explicitly:
    /// `cargo test -p winbattery-app appicon_live -- --ignored`
    #[test]
    #[ignore = "touches the shell and real executables; run explicitly"]
    fn appicon_live_extracts_a_real_icon() {
        // A spread of executables: the test binary itself plus system and
        // third-party apps that ship a real icon. At least one must yield a
        // valid, alpha-carrying BMP — proof the extract→encode pipeline works.
        let candidates = [
            std::env::current_exe()
                .ok()
                .and_then(|p| p.to_str().map(str::to_string)),
            Some(r"C:\Windows\explorer.exe".to_string()),
            Some(r"C:\Windows\System32\notepad.exe".to_string()),
            Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_string()),
        ];
        let mut checked = 0;
        for path in candidates.into_iter().flatten() {
            let Some(bmp) = extract_bmp(&path) else {
                continue;
            };
            checked += 1;
            assert_eq!(&bmp[..2], b"BM", "{path}: BMP signature");
            assert_eq!(
                u32::from_le_bytes(bmp[14..18].try_into().unwrap()),
                108,
                "{path}: BITMAPV4HEADER carries the alpha mask the decoder needs"
            );
            // Alpha bitfield lives at file offset 66 (14 file + 40 info + 12 masks...).
            assert_eq!(
                u32::from_le_bytes(bmp[66..70].try_into().unwrap()),
                0xFF00_0000,
                "{path}: an explicit alpha bitfield"
            );
            assert!(bmp.len() > 122, "{path}: header plus pixels");
            assert!(
                bmp[122..].chunks_exact(4).any(|px| px[3] != 0),
                "{path}: real alpha, not an all-transparent buffer"
            );
        }
        assert!(checked > 0, "at least one real executable supplied an icon");
    }
}
#[test]
fn icon_misses_are_single_flight_and_failures_are_cached() {
    let mut cache = Cache::default();
    assert!(!cache.request(""));
    assert!(cache.request("first.exe"));
    assert!(!cache.request("first.exe"));
    assert!(!cache.request("second.exe"));
    cache.complete("first.exe".into(), None);
    assert!(!cache.request("first.exe"));
    assert!(cache.request("second.exe"));
    cache.complete("second.exe".into(), None);
    assert!(!cache.request("second.exe"));
}
