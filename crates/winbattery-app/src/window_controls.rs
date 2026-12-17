use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow, ScreenToClient,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetClientRect, GetWindowRect, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTCLOSE,
    HTLEFT, HTMAXBUTTON, HTMINBUTTON, HTTOP, IsZoomed, MINMAXINFO, PostMessageW, SM_CYFRAME,
    WM_APP, WM_DPICHANGED, WM_GETMINMAXINFO, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDBLCLK,
    WM_NCLBUTTONDOWN, WM_SIZE,
};

use crate::prefs::UiScale;

const SUBCLASS_ID: usize = 1;
const APPLY_SCALE: u32 = WM_APP + 0x2b1;

pub fn install(hwnd: HWND, scale: UiScale) -> windows::core::Result<()> {
    unsafe {
        SetWindowSubclass(
            hwnd,
            Some(window_proc),
            SUBCLASS_ID,
            scale.percent() as usize,
        )
        .ok()?;
    }
    unsafe {
        PostMessageW(
            Some(hwnd),
            APPLY_SCALE,
            WPARAM(scale.percent() as usize),
            LPARAM(1),
        )
    }
}

pub fn request_scale(hwnd: HWND, scale: UiScale) -> windows::core::Result<()> {
    unsafe {
        PostMessageW(
            Some(hwnd),
            APPLY_SCALE,
            WPARAM(scale.percent() as usize),
            LPARAM(0),
        )
    }
}

fn startup_client_size(percent: usize, work: Option<(i32, i32)>) -> (i32, i32) {
    let factor = percent as f32 / 100.0;
    let width = (980.0 * factor).round() as i32;
    let height = (560.0 * factor).round() as i32;
    match work {
        Some((work_width, work_height)) => (width.min(work_width), height.min(work_height)),
        None => (width, height),
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    percent: usize,
) -> LRESULT {
    unsafe {
        match message {
            WM_NCHITTEST => {
                let native = DefWindowProcW(hwnd, message, wparam, lparam);
                if (HTLEFT as isize..=HTBOTTOMRIGHT as isize).contains(&native.0) {
                    return native;
                }
                let mut point = POINT {
                    x: lparam.0 as i16 as i32,
                    y: (lparam.0 >> 16) as i16 as i32,
                };
                let mut client = RECT::default();
                if !ScreenToClient(hwnd, &mut point).as_bool()
                    || GetClientRect(hwnd, &mut client).is_err()
                {
                    return DefSubclassProc(hwnd, message, wparam, lparam);
                }
                if !IsZoomed(hwnd).as_bool()
                    && point.y >= 0
                    && point.y <= GetSystemMetricsForDpi(SM_CYFRAME, GetDpiForWindow(hwnd))
                {
                    return LRESULT(HTTOP as isize);
                }
                let factor = percent as f32 / 100.0;
                let width = client.right as f32 / factor;
                let metrics = crate::Metrics::new(width, client.bottom as f32 / factor);
                let x = point.x as f32 / factor;
                let y = point.y as f32 / factor;
                if x >= metrics.sidebar && x < width && y >= 0.0 && y < metrics.caption_height {
                    if y >= metrics.caption_pad && y < metrics.caption_pad + metrics.caption_button
                    {
                        for (index, hit) in
                            [HTCLOSE, HTMAXBUTTON, HTMINBUTTON].into_iter().enumerate()
                        {
                            let right = width
                                - metrics.caption_pad
                                - index as f32 * (metrics.caption_button + metrics.caption_gap);
                            if x >= right - metrics.caption_button && x < right {
                                return LRESULT(hit as isize);
                            }
                        }
                    }
                    return LRESULT(HTCAPTION as isize);
                }
                LRESULT(HTCLIENT as isize)
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if wparam.0 == HTCAPTION as usize => {
                DefWindowProcW(hwnd, message, wparam, lparam)
            }
            APPLY_SCALE | WM_DPICHANGED => {
                let chosen = if message == APPLY_SCALE {
                    wparam.0
                } else {
                    percent
                };
                let Some(scale) = u16::try_from(chosen)
                    .ok()
                    .and_then(|value| UiScale::try_from(value).ok())
                else {
                    return LRESULT(0);
                };
                if message == APPLY_SCALE
                    && !SetWindowSubclass(hwnd, Some(window_proc), SUBCLASS_ID, chosen).as_bool()
                {
                    crate::log::warn(
                        "app.ui_scale_failed",
                        "window scale state could not be updated",
                    );
                    return LRESULT(0);
                }
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_err() {
                    crate::log::warn("app.ui_scale_failed", "window bounds unavailable");
                    return LRESULT(0);
                }
                if message == APPLY_SCALE && lparam.0 == 1 {
                    let mut client = RECT::default();
                    if GetClientRect(hwnd, &mut client).is_ok() {
                        let frame_width = (rect.right - rect.left) - client.right;
                        let frame_height = (rect.bottom - rect.top) - client.bottom;
                        let mut info = MONITORINFO {
                            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                            ..Default::default()
                        };
                        let work = GetMonitorInfoW(
                            MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
                            &mut info,
                        )
                        .as_bool()
                        .then(|| {
                            (
                                info.rcWork.right - info.rcWork.left - frame_width,
                                info.rcWork.bottom - info.rcWork.top - frame_height,
                            )
                        });
                        let (width, height) = startup_client_size(percent, work);
                        let width = width + frame_width;
                        let height = height + frame_height;
                        rect.left += (rect.right - rect.left - width) / 2;
                        rect.top += (rect.bottom - rect.top - height) / 2;
                        rect.right = rect.left + width;
                        rect.bottom = rect.top + height;
                    }
                }
                let dpi = u32::from(scale.percent()) * 96 / 100;
                let result = DefSubclassProc(
                    hwnd,
                    WM_DPICHANGED,
                    WPARAM((dpi | (dpi << 16)) as usize),
                    LPARAM((&rect as *const RECT) as isize),
                );
                let mut client = RECT::default();
                if GetClientRect(hwnd, &mut client).is_ok() {
                    DefSubclassProc(
                        hwnd,
                        WM_SIZE,
                        WPARAM(0),
                        LPARAM(((client.bottom as u32) << 16 | client.right as u32) as isize),
                    );
                }
                crate::log::detailed(
                    winbattery_core::devlog::Level::Info,
                    "app.ui_scale_applied",
                    "interface render and input scale applied",
                    None,
                    None,
                    Some("applied"),
                    serde_json::json!({"percent":scale.percent(),"render_dpi":dpi,"os_dpi_event":message == WM_DPICHANGED}),
                );
                result
            }
            WM_GETMINMAXINFO if lparam.0 != 0 => {
                let result = DefSubclassProc(hwnd, message, wparam, lparam);
                let mut outer = RECT::default();
                let mut client = RECT::default();
                if GetWindowRect(hwnd, &mut outer).is_ok()
                    && GetClientRect(hwnd, &mut client).is_ok()
                {
                    let info = &mut *(lparam.0 as *mut MINMAXINFO);
                    info.ptMinTrackSize.x =
                        980 + (outer.right - outer.left) - (client.right - client.left);
                    info.ptMinTrackSize.y =
                        560 + (outer.bottom - outer.top) - (client.bottom - client.top);
                }
                result
            }
            WM_NCDESTROY => {
                let _ = RemoveWindowSubclass(hwnd, Some(window_proc), SUBCLASS_ID);
                DefSubclassProc(hwnd, message, wparam, lparam)
            }
            _ => DefSubclassProc(hwnd, message, wparam, lparam),
        }
    }
}

#[cfg(test)]
#[path = "tests/window_controls.rs"]
mod tests;
