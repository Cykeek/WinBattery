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
