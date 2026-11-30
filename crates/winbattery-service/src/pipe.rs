//! Named-pipe transport for the service.
//!
//! One request per connection: a 4-byte little-endian length followed by a
//! JSON `Request`. The reply is framed the same way.
//!
//! The pipe is the service's only trust boundary. It runs as LocalSystem, so
//! the access control here decides who may drive firmware. The DACL grants
//! full control to SYSTEM and to the one interactive user who owns the
//! session, and nothing to anyone else.

use std::ffi::c_void;
use std::io;
use std::os::windows::io::RawHandle;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::{Semaphore, oneshot};
use winbattery_core::ipc::{PIPE_NAME, Request, Response};
use windows::Win32::Foundation::{HLOCAL, INVALID_HANDLE_VALUE, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    LookupAccountNameW, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, SID_NAME_USE,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::{
    WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW, WTSUserName,
};
use windows::core::PCWSTR;

use crate::service::Command;

const MAX_FRAME: usize = 1024 * 1024;
/// Upper bound on simultaneous connections; a client that stalls still costs
/// a slot, but not an unbounded number of them.
const MAX_CONNECTIONS: usize = 8;
/// A client that connects and then sends nothing is dropped after this long.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn serve(commands: mpsc::Sender<Command>) -> io::Result<()> {
    let acl = create_pipe_acl();

    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut server = create_pipe(&acl)?;
    loop {
        server.connect().await?;
        let connected = server;
        server = create_pipe(&acl)?;

        let permit = match slots.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                // At capacity: refuse this client instead of spawning more work.
                drop(connected);
                continue;
            }
        };

        let commands = commands.clone();
        tokio::spawn(async move {
            let _permit = permit;
            if let Err(error) = handle_connection(connected, commands).await {
                crate::log::line(format!("pipe connection failed: {error}"));
            }
        });
    }
}

/// Build the SDDL for the pipe: SYSTEM plus the active console session user.
///
/// A failure to resolve the user falls back to SYSTEM and Administrators only,
/// which fails closed: the app reports "service offline" instead of opening the
/// firmware controls to every account on the machine.
pub(crate) fn create_pipe_acl() -> String {
    owner_sddl().unwrap_or_else(|error| {
        crate::log::line(format!(
            "pipe ACL could not include the session user: {error}"
        ));
        "D:(A;;GA;;;SY)(A;;GA;;;BA)".to_string()
    })
}

fn owner_sddl() -> Result<String, String> {
    let user = console_user()?;
    let sid = account_sid(&user)?;
    Ok(format!("D:(A;;GA;;;SY)(A;;GRGW;;;{sid})"))
}

fn console_user() -> Result<String, String> {
    unsafe {
        let session = WTSGetActiveConsoleSessionId();
        let mut buffer = windows::core::PWSTR::null();
        let mut bytes = 0u32;
        WTSQuerySessionInformationW(None, session, WTSUserName, &mut buffer, &mut bytes)
            .map_err(|error| format!("WTSQuerySessionInformation: {error}"))?;
        let name = buffer
            .to_string()
            .map_err(|error| format!("session user: {error}"))?;
        let _ = LocalFree(Some(HLOCAL(buffer.0 as *mut c_void)));
        if name.trim().is_empty() {
            return Err("active console session has no user".to_string());
        }
        Ok(name)
    }
}

fn account_sid(account: &str) -> Result<String, String> {
    // SECURITY_MAX_SID_SIZE and the usual machine-name length.
    let mut sid = [0u8; 68];
    let mut sid_size = sid.len() as u32;
    let mut domain = [0u16; 256];
    let mut domain_size = domain.len() as u32;
    let mut kind = SID_NAME_USE::default();

    let account_wide: Vec<u16> = account.encode_utf16().chain(std::iter::once(0)).collect();

    unsafe {
        LookupAccountNameW(
            PCWSTR::null(),
            PCWSTR(account_wide.as_ptr()),
            Some(windows::Win32::Security::PSID(
                sid.as_mut_ptr() as *mut c_void
            )),
            &mut sid_size,
            Some(windows::core::PWSTR(domain.as_mut_ptr())),
            &mut domain_size,
            &mut kind,
        )
        .map_err(|error| format!("LookupAccountName({account}): {error}"))?;

        let mut string_sid = windows::core::PWSTR::null();
        ConvertSidToStringSidW(
            windows::Win32::Security::PSID(sid.as_mut_ptr() as *mut c_void),
            &mut string_sid,
        )
        .map_err(|error| format!("ConvertSidToStringSid: {error}"))?;
        let text = string_sid
            .to_string()
            .map_err(|error| format!("sid text: {error}"))?;
        let _ = LocalFree(Some(HLOCAL(string_sid.0 as *mut c_void)));
        Ok(text)
    }
}

pub(crate) fn create_pipe(sddl: &str) -> io::Result<NamedPipeServer> {
    let mut descriptor = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
    let sddl_wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl_wide.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .map_err(|error| io::Error::other(error.to_string()))?;
    }

    let attributes = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: false.into(),
    };
    let name_wide: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();

    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name_wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_CONNECTIONS as u32,
            64 * 1024,
            64 * 1024,
            0,
            Some(&attributes),
        )
    };
    let last_error = io::Error::last_os_error();

    unsafe {
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
    }

    if handle == INVALID_HANDLE_VALUE || handle.0.is_null() {
        return Err(last_error);
    }

    unsafe {
        NamedPipeServer::from_raw_handle(handle.0 as RawHandle)
            .map_err(|error| io::Error::other(error.to_string()))
    }
}

async fn handle_connection(
    mut pipe: NamedPipeServer,
    commands: mpsc::Sender<Command>,
) -> io::Result<()> {
    let mut length = [0u8; 4];
    tokio::time::timeout(READ_TIMEOUT, pipe.read_exact(&mut length))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request header timed out"))??;

    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid request frame",
        ));
    }

    let mut body = vec![0u8; length];
    tokio::time::timeout(READ_TIMEOUT, pipe.read_exact(&mut body))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request body timed out"))??;

    let request: Request = serde_json::from_slice(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let response = dispatch(request, &commands).await;
    let bytes = serde_json::to_vec(&response)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

    let write = async {
        pipe.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
        pipe.write_all(&bytes).await?;
        pipe.flush().await
    };
    tokio::time::timeout(WRITE_TIMEOUT, write)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "reply write timed out"))??;
    Ok(())
}

async fn dispatch(request: Request, commands: &mpsc::Sender<Command>) -> Response {
    let (reply, response) = oneshot::channel();
    let command = match request {
        Request::Ping => return Response::Pong,
        Request::GetStatus => Command::Status(reply),
        Request::GetDiagnostics => Command::Diagnostics(reply),
        Request::SetBand { stop } => Command::SetBand { stop, reply },
        Request::SetPolicy { policy } => Command::SetPolicy { policy, reply },
        Request::ResolveConflict { resolution } => Command::Resolve { resolution, reply },
        Request::RestoreAuto => Command::RestoreAuto { reply },
        Request::ExportDiagnostics => Command::Export { reply },
    };

    if let Err(error) = commands.send(command) {
        return Response::Error {
            message: format!("service worker is unavailable: {error}"),
        };
    }

    match response.await {
        Ok(response) => response,
        Err(error) => Response::Error {
            message: format!("service worker dropped the request: {error}"),
        },
    }
}
