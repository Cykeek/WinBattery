use std::sync::Once;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use crate::tray_icon;

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
    Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW, IDI_APPLICATION, LoadIconW,
    MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SW_HIDE, SW_SHOW, SetForegroundWindow, ShowWindow, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP,
    WM_CLOSE, WM_DESTROY, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

const TRAY_CALLBACK: u32 = WM_APP + 1;

const TRAY_COMMAND: u32 = WM_APP + 2;

const CMD_OPEN: usize = 1;
const CMD_EXIT: usize = 2;

const CMD_ACTIVATE: usize = 3;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);

static KEEP_RUNNING: AtomicBool = AtomicBool::new(true);

static FORCE_QUIT: AtomicBool = AtomicBool::new(false);

static ACCENT: AtomicU32 = AtomicU32::new(0x0067C0FF);

pub fn set_main_window(hwnd: isize) {
    MAIN_HWND.store(hwnd, Ordering::SeqCst);
}

pub fn set_keep_running(keep: bool) {
    KEEP_RUNNING.store(keep, Ordering::SeqCst);
}

pub fn close_hides_window() -> bool {
    !FORCE_QUIT.load(Ordering::SeqCst) && KEEP_RUNNING.load(Ordering::SeqCst)
}

pub fn hide_main() {
    let hwnd = MAIN_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        unsafe {
            let _ = ShowWindow(HWND(hwnd as *mut core::ffi::c_void), SW_HIDE);
        }
    }
}

unsafe fn show_main() {
    let hwnd = MAIN_HWND.load(Ordering::SeqCst);
    if hwnd != 0 {
        let window = HWND(hwnd as *mut core::ffi::c_void);
        unsafe {
            let _ = ShowWindow(window, SW_SHOW);
            let _ = SetForegroundWindow(window);
        }
    }
}

pub fn activate_existing() {
    unsafe {
        for _ in 0..30 {
            if let Ok(window) = FindWindowW(w!("WinBatteryTray"), PCWSTR::null()) {
                let _ = PostMessageW(Some(window), TRAY_COMMAND, WPARAM(CMD_ACTIVATE), LPARAM(0));
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

pub fn start(accent: u32) {
    ACCENT.store(accent, Ordering::SeqCst);
    static STARTED: Once = Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| unsafe { run() });
    });
}

unsafe fn run() {
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            return;
        };
        let instance = HINSTANCE(module.0);

        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance,
            lpszClassName: w!("WinBatteryTray"),
            ..Default::default()
        };

        let _ = RegisterClassW(&class);

        let Ok(window) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("WinBatteryTray"),
            w!("WinBattery"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        ) else {
            return;
        };
        TRAY_HWND.store(window.0 as isize, Ordering::SeqCst);

        TASKBAR_CREATED.store(
            RegisterWindowMessageW(w!("TaskbarCreated")),
            Ordering::SeqCst,
        );

        if !add_icon(window) {
            crate::log::warn(
                "app.tray_icon_refused",
                "shell notification icon was refused",
            );
            eprintln!("shell notification icon was refused");
        }

        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

unsafe fn add_icon(window: HWND) -> bool {
    unsafe {
        let accent = ACCENT.load(Ordering::SeqCst);

        let icon = tray_icon::icon(accent)
            .unwrap_or_else(|| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: TRAY_CALLBACK,
            hIcon: icon,
            ..Default::default()
        };
        let tip: Vec<u16> = "WinBattery"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let length = tip.len().min(data.szTip.len());
        data.szTip[..length].copy_from_slice(&tip[..length]);
        let added = Shell_NotifyIconW(NIM_ADD, &data).as_bool();

        probe(window, added);
        added
    }
}

fn note(text: &str) {
    if let Ok(path) = std::env::var("BG_TRAY_PROBE") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{text}");
        }
    }
}

unsafe fn probe(window: HWND, added: bool) {
    let Ok(path) = std::env::var("BG_TRAY_PROBE") else {
        return;
    };
    unsafe {
        let identifier = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: window,
            uID: 1,
            ..Default::default()
        };
        let line = match Shell_NotifyIconGetRect(&identifier) {
            Ok(rect) => format!(
                "add={added} getrect=ok left={} top={} right={} bottom={}",
                rect.left, rect.top, rect.right, rect.bottom
            ),
            Err(error) => format!("add={added} getrect=failed {error}"),
        };
        note(&line);
        let _ = tray_icon::write_bmp(
            ACCENT.load(Ordering::SeqCst),
            &std::path::Path::new(&path).with_extension("bmp"),
        );
    }
}

unsafe fn remove_icon(window: HWND) {
    unsafe {
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_DELETE, &data);
    }
}

unsafe extern "system" fn wnd_proc(
    window: HWND,
    message: u32,
    _wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == TRAY_COMMAND {
        match _wparam.0 {
            CMD_OPEN | CMD_ACTIVATE => unsafe { show_main() },
            CMD_EXIT => unsafe { quit() },
            _ => {}
        }
        return LRESULT(0);
    }

    if message == TRAY_CALLBACK {
        match lparam.0 as u32 {
            WM_LBUTTONUP => unsafe { show_main() },
            WM_RBUTTONUP => unsafe {
                note("callback=right-click");
                open_menu(window)
            },
            _ => {}
        }
        return LRESULT(0);
    }

    if message == TASKBAR_CREATED.load(Ordering::SeqCst) {
        note("taskbar-created");
        unsafe {
            add_icon(window);
        }
        return LRESULT(0);
    }

    match message {
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(window);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                remove_icon(window);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(window, message, _wparam, lparam) },
    }
}

unsafe fn open_menu(owner: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, w!("Open WinBattery"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("Exit WinBattery"));

        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(owner);
        let command = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            None,
            owner,
            None,
        );
        let _ = DestroyMenu(menu);
        note(&format!("track-popup-returned={}", command.0));
        if command.0 != 0 {
            let _ = PostMessageW(
                Some(owner),
                TRAY_COMMAND,
                WPARAM(command.0 as usize),
                LPARAM(0),
            );
        }
    }
}

pub fn exit() {
    unsafe { quit() }
}

unsafe fn quit() {
    unsafe {
        let icon = TRAY_HWND.load(Ordering::SeqCst);
        if icon != 0 {
            remove_icon(HWND(icon as *mut core::ffi::c_void));
        }
        FORCE_QUIT.store(true, Ordering::SeqCst);
        let main = MAIN_HWND.load(Ordering::SeqCst);
        if main == 0 {
            std::process::exit(0);
        }
        let _ = PostMessageW(
            Some(HWND(main as *mut core::ffi::c_void)),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        );
    }
}
