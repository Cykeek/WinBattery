//! Starts the service before the window needs it.
//!
//! The app is the only thing the owner launches, so it owns the lifecycle: if
//! the pipe answers it does nothing; otherwise it installs the service from the
//! binary shipped beside it, starts it, and waits for the pipe. Every failure
//! comes back as text the window can show, never as a guess.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use winbattery_core::ipc::{Request, Response};

const SERVICE_NAME: &str = "WinBattery";
const SERVICE_EXE: &str = "winbattery-service.exe";
const PIPE_WAIT: Duration = Duration::from_secs(20);
/// CREATE_NO_WINDOW, so sc.exe and the installer do not flash a console.
const NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Startup {
    Starting,
    Ready,
    /// The service could not be installed or started; nothing is listening.
    Failed(String),
    /// The service is registered and running, but it is not answering. The
    /// difference matters: one is a missing service, the other a broken one,
    /// and the window must not claim the first when it means the second.
    Unresponsive(String),
}

pub fn ensure_service() -> Startup {
    if pipe_answers(Duration::from_millis(700)) {
        return Startup::Ready;
    }

    if let Err(error) = ensure_registered() {
        return Startup::Failed(error);
    }

    // A service that already runs needs no start, and starting it needs a
    // privilege the window does not need just to read a running service.
    let mut running = service_running();
    if running && let Err(error) = restart_if_stale() {
        return Startup::Unresponsive(error);
    }
    if running {
        // The restart either replaced the running image or left it alone.
        running = service_running();
    }
    if !running && let Err(error) = start_service() {
        return Startup::Failed(error);
    }

    // A service that was already up has had its chance: it either answers now
    // or it is wedged, and a long wait would only delay telling the owner.
    let window = if running {
        Duration::from_secs(3)
    } else {
        PIPE_WAIT
    };
    if pipe_answers(window) {
        Startup::Ready
    } else if running {
        Startup::Unresponsive(
            "The service is running, but it did not answer the window.".to_string(),
        )
    } else {
        Startup::Unresponsive(format!(
            "The service started but the pipe did not answer within {} seconds.",
            PIPE_WAIT.as_secs()
        ))
    }
}

/// Whether SCM reports the service running. `sc query` needs only read access,
/// which is exactly the access a window legitimately has.
fn service_running() -> bool {
    let Ok(output) = sc(&["query", SERVICE_NAME]) else {
        return false;
    };
    sc_text(&output).contains("RUNNING")
}

/// An installed service keeps the image it started with. After an upgrade the
/// old build would keep running — and keep enforcing the old rules — until the
/// machine reboots. So a service whose binary is newer than its process is
/// restarted onto this build before the window reports anything.
///
/// Returns Ok even when the service is left alone: a restart is only attempted
/// where this process can manage services, and only when the file is provably
/// newer than the running image.
fn restart_if_stale() -> Result<(), String> {
    if !can_manage_services() {
        return Ok(());
    }
    let Some(binary) = registered_binary() else {
        return Ok(());
    };
    let binary = PathBuf::from(binary.trim_matches('"'));
    let Ok(modified) = std::fs::metadata(&binary).and_then(|meta| meta.modified()) else {
        return Ok(());
    };
    let Some(pid) = service_pid() else {
        return Ok(());
    };
    let Some(started) = process_started_at(pid) else {
        return Ok(());
    };
    // A second of slack: the file and the process cannot be ordered more
    // tightly than the file system's timestamps.
    if modified <= started + Duration::from_secs(1) {
        return Ok(());
    }

    let _ = sc(&["stop", SERVICE_NAME]);
    let stopped = Instant::now() + Duration::from_secs(15);
    while service_running() {
        if Instant::now() >= stopped {
            return Err("The service did not stop for this update.".to_string());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    if let Err(error) = start_service() {
        return Err(format!("The updated service did not start: {error}"));
    }
    if !pipe_answers(PIPE_WAIT) {
        return Err("The updated service started but did not answer.".to_string());
    }
    Ok(())
}

/// The service's process id, from the same query that reports its state.
fn service_pid() -> Option<u32> {
    let output = sc(&["queryex", SERVICE_NAME]).ok()?;
    sc_text(&output).lines().find_map(|line| {
        line.trim()
            .strip_prefix("PID")
            .and_then(|rest| rest.trim_start_matches([' ', ':']).trim().parse().ok())
    })
}

/// When the service process started, in the same clock as file timestamps.
fn process_started_at(pid: u32) -> Option<std::time::SystemTime> {
    use windows::Win32::Foundation::{CloseHandle, FILETIME};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut creation = FILETIME::default();
    let mut exit = FILETIME::default();
    let mut kernel = FILETIME::default();
    let mut user = FILETIME::default();
    let read = unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) };
    unsafe {
        let _ = CloseHandle(handle);
    }
    read.ok()?;
    // FILETIME counts 100 ns ticks from 1601; SystemTime counts from 1970.
    let ticks = ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
    const EPOCH_DIFFERENCE: u64 = 11_644_473_600;
    let seconds = ticks / 10_000_000;
    if seconds < EPOCH_DIFFERENCE {
        return None;
    }
    Some(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(seconds - EPOCH_DIFFERENCE))
}

fn pipe_answers(window: Duration) -> bool {
    let deadline = Instant::now() + window;
    loop {
        if matches!(crate::client::request(&Request::Ping), Ok(Response::Pong)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

fn service_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(|dir| dir.to_path_buf())
}

fn sc(args: &[&str]) -> Result<std::process::Output, String> {
    use std::os::windows::process::CommandExt;

    Command::new("sc.exe")
        .args(args)
        .stdin(Stdio::null())
        .creation_flags(NO_WINDOW)
        .output()
        .map_err(|error| format!("sc {args:?} could not run: {error}"))
}

fn sc_text(output: &std::process::Output) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    text.trim().to_string()
}

/// The binary the service is registered to run, as SCM reports it.
fn registered_binary() -> Option<String> {
    let output = sc(&["qc", SERVICE_NAME]).ok()?;
    if !output.status.success() {
        return None;
    }
    sc_text(&output).lines().find_map(|line| {
        line.trim()
            .strip_prefix("BINARY_PATH_NAME")
            .map(|rest| rest.trim_start_matches([' ', ':']).trim().to_string())
    })
}

/// The service is only useful if it runs *this* build. An install from another
/// folder keeps working until the folder moves, and then every start fails with
/// a path error the owner cannot see — so the path is checked every launch.
fn ensure_registered() -> Result<(), String> {
    let exe = service_exe()?;
    let want = format!("\"{}\"", exe.display());

    match registered_binary() {
        None => install_service(),
        Some(path) if path.eq_ignore_ascii_case(&want) => Ok(()),
        Some(_) => repoint(&want),
    }
}

fn repoint(binary: &str) -> Result<(), String> {
    let output = sc(&["config", SERVICE_NAME, "binPath=", binary])?;
    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "Repointing the service to this build failed: {}",
            sc_text(&output)
        ))
    }
}

fn service_exe() -> Result<PathBuf, String> {
    let Some(dir) = service_dir() else {
        return Err("The app cannot find its own folder.".to_string());
    };
    let exe = dir.join(SERVICE_EXE);
    if exe.exists() {
        Ok(exe)
    } else {
        Err(format!("{} is missing beside the app.", exe.display()))
    }
}

fn install_service() -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    let exe = service_exe()?;
    let output = Command::new(&exe)
        .arg("--install")
        .stdin(Stdio::null())
        .creation_flags(NO_WINDOW)
        .output()
        .map_err(|error| format!("installing the service failed: {error}"))?;

    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "Installing the service failed: {}",
            sc_text(&output)
        ))
    }
}

fn start_service() -> Result<(), String> {
    let output = sc(&["start", SERVICE_NAME])?;
    let text = sc_text(&output);
    // 1056 is "an instance is already running"; that is the outcome we want.
    if output.status.success() || text.contains("1056") {
        Ok(())
    } else {
        Err(format!("Starting the service failed: {text}"))
    }
}

/// The only privilege this app needs is the right to manage its own service,
/// so that is what "elevated" means here — not a token query, the capability.
pub fn can_manage_services() -> bool {
    use windows::Win32::System::Services::{
        CloseServiceHandle, OpenSCManagerW, SC_MANAGER_CREATE_SERVICE,
    };
    use windows::core::PCWSTR;

    let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CREATE_SERVICE) };
    match scm {
        Ok(handle) => {
            unsafe {
                let _ = CloseServiceHandle(handle);
            }
            true
        }
        Err(_) => false,
    }
}

/// Relaunch this executable elevated. Windows shows the consent prompt before
/// the child starts; if the owner declines, nothing runs and we exit quietly.
fn relaunch_elevated() -> bool {
    use std::os::windows::ffi::OsStrExt;

    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{PCWSTR, w};

    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let wide: Vec<u16> = exe
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let started = unsafe {
        ShellExecuteW(
            None,
            w!("runas"),
            PCWSTR(wide.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW reports success as a value greater than 32.
    started.0 as usize > 32
}

/// True when this process already holds the rights the service needs, or when
/// the test seam says to carry on without them.
pub fn elevated() -> bool {
    std::env::var_os("BG_SKIP_ELEVATION").is_some() || can_manage_services()
}

/// True when this process may continue. A false answer means the elevated copy
/// was launched (or the owner declined the prompt) and this one must exit.
pub fn ensure_elevated() -> bool {
    if elevated() {
        return true;
    }
    let _ = relaunch_elevated();
    false
}
