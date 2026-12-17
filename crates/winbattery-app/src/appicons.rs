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

fn extract_bmp(path: &str) -> Option<Vec<u8>> {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows::Win32::UI::Shell::{SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
    use windows::core::PCWSTR;

    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut info = SHFILEINFOW::default();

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

    unsafe {
        let _ = DestroyIcon(hicon);
    }
    bmp
}

fn extract_from_icon(hicon: windows::Win32::UI::WindowsAndMessaging::HICON) -> Option<Vec<u8>> {
    use windows::Win32::Graphics::Gdi::{BITMAP, DeleteObject, GetDC, GetObjectW, ReleaseDC};
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};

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

        let _ = DeleteObject(color.into());
        let _ = DeleteObject(mask.into());
        pixels.and_then(|pixels| encode_bmp(w as u32, h as u32, &pixels))
    }
}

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
    bmi.bmiHeader.biHeight = -h;
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;
    let mut pixels = vec![0u8; (w * h * 4) as usize];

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

fn encode_bmp(width: u32, height: u32, top_down_bgra: &[u8]) -> Option<Vec<u8>> {
    if !top_down_bgra.chunks_exact(4).any(|px| px[3] != 0) {
        return None;
    }
    let row = width as usize * 4;
    let pixel_bytes = row * height as usize;
    let mut out = Vec::with_capacity(14 + 108 + pixel_bytes);

    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((14 + 108 + pixel_bytes) as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&122u32.to_le_bytes());

    out.extend_from_slice(&108u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&3u32.to_le_bytes());
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
    out.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
    out.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
    out.extend_from_slice(&0xFF00_0000u32.to_le_bytes());
    out.extend_from_slice(&0x7352_4742u32.to_le_bytes());
    for _ in 0..12 {
        out.extend_from_slice(&0u32.to_le_bytes());
    }

    for y in (0..height as usize).rev() {
        out.extend_from_slice(&top_down_bgra[y * row..y * row + row]);
    }
    Some(out)
}

#[cfg(test)]
#[path = "tests/appicons.rs"]
mod tests;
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
