use std::io;
use std::os::windows::io::AsRawHandle;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::ClientOptions;
use winbattery_core::ipc::{PIPE_NAME, PROTOCOL_VERSION, Request, Response};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, IsWellKnownSid, TOKEN_QUERY, TOKEN_USER, TokenUser, WinLocalSystemSid,
};
use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

const IO_TIMEOUT: Duration = Duration::from_secs(10);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(40);

pub async fn request(request: &Request) -> io::Result<Response> {
    if is_mutation(request) {
        let status = request_once(&Request::GetStatus).await?;
        require_protocol(status)?;
    }
    let response = request_once(request).await?;
    if is_mutation(request) {
        require_completed_mutation(&response, request)?;
    }
    Ok(response)
}

fn require_completed_mutation(response: &Response, request: &Request) -> io::Result<()> {
    if matches!(request, Request::AuthenticateBios { .. }) {
        return match response {
            Response::Ok => Ok(()),
            _ => Err(io::Error::other("BIOS authentication was not confirmed")),
        };
    }
    if let Request::SetTelemetryCollection { enabled } = request {
        return match response {
            Response::TelemetryCollection { state, error: None }
                if state.matches(*enabled, winbattery_core::now_ms()) =>
            {
                Ok(())
            }
            Response::TelemetryCollection { error, .. } => {
                Err(io::Error::other(error.as_deref().unwrap_or(
                    "DiagTrack change not confirmed by Windows read-back",
                )))
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "DiagTrack response missing confirmed state",
            )),
        };
    }
    match response {
        Response::Mutation(outcome) if outcome.completed => Ok(()),
        Response::Mutation(outcome) => Err(io::Error::other(format!(
            "mutation incomplete: {}",
            outcome.message
        ))),
        Response::Error { message, code } => Err(io::Error::other(format!(
            "{}: {message}",
            code.unwrap_or(winbattery_core::error_codes::DiagnosticCode::Internal)
        ))),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "mutation response missing completed outcome",
        )),
    }
}

fn require_protocol(response: Response) -> io::Result<()> {
    match response {
        Response::Status(status) => require_protocol_version(status.protocol_version),
        Response::Error { message, code } => Err(io::Error::other(format!(
            "{}: {message}",
            code.unwrap_or(winbattery_core::error_codes::DiagnosticCode::Internal)
        ))),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid status response",
        )),
    }
}

fn require_protocol_version(version: u32) -> io::Result<()> {
    if version == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported service protocol version {version}"),
        ))
    }
}

fn is_mutation(request: &Request) -> bool {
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

async fn request_once(request: &Request) -> io::Result<Response> {
    let mut pipe = ClientOptions::new().open(PIPE_NAME)?;
    verify_service(&pipe)?;
    let bytes = serde_json::to_vec(request)
        .map(zeroize::Zeroizing::new)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if bytes.is_empty() || bytes.len() > 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "request frame too large",
        ));
    }
    tokio::time::timeout(IO_TIMEOUT, async {
        pipe.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
        pipe.write_all(&bytes).await?;
        pipe.flush().await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request write timed out"))??;
    drop(bytes);

    let mut length = [0u8; 4];
    tokio::time::timeout(RESPONSE_TIMEOUT, pipe.read_exact(&mut length))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "response header timed out"))??;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid response frame",
        ));
    }
    let mut body = vec![0u8; length];
    tokio::time::timeout(IO_TIMEOUT, pipe.read_exact(&mut body))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "response body timed out"))??;
    serde_json::from_slice(&body).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn verify_service(pipe: &tokio::net::windows::named_pipe::NamedPipeClient) -> io::Result<()> {
    let mut pid = 0u32;
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle() as *mut _), &mut pid) }
        .map_err(|error| io::Error::other(format!("pipe server identity unavailable: {error}")))?;
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map_err(|error| io::Error::other(format!("pipe server process unavailable: {error}")))?;
    let mut token = HANDLE::default();
    let opened = unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) };
    unsafe {
        let _ = CloseHandle(process);
    }
    opened.map_err(|error| io::Error::other(format!("pipe server token unavailable: {error}")))?;

    let result = token_is_local_system(token);
    unsafe {
        let _ = CloseHandle(token);
    }
    if result? {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "pipe server is not LocalSystem",
        ))
    }
}

fn token_is_local_system(token: HANDLE) -> io::Result<bool> {
    let mut needed = 0u32;
    let _ = unsafe { GetTokenInformation(token, TokenUser, None, 0, &mut needed) };
    if needed < std::mem::size_of::<TOKEN_USER>() as u32 || needed > 64 * 1024 {
        return Err(io::Error::other("pipe server token size unavailable"));
    }
    let mut token_user = vec![0usize; (needed as usize).div_ceil(std::mem::size_of::<usize>())];
    unsafe {
        GetTokenInformation(
            token,
            TokenUser,
            Some(token_user.as_mut_ptr() as *mut _),
            needed,
            &mut needed,
        )
    }
    .map_err(|error| io::Error::other(format!("pipe server token unreadable: {error}")))?;
    let user = unsafe { &*(token_user.as_ptr() as *const TOKEN_USER) };
    Ok(unsafe { IsWellKnownSid(user.User.Sid, WinLocalSystemSid) }.as_bool())
}

#[cfg(test)]
#[path = "tests/client.rs"]
mod tests;
