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
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::{Semaphore, oneshot};
use winbattery_core::devlog::Level;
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
const MAX_PIPE_INSTANCES: usize = MAX_CONNECTIONS + 1;
const WORKER_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
/// A client that connects and then sends nothing is dropped after this long.
const READ_TIMEOUT: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

pub async fn serve(
    prepared: (NamedPipeServer, String),
    commands: mpsc::SyncSender<Command>,
) -> io::Result<()> {
    let (mut server, acl) = prepared;
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        server.connect().await?;
        let connected = server;
        crate::log::debug("ipc.connection_accepted", "pipe connection accepted");

        let permit = match slots.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                crate::log::warn(
                    "ipc.capacity_refused",
                    "pipe connection capacity reached; connection refused",
                );
                // At capacity: refuse this client instead of spawning more work.
                drop(connected);
                server = create_pipe(&acl)?;
                continue;
            }
        };
        server = create_pipe(&acl)?;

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

pub(crate) fn bind() -> io::Result<(NamedPipeServer, String)> {
    let acl = create_pipe_acl();
    bind_named(PIPE_NAME, &acl)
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
        let _allocation = WtsAllocation(buffer);
        let name = buffer
            .to_string()
            .map_err(|error| format!("session user: {error}"))?;
        if name.trim().is_empty() {
            return Err("active console session has no user".to_string());
        }
        Ok(name)
    }
}

struct WtsAllocation(windows::core::PWSTR);

impl Drop for WtsAllocation {
    fn drop(&mut self) {
        unsafe { windows::Win32::System::RemoteDesktop::WTSFreeMemory(self.0.0 as *mut c_void) }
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
        .map_err(|error| format!("LookupAccountName: {error}"))?;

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
    create_pipe_named(sddl, PIPE_NAME)
}

fn bind_named(pipe_name: &str, acl: &str) -> io::Result<(NamedPipeServer, String)> {
    let server = create_pipe_named(acl, pipe_name)?;
    Ok((server, acl.to_string()))
}

fn create_pipe_named(sddl: &str, pipe_name: &str) -> io::Result<NamedPipeServer> {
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
    let name_wide: Vec<u16> = pipe_name.encode_utf16().chain(std::iter::once(0)).collect();

    let handle = unsafe {
        CreateNamedPipeW(
            PCWSTR(name_wide.as_ptr()),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MAX_PIPE_INSTANCES as u32,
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
    pipe: NamedPipeServer,
    commands: mpsc::SyncSender<Command>,
) -> io::Result<()> {
    handle_connection_with_read_timeout(pipe, commands, READ_TIMEOUT).await
}

async fn handle_connection_with_read_timeout(
    mut pipe: NamedPipeServer,
    commands: mpsc::SyncSender<Command>,
    read_timeout: Duration,
) -> io::Result<()> {
    let started = Instant::now();
    let mut length = [0u8; 4];
    tokio::time::timeout(read_timeout, pipe.read_exact(&mut length))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request header timed out"))??;

    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid request frame",
        ));
    }

    let mut body = zeroize::Zeroizing::new(vec![0u8; length]);
    tokio::time::timeout(read_timeout, pipe.read_exact(&mut body))
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request body timed out"))??;

    let request: Request = serde_json::from_slice(&body)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid request JSON"))?;
    drop(body);
    let (request_name, request_fields) = request_summary(&request);
    crate::log::detailed(
        Level::Debug,
        "ipc.request_received",
        "pipe request received",
        None,
        None,
        None,
        request_fields.clone(),
    );
    let response = dispatch(request, &commands).await;
    let (kind, response_code) = response_kind(&response);
    let bytes = serde_json::to_vec(&response)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut handled_fields = request_fields;
    if let Some(object) = handled_fields.as_object_mut() {
        object.insert("response".into(), serde_json::json!(kind));
    }
    crate::log::detailed(
        Level::Info,
        "ipc.request_handled",
        "pipe request handled",
        response_code,
        Some(started.elapsed().as_millis() as u64),
        Some(kind),
        handled_fields,
    );

    let write = async {
        pipe.write_all(&(bytes.len() as u32).to_le_bytes()).await?;
        pipe.write_all(&bytes).await?;
        pipe.flush().await
    };
    tokio::time::timeout(WRITE_TIMEOUT, write)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "reply write timed out"))??;
    crate::log::detailed(
        Level::Info,
        "ipc.reply_sent",
        "pipe reply sent",
        None,
        Some(started.elapsed().as_millis() as u64),
        Some("ok"),
        serde_json::json!({"request": request_name, "response": kind, "bytes": bytes.len()}),
    );
    Ok(())
}

fn request_summary(request: &Request) -> (&'static str, serde_json::Value) {
    let mut fields = serde_json::Map::new();
    let name = match request {
        Request::Ping => "ping",
        Request::GetStatus => "get_status",
        Request::GetDiagnostics => "get_diagnostics",
        Request::SetTelemetryCollection { enabled } => {
            fields.insert("enabled".into(), serde_json::json!(enabled));
            "set_telemetry_collection"
        }
        Request::SetBand { stop } => {
            fields.insert("stop".into(), serde_json::json!(stop));
            "set_band"
        }
        Request::SetPolicy { policy } => {
            fields.insert("policy".into(), serde_json::json!(format!("{policy:?}")));
            "set_policy"
        }
        Request::ResolveConflict { resolution } => {
            fields.insert(
                "resolution".into(),
                serde_json::json!(format!("{resolution:?}")),
            );
            "resolve_conflict"
        }
        Request::RestoreAuto => "restore_auto",
        Request::ApplyOnce => "apply_once",
        Request::AuthenticateBios { .. } => "authenticate_bios",
        Request::SetBiosSetting { id, .. } => {
            fields.insert("setting_id".into(), serde_json::json!(id));
            "set_bios_setting"
        }
        Request::ExportDiagnostics => "export_diagnostics",
    };
    fields.insert("request".into(), serde_json::json!(name));
    (name, serde_json::Value::Object(fields))
}

fn response_kind(response: &Response) -> (&'static str, Option<String>) {
    match response {
        Response::Pong => ("pong", None),
        Response::Status(_) => ("status", None),
        Response::Diagnostics(_) => ("diagnostics", None),
        Response::TelemetryCollection { error, .. } => (
            "telemetry_collection",
            error.as_ref().map(|_| "DiagTrack".into()),
        ),
        Response::Ok => ("ok", None),
        Response::Mutation(outcome) => ("mutation", outcome.code.map(|code| format!("{code:?}"))),
        Response::Exported { .. } => ("exported", None),
        Response::Error { code, .. } => ("error", code.map(|code| format!("{code:?}"))),
    }
}

async fn dispatch(request: Request, commands: &mpsc::SyncSender<Command>) -> Response {
    let (reply, response) = oneshot::channel();
    let command = match request {
        Request::Ping => return Response::Pong,
        Request::SetTelemetryCollection { enabled } => return crate::diagtrack::set(enabled).await,
        Request::GetStatus => Command::Status(reply),
        Request::GetDiagnostics => Command::Diagnostics(reply),
        Request::SetBand { stop } => Command::SetBand { stop, reply },
        Request::SetPolicy { policy } => Command::SetPolicy { policy, reply },
        Request::ResolveConflict { resolution } => Command::Resolve { resolution, reply },
        Request::RestoreAuto => Command::RestoreAuto { reply },
        Request::ApplyOnce => Command::ApplyOnce { reply },
        Request::AuthenticateBios { password } => Command::AuthenticateBios { password, reply },
        Request::SetBiosSetting {
            id,
            expected_current,
            value,
        } => Command::SetBiosSetting {
            id,
            expected_current,
            value,
            reply,
        },
        Request::ExportDiagnostics => Command::Export { reply },
    };

    match commands.try_send(command) {
        Ok(()) => {}
        Err(mpsc::TrySendError::Full(_)) => {
            crate::log::warn(
                "ipc.worker_queue_full",
                "service worker queue is full; request refused",
            );
            return Response::Error {
                message: "service worker queue is full".to_string(),
                code: Some(winbattery_core::error_codes::DiagnosticCode::WorkerBusy),
            };
        }
        Err(mpsc::TrySendError::Disconnected(_)) => {
            crate::log::warn(
                "ipc.worker_unavailable",
                "service worker is unavailable; request refused",
            );
            return Response::Error {
                message: "service worker is unavailable".to_string(),
                code: Some(winbattery_core::error_codes::DiagnosticCode::WorkerUnavailable),
            };
        }
    }

    match tokio::time::timeout(WORKER_REPLY_TIMEOUT, response).await {
        Ok(Ok(mut response)) => {
            match &mut response {
                Response::Status(status) => {
                    status.telemetry_collection = Some(crate::diagtrack::read().await)
                }
                Response::Diagnostics(diagnostics) => {
                    diagnostics.status.telemetry_collection = Some(crate::diagtrack::read().await)
                }
                _ => {}
            }
            response
        }
        Err(_) => {
            crate::log::error("ipc.worker_timeout", "service worker response timed out");
            Response::Error {
                message: "service worker response timed out".to_string(),
                code: Some(winbattery_core::error_codes::DiagnosticCode::WorkerTimeout),
            }
        }
        Ok(Err(error)) => {
            crate::log::error(
                "ipc.worker_dropped",
                format!("service worker dropped the request: {error}"),
            );
            Response::Error {
                message: format!("service worker dropped the request: {error}"),
                code: Some(winbattery_core::error_codes::DiagnosticCode::WorkerDropped),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::io::AsyncWriteExt;
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

    static TEST_PIPE_ID: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn auth_log_only_records_operation() {
        let request = Request::AuthenticateBios {
            password: winbattery_core::ipc::BiosPassword::new("synthetic".into()),
        };
        assert_eq!(
            request_summary(&request),
            (
                "authenticate_bios",
                serde_json::json!({"request":"authenticate_bios"})
            )
        );
    }

    #[tokio::test]
    async fn status_enrichment_reads_diagtrack_without_a_worker_mutation() {
        let (commands, receive) = mpsc::sync_channel(1);
        let status: winbattery_core::ipc::StatusSnapshot = serde_json::from_value(serde_json::json!({
            "protocol_version": winbattery_core::ipc::PROTOCOL_VERSION, "service_version": "test", "provider": null,
            "state": null, "band_stop": 80, "band_resume": 75, "policy": "always",
            "effective": "monitor", "conflict": {"state": "clear"}, "bios_features": [],
            "last_error": null, "updated_at_ms": 0
        })).unwrap();
        assert!(status.telemetry_collection.is_none());
        let worker = std::thread::spawn(move || {
            let Command::Status(reply) = receive.recv().unwrap() else {
                panic!()
            };
            reply.send(Response::Status(Box::new(status))).unwrap();
            assert!(matches!(
                receive.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            ));
        });
        let Response::Status(status) = dispatch(Request::GetStatus, &commands).await else {
            panic!()
        };
        assert!(status.telemetry_collection.is_some());
        drop(commands);
        worker.join().unwrap();
    }

    fn test_pipe_name() -> String {
        let id = TEST_PIPE_ID.fetch_add(1, Ordering::Relaxed);
        format!(r"\\.\pipe\WinBattery-test-{}-{id}", std::process::id())
    }

    async fn connected_test_pipe() -> io::Result<(NamedPipeServer, NamedPipeClient)> {
        let pipe_name = test_pipe_name();
        let server = create_pipe_named("D:(A;;GA;;;WD)", &pipe_name)?;
        let client = ClientOptions::new().open(&pipe_name)?;
        server.connect().await?;
        Ok((server, client))
    }

    #[tokio::test]
    async fn listener_allows_eight_handlers_and_a_replacement_listener() -> io::Result<()> {
        let pipe_name = test_pipe_name();
        let sddl = "D:(A;;GA;;;WD)";
        let mut listener = create_pipe_named(sddl, &pipe_name)?;
        let mut clients = Vec::with_capacity(MAX_CONNECTIONS);
        let mut handlers = Vec::with_capacity(MAX_CONNECTIONS);

        for _ in 0..MAX_CONNECTIONS {
            let client = ClientOptions::new().open(&pipe_name)?;
            listener.connect().await?;
            let connected = listener;
            clients.push(client);
            listener = create_pipe_named(sddl, &pipe_name)?;
            handlers.push(connected);
        }

        assert_eq!(handlers.len(), MAX_CONNECTIONS);
        drop(listener);
        drop(handlers);
        drop(clients);
        Ok(())
    }

    #[tokio::test]
    async fn bind_rejects_a_private_pipe_when_all_instances_are_reserved() -> io::Result<()> {
        let pipe_name = test_pipe_name();
        let mut instances = Vec::with_capacity(MAX_PIPE_INSTANCES);
        for _ in 0..MAX_PIPE_INSTANCES {
            instances.push(create_pipe_named("D:(A;;GA;;;WD)", &pipe_name)?);
        }

        assert!(bind_named(&pipe_name, "D:(A;;GA;;;WD)").is_err());
        drop(instances);
        Ok(())
    }

    #[tokio::test]
    async fn invalid_frames_are_rejected_before_worker_dispatch() -> io::Result<()> {
        let cases = [
            (0u32.to_le_bytes().to_vec(), io::ErrorKind::InvalidData),
            (
                (MAX_FRAME as u32 + 1).to_le_bytes().to_vec(),
                io::ErrorKind::InvalidData,
            ),
            {
                let mut frame = 1u32.to_le_bytes().to_vec();
                frame.push(b'{');
                (frame, io::ErrorKind::InvalidData)
            },
            {
                let mut frame = 3u32.to_le_bytes().to_vec();
                frame.extend_from_slice(b"{}");
                (frame, io::ErrorKind::UnexpectedEof)
            },
        ];

        for (frame, expected_kind) in cases {
            let (server, mut client) = connected_test_pipe().await?;
            let (commands, receiver) = mpsc::sync_channel(1);
            let probe = commands.clone();
            let task = tokio::spawn(handle_connection(server, commands));
            client.write_all(&frame).await?;
            drop(client);

            let error = task.await.unwrap().unwrap_err();
            assert_eq!(error.kind(), expected_kind);
            assert!(matches!(
                receiver.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            drop(probe);
        }
        Ok(())
    }

    #[tokio::test]
    async fn stalled_read_is_bounded_before_worker_dispatch() -> io::Result<()> {
        let (server, _client) = connected_test_pipe().await?;
        let (commands, receiver) = mpsc::sync_channel(1);
        let probe = commands.clone();
        let task = tokio::spawn(handle_connection_with_read_timeout(
            server,
            commands,
            Duration::from_millis(20),
        ));

        let error = tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .expect("stalled read exceeded test bound")
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        drop(probe);
        Ok(())
    }

    #[tokio::test]
    async fn apply_once_dispatches_to_the_worker() {
        let (commands, receiver) = mpsc::sync_channel(16);
        let request = tokio::spawn(async move { dispatch(Request::ApplyOnce, &commands).await });
        let command = tokio::task::spawn_blocking(move || receiver.recv().unwrap())
            .await
            .unwrap();
        match command {
            Command::ApplyOnce { reply } => {
                let _ = reply.send(Response::Ok);
            }
            _ => panic!("expected apply-once command"),
        }
        assert!(matches!(request.await.unwrap(), Response::Ok));
    }

    #[tokio::test]
    async fn bios_setting_dispatch_preserves_compare_and_set_values() {
        let (commands, receiver) = mpsc::sync_channel(16);
        let response = tokio::spawn(async move {
            dispatch(
                Request::SetBiosSetting {
                    id: "battery-care".into(),
                    expected_current: "Enable".into(),
                    value: "Disable".into(),
                },
                &commands,
            )
            .await
        });
        let command = tokio::task::spawn_blocking(move || receiver.recv().unwrap())
            .await
            .unwrap();
        match command {
            Command::SetBiosSetting {
                id,
                expected_current,
                value,
                reply,
            } => {
                assert_eq!(id, "battery-care");
                assert_eq!(expected_current, "Enable");
                assert_eq!(value, "Disable");
                let _ = reply.send(Response::Ok);
            }
            _ => panic!("expected BIOS setting command"),
        }
        assert!(matches!(response.await.unwrap(), Response::Ok));
    }

    #[tokio::test]
    async fn dispatch_reports_full_and_disconnected_worker_queue() {
        let (commands, _receiver) = mpsc::sync_channel(1);
        commands.send(Command::Shutdown).unwrap();
        assert!(matches!(
            dispatch(Request::ApplyOnce, &commands).await,
            Response::Error { message, .. } if message == "service worker queue is full"
        ));

        let (commands, receiver) = mpsc::sync_channel(1);
        drop(receiver);
        assert!(matches!(
            dispatch(Request::ApplyOnce, &commands).await,
            Response::Error { message, .. } if message == "service worker is unavailable"
        ));
    }
}
