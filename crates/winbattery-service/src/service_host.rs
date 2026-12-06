use std::ffi::OsString;
use std::time::Duration;

use anyhow::{Context, Result};
use winbattery_core::devlog::Level;
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState,
    ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_dispatcher;

use crate::service::{self, Command};

const SERVICE_NAME: &str = "WinBattery";
const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;

windows_service::define_windows_service!(ffi_service_main, battery_guard_service_main);

pub fn run_dispatcher() -> Result<()> {
    match service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
        Ok(()) => {
            crate::log::info("service.dispatcher_started", "service dispatcher started");
            Ok(())
        }
        Err(error) => {
            crate::log::error(
                "service.dispatcher_failed",
                format!("service dispatcher failed to start: {error}"),
            );
            Err(error.into())
        }
    }
}

fn battery_guard_service_main(_arguments: Vec<OsString>) {
    crate::log::line("service entry point");
    if let Err(error) = run_service() {
        crate::log::line(format!("service failed: {error:#}"));
        eprintln!("service failed: {error:#}");
        std::process::exit(1);
    }
}

fn service_status(state: ServiceState, exit_code: ServiceExitCode) -> ServiceStatus {
    ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: state,
        controls_accepted: if state == ServiceState::Running {
            ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
        } else {
            ServiceControlAccept::empty()
        },
        exit_code,
        checkpoint: u32::from(matches!(
            state,
            ServiceState::StartPending | ServiceState::StopPending
        )),
        wait_hint: if matches!(
            state,
            ServiceState::StartPending | ServiceState::StopPending
        ) {
            Duration::from_secs(40)
        } else {
            Duration::ZERO
        },
        process_id: None,
    }
}

fn run_service() -> Result<()> {
    let (shutdown_sender, shutdown_receiver) = std::sync::mpsc::sync_channel(1);
    let handler = move |control| -> ServiceControlHandlerResult {
        match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = shutdown_sender.try_send(());
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };

    let status_handle = service_control_handler::register(SERVICE_NAME, handler)?;
    status_handle.set_service_status(service_status(
        ServiceState::StartPending,
        ServiceExitCode::Win32(0),
    ))?;
    let startup = (|| -> Result<_> {
        crate::settings::ensure_data_dir()?;
        let settings = crate::settings::load_checked()?;
        crate::log::detailed(
            Level::Info,
            "service.settings_loaded",
            "settings loaded",
            None,
            None,
            None,
            serde_json::json!({
                "stop": settings.stop,
                "policy": format!("{:?}", settings.policy),
                "drain_window_minutes": settings.drain_window_minutes,
            }),
        );
        let runtime = tokio::runtime::Runtime::new()?;
        let (pipe, worker) = {
            let _runtime = runtime.enter();
            prepare_service(crate::pipe::bind, || service::spawn_worker(settings))?
        };
        Ok((runtime, worker, pipe))
    })();
    let (runtime, (worker, commands), pipe) = match startup {
        Ok(started) => started,
        Err(error) => {
            crate::log::line(format!("service startup failed: {error:#}"));
            status_handle.set_service_status(service_status(
                ServiceState::Stopped,
                ServiceExitCode::Win32(1),
            ))?;
            return Err(error);
        }
    };
    let mut result = status_handle
        .set_service_status(service_status(
            ServiceState::Running,
            ServiceExitCode::Win32(0),
        ))
        .context("reporting running service");
    if result.is_ok() {
        crate::log::line("service running");
        let pipe_commands = commands.clone();
        result = runtime.block_on(async {
            let pipe = tokio::spawn(crate::pipe::serve(pipe, pipe_commands));
            supervise(&worker, pipe, &shutdown_receiver).await
        });
    }
    runtime.shutdown_timeout(Duration::from_secs(1));
    result = result.and(
        status_handle
            .set_service_status(service_status(
                ServiceState::StopPending,
                ServiceExitCode::Win32(0),
            ))
            .context("reporting stopping service"),
    );
    crate::log::line("service stopping");
    wait_for_worker_shutdown(&worker, &commands, Duration::from_secs(30))?;
    result = result.and(
        worker
            .join()
            .map_err(|_| anyhow::anyhow!("service worker panicked")),
    );
    let exit_code = ServiceExitCode::Win32(u32::from(result.is_err()));
    result = result.and(
        status_handle
            .set_service_status(service_status(ServiceState::Stopped, exit_code))
            .context("reporting stopped service"),
    );
    crate::log::line("service stopped");
    result
}

fn prepare_service<P, W>(
    bind_pipe: impl FnOnce() -> std::io::Result<P>,
    start_worker: impl FnOnce() -> Result<W>,
) -> Result<(P, W)> {
    let pipe = bind_pipe().context("binding service pipe")?;
    let worker = start_worker()?;
    Ok((pipe, worker))
}

async fn supervise(
    worker: &std::thread::JoinHandle<()>,
    mut pipe: tokio::task::JoinHandle<std::io::Result<()>>,
    shutdown: &std::sync::mpsc::Receiver<()>,
) -> Result<()> {
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let result = loop {
        tokio::select! {
            _ = tick.tick() => {
                if worker.is_finished() {
                    break Err(anyhow::anyhow!("service worker stopped unexpectedly"));
                }
                match shutdown.try_recv() {
                    Ok(()) => break Ok(()),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        break Err(anyhow::anyhow!("service control channel disconnected"));
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            }
            result = &mut pipe => {
                break Err(anyhow::anyhow!("pipe server stopped: {result:?}"));
            }
        }
    };
    pipe.abort();
    result
}

fn wait_for_worker_shutdown(
    worker: &std::thread::JoinHandle<()>,
    commands: &std::sync::mpsc::SyncSender<Command>,
    timeout: Duration,
) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    let mut sent = false;
    while !worker.is_finished() {
        if !sent {
            match commands.try_send(Command::Shutdown) {
                Ok(()) | Err(std::sync::mpsc::TrySendError::Disconnected(_)) => sent = true,
                Err(std::sync::mpsc::TrySendError::Full(_)) => {}
            }
        }
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "service worker shutdown timed out"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

pub fn run_console_service() -> Result<()> {
    anyhow::bail!("console service mode is disabled; use the installed LocalSystem service")
}
pub fn install() -> Result<()> {
    anyhow::bail!(
        "CLI installation is disabled; install through the elevated app's secure staging flow"
    )
}

pub fn uninstall() -> Result<()> {
    use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager.open_service(
        SERVICE_NAME,
        ServiceAccess::STOP | ServiceAccess::DELETE | ServiceAccess::QUERY_STATUS,
    )?;
    if service.query_status()?.current_state != ServiceState::Stopped {
        service.stop()?;
        wait_for_stopped(
            || Ok(service.query_status()?.current_state),
            Duration::from_secs(30),
        )?;
    }
    service.delete()?;
    crate::log::line("service uninstalled");
    println!("Removed WinBattery.");
    Ok(())
}

fn wait_for_stopped(
    mut query: impl FnMut() -> Result<ServiceState>,
    timeout: Duration,
) -> Result<()> {
    let deadline = std::time::Instant::now() + timeout;
    while query()? != ServiceState::Stopped {
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "service did not stop before deadline; uninstall cancelled"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
}
