use super::*;

#[test]
fn listener_failure_prevents_worker_startup() {
    let started = std::cell::Cell::new(false);
    let result = prepare_service(
        || Err::<(), _>(std::io::Error::other("injected listener failure")),
        || {
            started.set(true);
            Ok(())
        },
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("binding service pipe")
    );
    assert!(!started.get(), "worker started before listener readiness");
}

#[test]
fn listener_is_ready_before_worker_and_released_on_worker_failure() {
    struct Listener<'a>(&'a std::cell::Cell<bool>);
    impl Drop for Listener<'_> {
        fn drop(&mut self) {
            self.0.set(false);
        }
    }
    let bound = std::cell::Cell::new(false);
    let result = prepare_service(
        || {
            bound.set(true);
            Ok(Listener(&bound))
        },
        || {
            assert!(bound.get());
            Err::<(), _>(anyhow::anyhow!("injected worker failure"))
        },
    );
    assert!(result.is_err());
    assert!(!bound.get());
}

#[test]
fn pending_states_reject_controls_and_have_a_wait_hint() {
    for state in [ServiceState::StartPending, ServiceState::StopPending] {
        let status = service_status(state, ServiceExitCode::Win32(0));
        assert!(status.controls_accepted.is_empty());
        assert!(status.wait_hint >= Duration::from_secs(30));
        assert!(status.checkpoint > 0);
    }
    let stopped = service_status(ServiceState::Stopped, ServiceExitCode::Win32(1));
    assert_eq!(stopped.exit_code, ServiceExitCode::Win32(1));
    assert!(stopped.controls_accepted.is_empty());
}

#[test]
fn console_hosting_and_cli_installation_are_refused() {
    assert!(run_console_service().is_err());
    assert!(install().is_err());
}

#[tokio::test]
async fn pipe_failure_stops_supervision_without_a_blocking_receiver() {
    let (commands, receiver) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        assert!(matches!(receiver.recv(), Ok(Command::Shutdown)));
    });
    let (_shutdown, shutdown_receiver) = std::sync::mpsc::sync_channel(1);
    let pipe = tokio::spawn(async { Err(std::io::Error::other("injected pipe failure")) });
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        supervise(&worker, pipe, &shutdown_receiver),
    )
    .await;
    commands.send(Command::Shutdown).unwrap();
    worker.join().unwrap();
    assert!(result.unwrap().unwrap_err().to_string().contains("pipe"));
}

#[tokio::test]
async fn worker_failure_stops_supervision() {
    let worker = std::thread::spawn(|| {});
    let (_shutdown, shutdown_receiver) = std::sync::mpsc::sync_channel(1);
    let pipe = tokio::spawn(std::future::pending::<std::io::Result<()>>());
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        supervise(&worker, pipe, &shutdown_receiver),
    )
    .await;
    worker.join().unwrap();
    assert!(result.unwrap().unwrap_err().to_string().contains("worker"));
}

#[tokio::test]
async fn stop_control_finishes_supervision_and_worker_shutdown() {
    let (commands, receiver) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::spawn(move || {
        assert!(matches!(receiver.recv(), Ok(Command::Shutdown)));
    });
    let (shutdown, shutdown_receiver) = std::sync::mpsc::sync_channel(1);
    shutdown.send(()).unwrap();
    let pipe = tokio::spawn(std::future::pending::<std::io::Result<()>>());
    let result = tokio::time::timeout(
        Duration::from_secs(1),
        supervise(&worker, pipe, &shutdown_receiver),
    )
    .await;
    wait_for_worker_shutdown(&worker, &commands, Duration::from_secs(1)).unwrap();
    worker.join().unwrap();
    assert!(result.unwrap().is_ok());
}

#[test]
fn worker_shutdown_is_bounded_when_queue_is_full() {
    let (commands, receiver) = std::sync::mpsc::sync_channel(1);
    commands.send(Command::Shutdown).unwrap();
    let (release, blocked) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        blocked.recv().unwrap();
        drop(receiver);
    });
    let result = wait_for_worker_shutdown(&worker, &commands, Duration::ZERO);
    release.send(()).unwrap();
    worker.join().unwrap();
    assert!(result.is_err());
}

#[test]
fn uninstall_wait_propagates_status_errors_and_timeout() {
    assert!(wait_for_stopped(|| Ok(ServiceState::Stopped), Duration::ZERO).is_ok());
    assert!(wait_for_stopped(|| Ok(ServiceState::Running), Duration::ZERO).is_err());
    let error = wait_for_stopped(
        || anyhow::bail!("injected query failure"),
        Duration::from_secs(30),
    )
    .unwrap_err();
    assert!(error.to_string().contains("injected query failure"));
}
