//! One app per session. The first process claims a named mutex and owns the
//! window; a later launch asks that window to come forward and exits, so a
//! double click on the shortcut never leaves two icons or two windows.

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::{HSTRING, PCWSTR, w};

/// The claim, kept so it can be given up before this process hands off to an
/// elevated copy. Held as a raw value because the handle is not `Send`.
static INSTANCE: std::sync::Mutex<Option<isize>> = std::sync::Mutex::new(None);

/// True when this process should open the window. The mutex handle is held for
/// the life of the process; the OS releases it on exit.
pub fn claim() -> bool {
    // A verification run opens a second window beside the owner's without
    // taking the claim; the name is fixed otherwise. See
    // .cykeek/verify/capability.md.
    let renamed = std::env::var("BG_INSTANCE")
        .ok()
        .filter(|value| !value.is_empty())
        .map(|value| HSTRING::from(format!("Local\\WinBattery.{value}")));
    let name = match &renamed {
        Some(text) => PCWSTR(text.as_ptr()),
        None => w!("Local\\WinBattery.App"),
    };
    unsafe {
        match CreateMutexW(None, true, name) {
            Ok(handle) => {
                let first = GetLastError() != ERROR_ALREADY_EXISTS;
                if first {
                    if let Ok(mut slot) = INSTANCE.lock() {
                        *slot = Some(handle.0 as isize);
                    }
                } else {
                    // Opened the name that already exists: close our reference,
                    // the owner keeps its own.
                    let _ = CloseHandle(handle);
                }
                first
            }
            // The named object is a courtesy, not a lock on the service: if the
            // kernel refuses it, a second window is worse than no window only
            // in that it confuses, never in what it enforces.
            Err(_) => true,
        }
    }
}

/// Give the claim up before this process is replaced. The elevated copy starts
/// while this one is still alive and would otherwise find the name taken, exit
/// as a duplicate, and leave nothing running.
pub fn release() {
    let Ok(mut slot) = INSTANCE.lock() else {
        return;
    };
    if let Some(raw) = slot.take() {
        unsafe {
            let _ = CloseHandle(HANDLE(raw as *mut std::ffi::c_void));
        }
    }
}
