use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use winbattery_core::devlog::{Level, LogContext};
use winbattery_core::error_codes::{DiagnosticCode, DiagnosticError};
use winbattery_core::ipc::{PIPE_NAME, PROTOCOL_VERSION, Request, Response, StatusSnapshot};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    CreateWellKnownSid, EqualSid, GetTokenInformation, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
    WinLocalSystemSid,
};
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, OpenProcessToken, OpenThread,
    PROCESS_QUERY_LIMITED_INFORMATION, THREAD_TERMINATE,
};

fn pipe_path() -> String {
    std::env::var("BG_PIPE").unwrap_or_else(|_| PIPE_NAME.to_string())
}

fn trusts_any_server() -> bool {
    private_capture()
}

pub(crate) fn private_capture() -> bool {
    std::env::var_os("BG_TRUST_PIPE").is_some()
        && std::env::var_os("BG_INSTANCE").is_some()
        && std::env::var_os("BG_SKIP_ELEVATION").is_some()
        && std::env::var("BG_PIPE")
            .map(|path| path.starts_with(r"\\.\pipe\") && !path.eq_ignore_ascii_case(PIPE_NAME))
            .unwrap_or(false)
}

fn system_sid() -> Result<Vec<u8>, String> {
    let mut size = 0u32;

    let _ = unsafe { CreateWellKnownSid(WinLocalSystemSid, None, None, &mut size) };
    if size == 0 || size > 128 {
        return Err("the LocalSystem SID could not be read from Windows".to_string());
    }
    let mut buffer = vec![0u8; size as usize];
    unsafe {
        CreateWellKnownSid(
            WinLocalSystemSid,
            None,
            Some(PSID(buffer.as_mut_ptr() as *mut _)),
            &mut size,
        )
    }
    .map_err(|error| format!("the LocalSystem SID could not be built ({error})"))?;
    Ok(buffer)
}

fn token_is_local_system(token: HANDLE) -> Result<bool, String> {
    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    if needed == 0 || needed > 64 * 1024 {
        return Err("the token's user could not be measured".to_string());
    }
    let mut buffer = vec![0u8; needed as usize];
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(buffer.as_mut_ptr() as *mut _),
            needed,
            &mut needed,
        )
    }
    .map_err(|error| format!("the token's user could not be read ({error})"))?;

    let user = unsafe { &*(buffer.as_ptr() as *const TOKEN_USER) };
    let system = system_sid()?;
    let equal = unsafe { EqualSid(user.User.Sid, PSID(system.as_ptr() as *mut _)) };
    Ok(equal.is_ok())
}

fn process_is_local_system(pid: u32) -> Result<bool, String> {
    let process =
        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.map_err(|error| {
            format!("the process answering on the pipe could not be opened ({error})")
        })?;
    let mut token = HANDLE::default();
    let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
    let _ = unsafe { CloseHandle(process) };
    opened.map_err(|error| {
        format!("the process answering on the pipe has no readable token ({error})")
    })?;
    let answer = token_is_local_system(token);
    let _ = unsafe { CloseHandle(token) };
    answer
}

fn server_is_the_service(pipe: &std::fs::File) -> Result<bool, String> {
    let mut pid = 0u32;
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle() as *mut _), &mut pid) }
        .map_err(|error| {
            format!("the process answering on the pipe could not be identified ({error})")
        })?;
    process_is_local_system(pid)
}

pub fn request(request: &Request) -> Result<Response, DiagnosticError> {
    request_inner(request, false)
}

pub(crate) fn request_ping_probe() -> Result<Response, DiagnosticError> {
    request_inner(&Request::Ping, true)
}

fn open_pipe() -> std::io::Result<std::fs::File> {
    const ERROR_PIPE_BUSY: i32 = 231;
    let open = || {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_path())
    };
    match open() {
        Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
            wait_for_pipe();
            open()
        }
        result => result,
    }
}

fn wait_for_pipe() {
    use windows::Win32::System::Pipes::WaitNamedPipeW;
    use windows::core::PCWSTR;

    let wide: Vec<u16> = pipe_path()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let _ = unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), 2_000) };
}

fn request_inner(request: &Request, probe: bool) -> Result<Response, DiagnosticError> {
    let started = Instant::now();
    static OP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let op = format!(
        "ipc-{}-{}",
        std::process::id(),
        OP_SEQ.fetch_add(1, Ordering::Relaxed) + 1
    );
    let name = request_name(request);
    let mutation = is_mutation(request);
    let base_fields = request_fields(request, name, mutation);
    let finish =
        |outcome: &str, code: Option<String>, message: String, extra: serde_json::Value| {
            let level = if outcome == "ok" {
                Level::Info
            } else if probe {
                Level::Debug
            } else {
                Level::Error
            };
            crate::log::detailed_with_op(
                level,
                "ipc.request",
                message,
                LogContext {
                    code,
                    op: Some(op.clone()),
                    dur_ms: Some(started.elapsed().as_millis() as u64),
                    outcome: Some(outcome.to_string()),
                    fields: merge_json(base_fields.clone(), extra),
                },
            );
        };

    let mut pipe = match open_pipe() {
        Ok(pipe) => pipe,
        Err(error) => {
            let diagnostic = DiagnosticError::new(
                DiagnosticCode::PipeUnavailable,
                format!("The service did not answer ({error})"),
            );
            finish(
                "error",
                Some(format!("{:?}", diagnostic.code)),
                diagnostic.message.clone(),
                serde_json::json!({
                    "stage": "pipe_open",
                    "os_error": error.raw_os_error(),
                    "os_kind": format!("{:?}", error.kind()),
                }),
            );
            return Err(diagnostic);
        }
    };

    let mut identity = "fixture_trusted_pipe";
    if !trusts_any_server() {
        match server_is_the_service(&pipe) {
            Ok(true) => {
                identity = "local_system";
            }
            Ok(false) => {
                let diagnostic = DiagnosticError::new(
                    DiagnosticCode::UntrustedServer,
                    "Another process is answering on the WinBattery pipe, so its numbers were not trusted.",
                );
                finish(
                    "error",
                    Some(format!("{:?}", diagnostic.code)),
                    diagnostic.message.clone(),
                    serde_json::json!({"stage": "identity", "identity": "refused"}),
                );
                return Err(diagnostic);
            }
            Err(error) => {
                let diagnostic =
                    DiagnosticError::new(DiagnosticCode::ServerIdentity, error.clone());
                finish(
                    "error",
                    Some(format!("{:?}", diagnostic.code)),
                    error,
                    serde_json::json!({"stage": "identity", "identity": "failed"}),
                );
                return Err(diagnostic);
            }
        }
    }

    let timeout = if mutation {
        Duration::from_secs(15)
    } else {
        Duration::from_secs(3)
    };
    let result = exchange_with_deadline(&mut pipe, request, timeout);
    match &result {
        Ok(response) if matches!(request, Request::AuthenticateBios { .. }) => finish(
            if matches!(response, Response::Ok) {
                "ok"
            } else {
                "error"
            },
            None,
            "BIOS authentication reply received".into(),
            serde_json::json!({"stage":"exchange", "identity":identity}),
        ),
        Ok(response) => finish(
            "ok",
            None,
            "request completed".to_string(),
            merge_json(
                serde_json::json!({"stage": "exchange", "identity": identity}),
                response_summary(response),
            ),
        ),
        Err(error) => finish(
            "error",
            Some(format!("{:?}", error.code)),
            if matches!(request, Request::AuthenticateBios { .. }) {
                "BIOS authentication exchange failed".into()
            } else {
                error.message.clone()
            },
            serde_json::json!({
                "stage": "exchange",
                "identity": identity,
                "outcome_unknown": mutation,
                "timed_out": error.code == DiagnosticCode::RequestTimeout,
            }),
        ),
    }
    result
}

pub(crate) fn request_name(request: &Request) -> &'static str {
    match request {
        Request::Ping => "ping",
        Request::GetStatus => "get_status",
        Request::GetDiagnostics => "get_diagnostics",
        Request::SetTelemetryCollection { .. } => "set_telemetry_collection",
        Request::SetBand { .. } => "set_band",
        Request::SetPolicy { .. } => "set_policy",
        Request::ResolveConflict { .. } => "resolve_conflict",
        Request::RestoreAuto => "restore_auto",
        Request::ApplyOnce => "apply_once",
        Request::AuthenticateBios { .. } => "authenticate_bios",
        Request::SetBiosSetting { .. } => "set_bios_setting",
        Request::ExportDiagnostics => "export_diagnostics",
    }
}

fn request_fields(request: &Request, name: &str, mutation: bool) -> serde_json::Value {
    let mut fields = serde_json::Map::new();
    fields.insert("request".into(), serde_json::json!(name));
    fields.insert("mutation".into(), serde_json::json!(mutation));
    fields.insert("pipe".into(), serde_json::json!(pipe_path()));
    match request {
        Request::SetBand { stop } => {
            fields.insert("stop".into(), serde_json::json!(stop));
        }
        Request::SetTelemetryCollection { enabled } => {
            fields.insert("enabled".into(), serde_json::json!(enabled));
        }
        Request::SetPolicy { policy } => {
            fields.insert("policy".into(), serde_json::json!(format!("{policy:?}")));
        }
        Request::ResolveConflict { resolution } => {
            fields.insert(
                "resolution".into(),
                serde_json::json!(format!("{resolution:?}")),
            );
        }
        Request::SetBiosSetting { id, .. } => {
            fields.insert("setting_id".into(), serde_json::json!(id));
        }
        _ => {}
    }
    serde_json::Value::Object(fields)
}

fn merge_json(base: serde_json::Value, extra: serde_json::Value) -> serde_json::Value {
    match (base, extra) {
        (serde_json::Value::Object(mut object), serde_json::Value::Object(extra)) => {
            object.extend(extra);
            serde_json::Value::Object(object)
        }
        (base, serde_json::Value::Null) => base,
        (_, extra) => extra,
    }
}

fn code_name(code: Option<DiagnosticCode>) -> serde_json::Value {
    serde_json::json!(code.map(|code| format!("{code:?}")))
}

fn status_summary(status: &StatusSnapshot) -> serde_json::Value {
    let now = winbattery_core::now_ms();
    let state = status.state.as_ref();
    serde_json::json!({
        "response": "status",
        "protocol_version": status.protocol_version,
        "service_version": status.service_version,
        "provider": status.provider,
        "percent": state.map(|state| state.percent),
        "percent_known": state.map(|state| state.percent_known),
        "ac_online": state.map(|state| state.ac_online),
        "charging_flag": state.map(|state| state.charging),
        "discharging_flag": state.map(|state| state.discharging),
        "windows_code": state.and_then(|state| state.windows_code),
        "charge_rate_mw": state.and_then(|state| state.charge_rate_mw),
        "remaining_mwh": state.and_then(|state| state.remaining_mwh),
        "full_charge_mwh": state.and_then(|state| state.full_charge_mwh),
        "remaining_seconds": state.and_then(|state| state.remaining_seconds),
        "flow": format!("{:?}", status.charging.flow),
        "updated_at_ms": status.updated_at_ms,
        "reading_age_ms": now.saturating_sub(status.updated_at_ms),
        "reading_current": status.reading_is_current(now),
        "rate_points": status.rate.points.len(),
        "effective": format!("{:?}", status.effective),
        "last_error_code": code_name(status.last_error_code),
        "provider_error_code": code_name(status.provider_error_code),
        "inventory_error_code": code_name(status.inventory_error_code),
    })
}

fn response_summary(response: &Response) -> serde_json::Value {
    match response {
        Response::Pong => serde_json::json!({"response": "pong"}),
        Response::TelemetryCollection { state, error } => {
            serde_json::json!({"response": "telemetry_collection", "state": state, "error": error})
        }
        Response::Status(status) => status_summary(status),
        Response::Diagnostics(diagnostics) => {
            let mut summary = status_summary(&diagnostics.status);
            if let serde_json::Value::Object(map) = &mut summary {
                map.insert("response".into(), serde_json::json!("diagnostics"));
                map.insert(
                    "inventory_present".into(),
                    serde_json::json!(diagnostics.inventory.is_some()),
                );
                map.insert(
                    "conflict_events".into(),
                    serde_json::json!(diagnostics.conflict_events.len()),
                );
                map.insert(
                    "provider_quirks".into(),
                    serde_json::json!(diagnostics.provider_quirks.len()),
                );
            }
            summary
        }
        Response::Ok => serde_json::json!({"response": "ok"}),
        Response::Mutation(outcome) => serde_json::json!({
            "response": "mutation",
            "completed": outcome.completed,
            "persistence": format!("{:?}", outcome.persistence),
            "firmware": format!("{:?}", outcome.firmware),
            "read_back": format!("{:?}", outcome.read_back),
            "code": code_name(outcome.code),
            "message": outcome.message,
        }),
        Response::Exported { .. } => serde_json::json!({"response": "exported"}),
        Response::Error { message, code } => serde_json::json!({
            "response": "error",
            "code": code_name(*code),
            "message": message,
        }),
    }
}

pub(crate) fn is_mutation(request: &Request) -> bool {
    matches!(
        request,
        Request::SetBand { .. }
            | Request::SetTelemetryCollection { .. }
            | Request::SetPolicy { .. }
            | Request::ResolveConflict { .. }
            | Request::RestoreAuto
            | Request::ApplyOnce
            | Request::AuthenticateBios { .. }
            | Request::SetBiosSetting { .. }
    )
}

pub(crate) fn require_protocol(version: u32) -> Result<(), DiagnosticError> {
    if version == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(DiagnosticError::new(
            DiagnosticCode::ProtocolMismatch,
            format!(
                "Unsupported service protocol {version}; this app requires {PROTOCOL_VERSION}. Controls are disabled. Update the service and restart WinBattery."
            ),
        ))
    }
}

struct Watchdog {
    done: mpsc::Sender<()>,
    expired: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Watchdog {
    fn new(timeout: Duration) -> Result<Self, DiagnosticError> {
        let thread = unsafe { OpenThread(THREAD_TERMINATE, false, GetCurrentThreadId()) }.map_err(
            |error| {
                DiagnosticError::new(
                    DiagnosticCode::RequestDeadline,
                    format!("Could not bound the service request ({error})"),
                )
            },
        )?;
        let thread = unsafe { OwnedHandle::from_raw_handle(thread.0) };
        let (done, receiver) = mpsc::channel();
        let expired = Arc::new(AtomicBool::new(false));
        let deadline = expired.clone();
        let worker = std::thread::Builder::new()
            .name("pipe-deadline".into())
            .spawn(move || {
                if receiver.recv_timeout(timeout) != Err(mpsc::RecvTimeoutError::Timeout) {
                    return;
                }
                deadline.store(true, Ordering::Release);
                loop {
                    let _ = unsafe { CancelSynchronousIo(HANDLE(thread.as_raw_handle())) };
                    if receiver.recv_timeout(Duration::from_millis(10))
                        != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        break;
                    }
                }
            })
            .map_err(|error| {
                DiagnosticError::new(
                    DiagnosticCode::RequestDeadline,
                    format!("Could not start the service deadline ({error})"),
                )
            })?;
        Ok(Self {
            done,
            expired,
            worker: Some(worker),
        })
    }

    fn check(&self) -> Result<(), DiagnosticError> {
        if self.expired.load(Ordering::Acquire) {
            Err(DiagnosticError::new(
                DiagnosticCode::RequestTimeout,
                "The service request timed out.",
            ))
        } else {
            Ok(())
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        let _ = self.done.send(());
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn exchange_with_deadline(
    pipe: &mut std::fs::File,
    request: &Request,
    timeout: Duration,
) -> Result<Response, DiagnosticError> {
    let watchdog = Watchdog::new(timeout)?;
    let result = exchange(pipe, request, &watchdog);
    let expired = watchdog.expired.load(Ordering::Acquire);
    drop(watchdog);
    if expired {
        return Err(DiagnosticError::new(
            DiagnosticCode::RequestTimeout,
            if is_mutation(request) {
                "Outcome unknown: the service request timed out. The change may have been applied. Wait for the status update before deciding what to do; do not retry automatically."
            } else {
                "The service did not answer before the request deadline."
            },
        ));
    }
    result.map_err(|error| {
        if is_mutation(request) {
            DiagnosticError::new(
                error.code,
                format!(
                    "Outcome unknown: {}. The change may have been applied. Wait for the status update before deciding what to do; do not retry automatically.",
                    error.message
                ),
            )
        } else {
            error
        }
    })
}

fn exchange(
    pipe: &mut std::fs::File,
    request: &Request,
    watchdog: &Watchdog,
) -> Result<Response, DiagnosticError> {
    let body = serde_json::to_vec(request)
        .map(zeroize::Zeroizing::new)
        .map_err(|error| DiagnosticError::new(DiagnosticCode::InvalidRequest, error.to_string()))?;
    if body.is_empty() || body.len() > 1024 * 1024 {
        return Err(DiagnosticError::new(
            DiagnosticCode::InvalidRequest,
            "invalid request size",
        ));
    }
    watchdog.check()?;
    pipe.write_all(&(body.len() as u32).to_le_bytes())
        .map_err(|error| DiagnosticError::new(DiagnosticCode::ConnectionLost, error.to_string()))?;
    watchdog.check()?;
    pipe.write_all(&body)
        .map_err(|error| DiagnosticError::new(DiagnosticCode::ConnectionLost, error.to_string()))?;
    drop(body);
    watchdog.check()?;
    pipe.flush()
        .map_err(|error| DiagnosticError::new(DiagnosticCode::ConnectionLost, error.to_string()))?;

    let mut length = [0u8; 4];
    watchdog.check()?;
    pipe.read_exact(&mut length)
        .map_err(|error| DiagnosticError::new(DiagnosticCode::ConnectionLost, error.to_string()))?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > 1024 * 1024 {
        return Err(DiagnosticError::new(
            DiagnosticCode::InvalidResponse,
            "invalid response from the service",
        ));
    }

    let mut response = vec![0u8; length];
    watchdog.check()?;
    pipe.read_exact(&mut response)
        .map_err(|error| DiagnosticError::new(DiagnosticCode::ConnectionLost, error.to_string()))?;
    serde_json::from_slice(&response)
        .map_err(|error| DiagnosticError::new(DiagnosticCode::InvalidResponse, error.to_string()))
}
#[cfg(test)]
#[path = "tests/client.rs"]
mod tests;
