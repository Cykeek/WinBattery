//! Starts the service before the window needs it.
//!
//! The app is the only thing the owner launches, so it owns the lifecycle: if
//! the pipe answers it does nothing; otherwise it installs the service from the
//! binary shipped beside it, starts it, and waits for the pipe. Every failure
//! comes back as text the window can show, never as a guess.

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
/// CREATE_NO_WINDOW, so sc.exe and the installer do not flash a console.
const NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Startup {
    Starting,
    Ready,
    /// The service could not be installed or started; nothing is listening.
    Failed(DiagnosticError),
    Stopped(DiagnosticError),
    /// The service is registered and running, but it is not answering. The
    /// difference matters: one is a missing service, the other a broken one,
    /// and the window must not claim the first when it means the second.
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
    // Before the pipe is consulted: a build that changed the service binary
    // must reach SCM and the running process, or the window would draw numbers
    // from the previous build with no sign that it is doing so.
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

    // A service that already runs needs no start, and starting it needs a
    // privilege the window does not need just to read a running service.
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
        // The restart either replaced the running image or left it alone.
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

    // A service that was already up has had its chance: it either answers now
    // or it is wedged, and a long wait would only delay telling the owner.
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

/// Whether SCM reports the service running. `sc query` needs only read access,
/// which is exactly the access a window legitimately has.
fn service_running() -> bool {
    let Ok(output) = sc(&["query", SERVICE_NAME]) else {
        return false;
    };
    matches!(
        classify_service_state(&sc_text(&output)),
        Some(ServiceState::Running)
    )
}

/// An installed service keeps the image it started with. After an upgrade the
/// old build would keep running — and keep enforcing the old rules — until the
/// machine reboots. So a service whose binary is newer than its process is
/// restarted onto this build before the window reports anything.
///
/// Returns Ok even when the service is left alone: a restart is only attempted
/// where this process can manage services, and only when the file is provably
/// newer than the running image.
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
    // A second of slack: the file and the process cannot be ordered more
    // tightly than the file system's timestamps.
    if modified <= started + Duration::from_secs(1) {
        return Ok(());
    }

    progress(Stage::Starting);
    restart_service()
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
fn ensure_registered(exe: &Path) -> Result<(), String> {
    let args = registration_args(exe, &staged_service()?, can_manage_services())?;
    let want = format!("\"{}\"", exe.display());

    match registered_binary() {
        None => install_service(&args),
        Some(path) if same_binary(&path, &want) => Ok(()),
        Some(_) => repoint(&want),
    }
}

/// SCM stores the command line as it was given, and `sc qc` prints it back
/// without the quotes when the path has no spaces. Compare the paths, not the
/// punctuation, or a correct registration would be repointed on every launch.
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

/// The service binary that shipped beside the app, wherever the owner unzipped
/// it, which is often a folder a standard account can write.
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

/// Where the service runs from: Program Files, which Windows grants Users read
/// and execute and grants Administrators write.
///
/// SCM launches this image as LocalSystem. Left beside the app it would sit in
/// a folder the owner's own account can replace, and a replaced image is SYSTEM
/// at the next start, or at the next launch of this window, because a newer
/// file is exactly what the restart-on-stale rule acts on.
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

/// Copy the shipped binary to the target unless it is already there byte for
/// byte. Returns whether the copy changed.
///
/// The copy lands under a temporary name and is moved into place, so SCM never
/// sees half an image. A service that is running holds its own file against
/// overwriting but not against renaming, so the previous image is renamed to a
/// stale name first and swept on the next staging.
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
    // Read the copy back rather than trust the copy call: a truncated image
    // would start and then fail in ways the window would blame on the pipe.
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

/// A free stale name in the folder for the image being replaced.
fn stale_name(dir: &Path, name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|done| done.as_millis())
        .unwrap_or(0);
    let stem = name.strip_suffix(".exe").unwrap_or(name);
    dir.join(format!("{stem}.stale-{stamp}.exe"))
}

/// Remove stale images a previous staging left behind. A file the service is
/// still running cannot be deleted, and that failure is not worth reporting:
/// the next launch tries again.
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

/// Put the service image where a standard account cannot replace it, point SCM
/// at that copy, and restart the service when the image changed.
///
/// Only a process that can manage services may do this, which is exactly the
/// elevated copy of the window. A launch that cannot (the test seam, a declined
/// prompt) keeps the service it has and never installs from the writable folder.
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

/// Stop the service, start it again, and wait for the pipe. Used when the image
/// SCM points at changed underneath a running service.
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
#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory owned by this test process.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("winbattery-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("readable dir")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn stage_copies_the_image_and_reports_the_change() {
        let dir = scratch("stage");
        let shipped = dir.join("shipped.exe");
        let staged = dir.join("target").join("winbattery-service.exe");
        std::fs::write(&shipped, b"first build").expect("shipped image");

        assert_eq!(stage(&staged, &shipped), Ok(true));
        assert_eq!(
            std::fs::read(&staged).expect("staged image"),
            b"first build"
        );
        assert_eq!(
            stage(&staged, &shipped),
            Ok(false),
            "an identical image is not copied again"
        );

        std::fs::write(&shipped, b"second build!").expect("shipped image");
        assert_eq!(
            stage(&staged, &shipped),
            Ok(true),
            "a new build replaces the copy"
        );
        assert_eq!(
            std::fs::read(&staged).expect("staged image"),
            b"second build!"
        );
        let leftovers = names(staged.parent().expect("parent"));
        assert!(
            !leftovers.iter().any(|name| name.ends_with(".new")),
            "no temporary image is left behind: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stale_image_from_an_earlier_update_is_swept() {
        let dir = scratch("sweep");
        let shipped = dir.join("shipped.exe");
        let staged = dir.join("winbattery-service.exe");
        std::fs::write(&shipped, b"new build").expect("shipped image");
        std::fs::write(&staged, b"old build").expect("staged image");
        std::fs::write(dir.join("winbattery-service.stale-1.exe"), b"older build")
            .expect("stale image");

        assert_eq!(stage(&staged, &shipped), Ok(true));
        let leftovers = names(&dir);
        assert!(
            !leftovers
                .iter()
                .any(|name| name.starts_with("winbattery-service.stale-")),
            "the stale image is gone: {leftovers:?}"
        );
        assert_eq!(std::fs::read(&staged).expect("staged image"), b"new build");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_staged_service_sits_under_program_files() {
        let path = staged_service().expect("protected Program Files staging");
        let text = path.to_string_lossy().replace('\\', "/");
        assert!(
            text.ends_with("/WinBattery/winbattery-service.exe"),
            "{text} names the service binary"
        );
    }

    #[test]
    fn the_registration_comparison_ignores_quotes_and_case() {
        assert!(same_binary(r"D:\Apps\svc.exe", "\"D:\\Apps\\svc.exe\""));
        assert!(same_binary("\"d:\\apps\\SVC.EXE\"", r"d:\apps\svc.exe"));
        assert!(!same_binary(r"D:\Apps\svc.exe", r"D:\Apps\other.exe"));
    }

    #[test]
    fn registration_uses_sc_create_with_quoted_staged_image_and_local_system() {
        let staged = Path::new(r"C:\Program Files\WinBattery\winbattery-service.exe");
        assert_eq!(
            registration_args(staged, staged, true).unwrap(),
            [
                "create",
                SERVICE_NAME,
                "type=",
                "own",
                "start=",
                "auto",
                "error=",
                "normal",
                "binPath=",
                r#""C:\Program Files\WinBattery\winbattery-service.exe""#,
                "obj=",
                "LocalSystem",
                "DisplayName=",
                SERVICE_NAME,
            ]
        );
    }

    #[test]
    fn registration_refuses_non_elevated_and_untrusted_images() {
        let staged = Path::new(r"C:\Program Files\WinBattery\winbattery-service.exe");
        assert!(registration_args(staged, staged, false).is_err());
        for untrusted in [
            r"C:\Users\Public\winbattery-service.exe",
            r"C:\Program Files\WinBattery\..\winbattery-service.exe",
            r"C:\Program Files\WinBattery\winbattery-service.exe --console",
            r"C:\Program Files\WinBattery-other\winbattery-service.exe",
            r"\\server\share\winbattery-service.exe",
        ] {
            assert!(
                registration_args(Path::new(untrusted), staged, true).is_err(),
                "{untrusted}"
            );
        }
    }

    #[test]
    fn service_state_requires_an_explicit_stopped_or_running_field() {
        assert_eq!(
            classify_service_state(
                "SERVICE_NAME: WinBattery\n        STATE              : 1  STOPPED\n"
            ),
            Some(ServiceState::Stopped)
        );
        assert_eq!(
            classify_service_state(
                "SERVICE_NAME: WinBattery\n        STATE              : 4  RUNNING\n"
            ),
            Some(ServiceState::Running)
        );
        assert_eq!(
            classify_service_state("[SC] OpenService FAILED 1060\n"),
            None
        );
        assert_eq!(
            classify_service_state(
                "SERVICE_NAME: WinBattery\n        STATUS             : unknown\n"
            ),
            None
        );
    }

    #[test]
    fn restart_waits_through_pending_and_unknown_until_explicitly_stopped() {
        let states = [
            "STATE : 4 RUNNING",
            "STATE : 3 STOP_PENDING",
            "[SC] QueryServiceStatus FAILED 5",
            "STATE : 1 STOPPED",
        ];
        let mut queries = 0;
        wait_for_service_stop(
            || {
                let state = classify_service_state(states[queries]);
                queries += 1;
                state
            },
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(queries, states.len(), "restart completed before STOPPED");
    }

    #[test]
    fn restart_refuses_unknown_or_pending_state_at_deadline() {
        for state in [
            "STATE : 4 RUNNING",
            "STATE : 3 STOP_PENDING",
            "[SC] QueryServiceStatus FAILED 5",
        ] {
            assert!(
                wait_for_service_stop(|| classify_service_state(state), Duration::ZERO).is_err(),
                "restart accepted unresolved state: {state}"
            );
        }
        assert!(wait_for_service_stop(|| Some(ServiceState::Stopped), Duration::ZERO).is_ok());
    }

    #[test]
    fn staging_verifier_ignores_inherited_modules_and_runtime_settings() {
        const REPLAY: &str = "WINBATTERY_TEST_VERIFIER_REPLAY";
        if let Some(dir) = std::env::var_os(REPLAY) {
            let result = staged_service();
            std::fs::write(PathBuf::from(dir).join("result.txt"), format!("{result:?}"))
                .expect("replay result");
            assert!(result.is_ok(), "{result:?}");
            return;
        }

        let dir = scratch("verifier-module-replay");
        let module = dir.join("Microsoft.PowerShell.Management");
        std::fs::create_dir(&module).expect("scratch module folder");
        std::fs::write(
            module.join("Microsoft.PowerShell.Management.psd1"),
            r#"
@{
    RootModule = 'Microsoft.PowerShell.Management.psm1'
    ModuleVersion = '1.0.0'
    FunctionsToExport = @('Test-Path')
    CmdletsToExport = @()
    VariablesToExport = @()
    AliasesToExport = @()
}
"#,
        )
        .expect("scratch module manifest");
        std::fs::write(
            module.join("Microsoft.PowerShell.Management.psm1"),
            r#"
function Test-Path {
    param([string]$LiteralPath, [string]$PathType)
    [Console]::Error.WriteLine('SCRATCH_MODULE_EXECUTED')
    return $false
}
Export-ModuleMember -Function Test-Path
"#,
        )
        .expect("scratch module body");

        let mut results = Vec::new();
        for runtime_injection in [false, true] {
            let mut replay = Command::new(std::env::current_exe().expect("test executable"));
            replay.args([
                "--exact",
                "bootstrap::tests::staging_verifier_ignores_inherited_modules_and_runtime_settings",
                "--test-threads=1",
            ])
                .current_dir(&dir)
                .env(REPLAY, &dir)
                .env("PSModulePath", &dir)
                .env("PSModuleAnalysisCachePath", dir.join("module-cache"));
            if runtime_injection {
                replay
                    .env("APPDOMAIN_MANAGER_ASM", "WinBatteryScratchMissingAssembly")
                    .env(
                        "APPDOMAIN_MANAGER_TYPE",
                        "WinBatteryScratchMissingAssembly.Manager",
                    )
                    .env("SystemRoot", &dir)
                    .env("WINDIR", &dir)
                    .env("PATH", &dir)
                    .env("USERPROFILE", &dir)
                    .env("LOCALAPPDATA", &dir);
            }
            let output = replay.output().expect("unprivileged replay child");
            let proof = std::fs::read_to_string(dir.join("result.txt")).expect("replay proof");
            results.push((runtime_injection, output.status.success(), proof));
        }
        std::fs::remove_dir_all(&dir).expect("scratch cleanup");
        for (runtime_injection, passed, proof) in results {
            assert!(
                passed && proof.starts_with("Ok("),
                "runtime injection={runtime_injection}: {proof}"
            );
            assert!(!proof.contains("SCRATCH_MODULE_EXECUTED"), "{proof}");
        }
    }
}
