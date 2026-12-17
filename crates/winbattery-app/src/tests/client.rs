use std::os::windows::io::{AsRawHandle, FromRawHandle};

use windows::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
use windows::Win32::System::Pipes::{
    CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::core::HSTRING;

use super::*;

fn own_pipe() -> (HANDLE, std::fs::File) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = format!(
        r"\\.\pipe\winbattery-identity-{}-{stamp}",
        std::process::id()
    );
    let wide = HSTRING::from(name.as_str());
    let server = unsafe {
        CreateNamedPipeW(
            &wide,
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            None,
        )
    };
    assert_ne!(server, INVALID_HANDLE_VALUE, "pipe instance created");
    let client = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&name)
        .expect("client handle");
    (server, client)
}

#[test]
fn our_own_process_is_not_the_service() {
    assert_eq!(process_is_local_system(std::process::id()), Ok(false));
}

#[test]
fn a_client_handle_reads_the_pid_of_the_process_that_serves_it() {
    let (server, client) = own_pipe();
    let mut pid = 0u32;
    let read =
        unsafe { GetNamedPipeServerProcessId(HANDLE(client.as_raw_handle() as *mut _), &mut pid) };
    assert!(
        read.is_ok(),
        "the server pid is readable from a client handle"
    );
    assert_eq!(pid, std::process::id());
    assert_eq!(server_is_the_service(&client), Ok(false));
    unsafe {
        let _ = CloseHandle(server);
    }
}

#[test]
fn the_well_known_system_sid_is_s_1_5_18() {
    let expected = [1u8, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0];
    assert_eq!(system_sid().expect("the LocalSystem SID"), expected);
}

#[test]
fn stalled_private_pipe_times_out_without_retrying_mutation() {
    let (server, mut client) = own_pipe();
    let _server = unsafe { std::fs::File::from_raw_handle(server.0) };
    let started = std::time::Instant::now();
    let error = exchange_with_deadline(
        &mut client,
        &Request::SetBiosSetting {
            id: "private-test".into(),
            expected_current: "A".into(),
            value: "B".into(),
        },
        std::time::Duration::from_millis(30),
    )
    .expect_err("stalled private pipe must time out");
    assert_eq!(error.code, DiagnosticCode::RequestTimeout);
    assert!(error.message.contains("Outcome unknown"), "{error}");
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn expired_watchdog_reports_request_timeout() {
    let (done, receiver) = mpsc::channel();
    let watchdog = Watchdog {
        done,
        expired: Arc::new(AtomicBool::new(true)),
        worker: None,
    };
    let error = watchdog
        .check()
        .expect_err("an expired watchdog must reject the request");
    assert_eq!(error.code, DiagnosticCode::RequestTimeout);
    drop(receiver);
}

#[test]
fn completed_private_pipe_drops_watchdog_without_waiting_for_deadline() {
    let (server, mut client) = own_pipe();
    let mut server = unsafe { std::fs::File::from_raw_handle(server.0) };
    let body = br#"{"type":"pong"}"#;
    server
        .write_all(&(body.len() as u32).to_le_bytes())
        .unwrap();
    server.write_all(body).unwrap();
    let started = std::time::Instant::now();
    assert!(matches!(
        exchange_with_deadline(
            &mut client,
            &Request::Ping,
            std::time::Duration::from_secs(10)
        ),
        Ok(Response::Pong)
    ));
    assert!(started.elapsed() < std::time::Duration::from_secs(2));
}

#[test]
fn authentication_request_log_excludes_input() {
    let request = Request::AuthenticateBios {
        password: winbattery_core::ipc::BiosPassword::new("fixture-marker".into()),
    };
    let fields = request_fields(&request, request_name(&request), is_mutation(&request));
    assert_eq!(
        fields,
        serde_json::json!({"request":"authenticate_bios","mutation":true,"pipe":pipe_path()})
    );
}

#[test]
fn unsupported_protocol_is_rejected_before_status_can_enable_writes() {
    assert!(require_protocol(PROTOCOL_VERSION).is_ok());
    assert!(
        require_protocol(PROTOCOL_VERSION - 1)
            .unwrap_err()
            .to_string()
            .contains("Controls are disabled")
    );
    assert_eq!(
        require_protocol(PROTOCOL_VERSION + 1)
            .expect_err("future protocol must be rejected")
            .code,
        DiagnosticCode::ProtocolMismatch
    );
}

#[test]
fn a_system_process_reads_as_the_service_account() {
    match process_is_local_system(4) {
        Ok(answer) => assert!(answer, "pid 4 is LocalSystem"),
        Err(error) => println!("skipped, the System token is not readable here: {error}"),
    }
}
