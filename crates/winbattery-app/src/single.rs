use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::{HSTRING, PCWSTR, w};

static INSTANCE: std::sync::Mutex<Option<isize>> = std::sync::Mutex::new(None);

pub fn claim() -> bool {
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
                    let _ = CloseHandle(handle);
                }
                first
            }

            Err(_) => true,
        }
    }
}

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
