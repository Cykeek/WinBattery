use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::startup_loading::Stage;
use winbattery_core::devlog::Level;
use winbattery_core::error_codes::{DiagnosticCode, DiagnosticError};
use winbattery_core::ipc::Response;

const SERVICE_NAME: &str = "WinBattery";
const SERVICE_EXE: &str = "winbattery-service.exe";
const PIPE_WAIT: Duration = Duration::from_secs(20);

const NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Startup {
    Starting,
    Ready,

    Failed(DiagnosticError),
    Stopped(DiagnosticError),

    Unresponsive(DiagnosticError),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServiceState {
    Stopped,
    Running,
}

pub fn ensure_service(mut progress: impl FnMut(Stage)) -> Startup {
    progress(Stage::Checking);
    crate::log::info("bootstrap.ensure_service", "ensuring service at startup");

    if let Err(error) = refresh_image(&mut progress) {
        crate::log::detailed(
            Level::Error,
            "bootstrap.image_failed",
            error.clone(),
            Some(format!("{:?}", DiagnosticCode::ServiceImage)),
            None,
            Some("error"),
            serde_json::Value::Null,
        );
        return classify_lifecycle_failure(
            DiagnosticError::new(DiagnosticCode::ServiceImage, error),
            Startup::Failed,
        );
    }

    progress(Stage::Checking);
    if pipe_answers(Duration::from_millis(700)) {
        progress(Stage::ReadingStatus);
        crate::log::detailed(
            Level::Info,
            "bootstrap.pipe_ready",
            "service pipe answered immediately",
            None,
            None,
            Some("ready"),
            serde_json::json!({"stage": "initial"}),
        );
        return Startup::Ready;
    }

    if let Err(error) = ensure_registered_for_this_launch() {
        crate::log::detailed(
            Level::Error,
            "bootstrap.registration_failed",
            error.clone(),
            Some(format!("{:?}", DiagnosticCode::ServiceRegistration)),
            None,
            Some("error"),
            serde_json::Value::Null,
        );
        return classify_lifecycle_failure(
            DiagnosticError::new(DiagnosticCode::ServiceRegistration, error),
            Startup::Failed,
        );
    }

    let mut running = service_running();
    crate::log::detailed(
        Level::Info,
        "bootstrap.service_state",
        "checked whether the service is already running",
        None,
        None,
        None,
        serde_json::json!({"running": running}),
    );
    if running && let Err(error) = restart_if_stale(&mut progress) {
        crate::log::detailed(
            Level::Warn,
            "bootstrap.restart_failed",
            error.clone(),
            Some(format!("{:?}", DiagnosticCode::ServiceRestart)),
            None,
            Some("error"),
            serde_json::Value::Null,
        );
        return classify_lifecycle_failure(
            DiagnosticError::new(DiagnosticCode::ServiceRestart, error),
            Startup::Unresponsive,
        );
    }
    if running {
        running = service_running();
    }
    if !running {
        progress(Stage::Starting);
    }
    if !running && let Err(error) = start_service() {
        crate::log::detailed(
            Level::Error,
            "bootstrap.start_failed",
            error.clone(),
            Some(format!("{:?}", DiagnosticCode::ServiceStart)),
            None,
            Some("error"),
            serde_json::Value::Null,
        );
        return classify_lifecycle_failure(
            DiagnosticError::new(DiagnosticCode::ServiceStart, error),
            Startup::Failed,
        );
    }

    let window = if running {
        Duration::from_secs(3)
    } else {
        PIPE_WAIT
    };
    progress(Stage::Waiting);
    if pipe_answers(window) {
        progress(Stage::ReadingStatus);
        crate::log::detailed(
            Level::Info,
            "bootstrap.ready",
            "service pipe answered after lifecycle check",
            None,
            Some(window.as_millis() as u64),
            Some("ready"),
            serde_json::json!({"running": running, "waited_ms": window.as_millis() as u64}),
        );
        Startup::Ready
    } else if running {
        let message = "The service is running, but it did not answer the window.".to_string();
        crate::log::detailed(
            Level::Error,
            "bootstrap.unresponsive",
            message.clone(),
            Some(format!("{:?}", DiagnosticCode::RequestTimeout)),
            Some(window.as_millis() as u64),
            Some("error"),
            serde_json::json!({"running": running, "waited_ms": window.as_millis() as u64}),
        );
        Startup::Unresponsive(DiagnosticError::new(
            DiagnosticCode::RequestTimeout,
            message,
        ))
    } else {
        let message = format!(
            "The service started but the pipe did not answer within {} seconds.",
            PIPE_WAIT.as_secs()
        );
        crate::log::detailed(
            Level::Error,
            "bootstrap.unresponsive",
            message.clone(),
            Some(format!("{:?}", DiagnosticCode::RequestTimeout)),
            Some(window.as_millis() as u64),
            Some("error"),
            serde_json::json!({"running": running, "waited_ms": window.as_millis() as u64}),
        );
        Startup::Unresponsive(DiagnosticError::new(
            DiagnosticCode::RequestTimeout,
            message,
        ))
    }
}

fn classify_service_state(text: &str) -> Option<ServiceState> {
    text.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("STATE") {
            return None;
        }
        fields.find_map(|field| match field {
            "STOPPED" => Some(ServiceState::Stopped),
            "RUNNING" => Some(ServiceState::Running),
            _ => None,
        })
    })
}

fn service_stopped_after_failure() -> bool {
    let Ok(output) = sc(&["query", SERVICE_NAME]) else {
        return false;
    };
    matches!(
        classify_service_state(&sc_text(&output)),
        Some(ServiceState::Stopped)
    )
}

fn classify_lifecycle_failure(
    error: DiagnosticError,
    fallback: fn(DiagnosticError) -> Startup,
) -> Startup {
    if service_stopped_after_failure() {
        Startup::Stopped(error)
    } else {
        fallback(error)
    }
}

fn service_running() -> bool {
    let Ok(output) = sc(&["query", SERVICE_NAME]) else {
        return false;
    };
    matches!(
        classify_service_state(&sc_text(&output)),
        Some(ServiceState::Running)
    )
}

fn restart_if_stale(progress: &mut impl FnMut(Stage)) -> Result<(), String> {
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

    if modified <= started + Duration::from_secs(1) {
        return Ok(());
    }

    progress(Stage::Starting);
    restart_service()
}

fn service_pid() -> Option<u32> {
    let output = sc(&["queryex", SERVICE_NAME]).ok()?;
    sc_text(&output).lines().find_map(|line| {
        line.trim()
            .strip_prefix("PID")
            .and_then(|rest| rest.trim_start_matches([' ', ':']).trim().parse().ok())
    })
}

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

    let ticks = ((creation.dwHighDateTime as u64) << 32) | creation.dwLowDateTime as u64;
    const EPOCH_DIFFERENCE: u64 = 11_644_473_600;
    let seconds = ticks / 10_000_000;
    if seconds < EPOCH_DIFFERENCE {
        return None;
    }
    Some(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(seconds - EPOCH_DIFFERENCE))
}

pub fn service_started_at() -> Option<std::time::SystemTime> {
    let pid = service_pid()?;
    process_started_at(pid)
}

fn pipe_answers(window: Duration) -> bool {
    let deadline = Instant::now() + window;
    loop {
        if matches!(crate::client::request_ping_probe(), Ok(Response::Pong)) {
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

    let executable = std::fs::canonicalize(r"\\?\GLOBALROOT\SystemRoot\System32\sc.exe")
        .map_err(|error| format!("The system service controller is unavailable: {error}"))?;
    Command::new(executable)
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

fn ensure_registered(exe: &Path) -> Result<(), String> {
    let args = registration_args(exe, &staged_service()?, can_manage_services())?;
    let want = format!("\"{}\"", exe.display());

    match registered_binary() {
        None => install_service(&args),
        Some(path) if same_binary(&path, &want) => Ok(()),
        Some(_) => repoint(&want),
    }
}

fn same_binary(stored: &str, want: &str) -> bool {
    stored
        .trim_matches('"')
        .eq_ignore_ascii_case(want.trim_matches('"'))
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

fn shipped_service() -> Result<PathBuf, String> {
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

fn staging_verifier_command() -> Result<Command, String> {
    use std::os::windows::process::CommandExt;

    let executable = std::fs::canonicalize(
        r"\\?\GLOBALROOT\SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe",
    )
    .map_err(|error| format!("The system staging verifier is unavailable: {error}"))?;
    let home = executable
        .parent()
        .ok_or("The system verifier has no folder.")?;
    let system_root = std::fs::canonicalize(r"\\?\GLOBALROOT\SystemRoot")
        .map_err(|error| format!("The system Windows folder is unavailable: {error}"))?;
    let mut command = Command::new(&executable);
    command
        .env_clear()
        .env("SystemRoot", &system_root)
        .env("WINDIR", &system_root)
        .env("PSModulePath", home.join("Modules"))
        .current_dir(home)
        .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
        .stdin(Stdio::null())
        .creation_flags(NO_WINDOW);
    Ok(command)
}

fn staged_service() -> Result<PathBuf, String> {
    let output = staging_verifier_command()?
        .arg(r#"
$ErrorActionPreference = 'Stop'
$PSModuleAutoLoadingPreference = 'None'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
try {
    Microsoft.PowerShell.Core\Import-Module -Name ([IO.Path]::Combine($PSHOME, 'Modules\Microsoft.PowerShell.Management\Microsoft.PowerShell.Management.psd1')) -ErrorAction Stop
    Microsoft.PowerShell.Core\Import-Module -Name ([IO.Path]::Combine($PSHOME, 'Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1')) -ErrorAction Stop
    $base = [Environment]::GetFolderPath('ProgramFiles')
    if ([string]::IsNullOrWhiteSpace($base) -or !(Microsoft.PowerShell.Management\Test-Path -LiteralPath $base -PathType Container)) {
        throw 'The system Program Files folder is unavailable.'
    }
    $target = [IO.Path]::Combine($base, 'WinBattery', 'winbattery-service.exe')
    $trusted = @('S-1-5-18', 'S-1-5-32-544', 'S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464')
    $write = [Security.AccessControl.FileSystemRights]'Write, Delete, DeleteSubdirectoriesAndFiles, ChangePermissions, TakeOwnership'
    $ancestorWrite = [Security.AccessControl.FileSystemRights]'Delete, DeleteSubdirectoriesAndFiles, ChangePermissions, TakeOwnership'
    $path = $target
    while ($path) {
        if (Microsoft.PowerShell.Management\Test-Path -LiteralPath $path) {
            $item = Microsoft.PowerShell.Management\Get-Item -LiteralPath $path -Force
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Reparse point refused: $path" }
            $acl = Microsoft.PowerShell.Security\Get-Acl -LiteralPath $path
            $raw = [Security.AccessControl.RawSecurityDescriptor]::new($acl.GetSecurityDescriptorBinaryForm(), 0)
            if ($null -eq $raw.DiscretionaryAcl) { throw "Unrestricted staging permissions refused: $path" }
            if ($acl.GetOwner([Security.Principal.SecurityIdentifier]).Value -notin $trusted) {
                throw "Untrusted staging owner: $path"
            }
            $mask = if ($path -eq $base -or $path.StartsWith($base + '\', [StringComparison]::OrdinalIgnoreCase)) { $write } else { $ancestorWrite }
            foreach ($rule in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
                if ($rule.AccessControlType -eq 'Allow' -and
                    !($rule.PropagationFlags -band [Security.AccessControl.PropagationFlags]::InheritOnly) -and
                    $rule.IdentityReference.Value -notin $trusted -and ($rule.FileSystemRights -band $mask)) {
                    throw "User-writable staging path refused: $path"
                }
            }
        }
        $path = [IO.Path]::GetDirectoryName($path)
    }
    [Console]::Write($target)
} catch { [Console]::Error.Write($_.Exception.Message); exit 1 }
"#)
        .output()
        .map_err(|error| format!("Checking the protected service path failed: {error}"))?;
    if !output.status.success() {
        return Err(format!("Service staging refused: {}", sc_text(&output)));
    }
    let path = String::from_utf8(output.stdout)
        .map_err(|error| format!("Invalid protected service path: {error}"))?;
    if path.is_empty() {
        return Err("The protected service path is unavailable.".to_string());
    }
    Ok(PathBuf::from(path))
}

fn stage(target: &Path, source: &Path) -> Result<bool, String> {
    let same = match (std::fs::read(target), std::fs::read(source)) {
        (Ok(staged), Ok(shipped)) => staged == shipped,
        _ => false,
    };
    if same {
        return Ok(false);
    }
    let dir = target
        .parent()
        .ok_or_else(|| format!("{} has no folder.", target.display()))?;
    std::fs::create_dir_all(dir).map_err(|error| {
        format!(
            "{} could not be created ({error}); the service must run from a folder only administrators can write.",
            dir.display()
        )
    })?;

    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "winbattery-service.exe".to_string());
    let temp = dir.join(format!(".{name}.new"));
    let _ = std::fs::remove_file(&temp);
    std::fs::copy(source, &temp).map_err(|error| {
        format!(
            "{} could not be placed in {} ({error}); the service must run from a folder only administrators can write.",
            source.display(),
            dir.display()
        )
    })?;

    let copied = std::fs::read(&temp)
        .map_err(|error| format!("{} could not be read back ({error})", temp.display()))?;
    let shipped = std::fs::metadata(source)
        .map(|meta| meta.len())
        .unwrap_or(0);
    if copied.len() as u64 != shipped {
        let _ = std::fs::remove_file(&temp);
        return Err(format!(
            "{} is not the size of the shipped image after copying.",
            temp.display()
        ));
    }

    if target.exists() {
        let stale = stale_name(dir, &name);
        std::fs::rename(target, &stale).map_err(|error| {
            format!(
                "the running service image {} could not be set aside ({error}).",
                target.display()
            )
        })?;
    }
    std::fs::rename(&temp, target).map_err(|error| {
        format!(
            "{} could not be moved into place ({error}).",
            target.display()
        )
    })?;
    sweep_stale(dir, &name);
    Ok(true)
}

fn stale_name(dir: &Path, name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|done| done.as_millis())
        .unwrap_or(0);
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    dir.join(format!("{stem}.stale-{stamp}.exe"))
}

fn sweep_stale(dir: &Path, name: &str) {
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file = entry.file_name().to_string_lossy().to_string();
        if file.starts_with(&format!("{stem}.stale-")) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn ensure_registered_for_this_launch() -> Result<(), String> {
    if can_manage_services() {
        return Ok(());
    }
    Err("Installing the service requires the elevated app and protected staging.".to_string())
}

fn refresh_image(progress: &mut impl FnMut(Stage)) -> Result<(), String> {
    if !can_manage_services() {
        crate::log::debug(
            "bootstrap.image_skipped",
            "not able to manage services; keeping the existing registration",
        );
        return Ok(());
    }
    progress(Stage::Preparing);
    let source = shipped_service()?;
    let staged = staged_service()?;
    let changed = stage(&staged, &source)?;
    crate::log::detailed(
        Level::Info,
        "bootstrap.image_staged",
        "service image staged into protected location",
        None,
        None,
        Some(if changed { "updated" } else { "unchanged" }),
        serde_json::json!({"changed": changed}),
    );
    ensure_registered(&staged)?;
    progress(Stage::Waiting);
    if changed && service_running() {
        progress(Stage::Starting);
        crate::log::info(
            "bootstrap.image_restart",
            "staged service image changed; restarting the service",
        );
        restart_service()?;
    }
    Ok(())
}

fn install_service(args: &[String]) -> Result<(), String> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = sc(&args)?;

    if output.status.success() {
        Ok(())
    } else {
        Err(format!(
            "Installing the service failed: {}",
            sc_text(&output)
        ))
    }
}

fn registration_args(exe: &Path, staged: &Path, can_manage: bool) -> Result<Vec<String>, String> {
    if !can_manage {
        return Err("Installing the service requires the elevated app.".to_string());
    }
    let exe = exe
        .to_str()
        .ok_or("The service path is not valid Unicode.")?;
    let staged = staged
        .to_str()
        .ok_or("The protected service path is not valid Unicode.")?;
    if !exe.eq_ignore_ascii_case(staged) || exe.contains(['"', '\0', '\r', '\n']) {
        return Err("Refusing service registration outside protected staging.".to_string());
    }
    Ok([
        "create",
        SERVICE_NAME,
        "type=",
        "own",
        "start=",
        "auto",
        "error=",
        "normal",
        "binPath=",
        &format!("\"{exe}\""),
        "obj=",
        "LocalSystem",
        "DisplayName=",
        SERVICE_NAME,
    ]
    .into_iter()
    .map(str::to_string)
    .collect())
}

fn restart_service() -> Result<(), String> {
    let _ = sc(&["stop", SERVICE_NAME]);
    if let Err(message) = wait_for_service_stop(
        || {
            sc(&["query", SERVICE_NAME])
                .ok()
                .filter(|output| output.status.success())
                .and_then(|output| classify_service_state(&sc_text(&output)))
        },
        Duration::from_secs(15),
    ) {
        crate::log::warn("bootstrap.restart_stop_timeout", message.clone());
        return Err(message);
    }
    if let Err(error) = start_service() {
        crate::log::error(
            "bootstrap.restart_start_failed",
            format!("the updated service did not start: {error}"),
        );
        return Err(format!("The updated service did not start: {error}"));
    }
    if !pipe_answers(PIPE_WAIT) {
        let message = "The updated service started but did not answer.".to_string();
        crate::log::error("bootstrap.restart_unresponsive", message.clone());
        return Err(message);
    }
    Ok(())
}

fn wait_for_service_stop(
    mut query: impl FnMut() -> Option<ServiceState>,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    while query() != Some(ServiceState::Stopped) {
        if Instant::now() >= deadline {
            return Err("The service did not stop for this update.".to_string());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    Ok(())
}

fn start_service() -> Result<(), String> {
    let output = sc(&["start", SERVICE_NAME])?;
    let text = sc_text(&output);

    if output.status.success() || text.contains("1056") {
        Ok(())
    } else {
        Err(format!("Starting the service failed: {text}"))
    }
}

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

    let accepted = started.0 as usize > 32;
    crate::log::detailed(
        if accepted { Level::Info } else { Level::Warn },
        "bootstrap.elevation_prompt",
        if accepted {
            "elevated copy launched"
        } else {
            "elevated relaunch was not started"
        },
        None,
        None,
        Some(if accepted { "accepted" } else { "not_started" }),
        serde_json::json!({"shell_execute_result": started.0 as isize}),
    );
    accepted
}

pub fn elevated() -> bool {
    std::env::var_os("BG_SKIP_ELEVATION").is_some() || can_manage_services()
}

pub fn ensure_elevated() -> bool {
    if elevated() {
        return true;
    }
    let _ = relaunch_elevated();
    false
}
#[cfg(test)]
#[path = "tests/bootstrap.rs"]
mod tests;
