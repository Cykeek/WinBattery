use std::ffi::OsString;
use std::time::Duration;

use anyhow::Result;
use windows_service::service::{
    ServiceAccess, ServiceControl, ServiceControlAccept, ServiceErrorControl, ServiceExitCode,
    ServiceInfo, ServiceStartType, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::service_dispatcher;
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

use crate::service::{self, Command};

const SERVICE_NAME: &str = "WinBattery";
const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;

windows_service::define_windows_service!(ffi_service_main, battery_guard_service_main);

pub fn run_dispatcher() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)?;
    Ok(())
}

fn battery_guard_service_main(_arguments: Vec<OsString>) {
    crate::log::line("service entry point");
    if let Err(error) = run_service() {
        crate::log::line(format!("service failed: {error:#}"));
        eprintln!("service failed: {error:#}");
    }
}

fn service_status(state: ServiceState) -> ServiceStatus {
    ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: state,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    }
}

fn run_service() -> Result<()> {
    let (shutdown_sender, shutdown_receiver) = std::sync::mpsc::channel();
    let handler = move |control| -> ServiceControlHandlerResult {
        match control {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = shutdown_sender.send(());
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };

    let status_handle = service_control_handler::register(SERVICE_NAME, handler)?;
    status_handle.set_service_status(service_status(ServiceState::Running))?;
    crate::log::line("service running");

    if let Err(error) = crate::settings::ensure_data_dir() {
        crate::log::line(format!("data directory not secured: {error:#}"));
    }
    let settings = crate::settings::load();
    let (worker, commands) = service::spawn_worker(settings);
    let runtime = tokio::runtime::Runtime::new()?;

    runtime.block_on(async {
        let pipe_commands = commands.clone();
        let pipe = tokio::spawn(async move {
            if let Err(error) = crate::pipe::serve(pipe_commands).await {
                eprintln!("pipe server failed: {error}");
            }
        });
        let shutdown = tokio::task::spawn_blocking(move || {
            let _ = shutdown_receiver.recv();
        });

        tokio::select! {
            _ = shutdown => {}
            result = pipe => {
                eprintln!("pipe server stopped: {result:?}");
            }
        }

        let _ = commands.send(Command::Shutdown);
    });

    status_handle.set_service_status(service_status(ServiceState::StopPending))?;
    crate::log::line("service stopping");
    let _ = worker.join();
    status_handle.set_service_status(service_status(ServiceState::Stopped))?;
    crate::log::line("service stopped");
    Ok(())
}

pub fn run_console_service() -> Result<()> {
    if let Err(error) = crate::settings::ensure_data_dir() {
        eprintln!("data directory not secured: {error:#}");
    }
    let settings = crate::settings::load();
    let (worker, commands) = service::spawn_worker(settings);
    let runtime = tokio::runtime::Runtime::new()?;

    println!("WinBattery service listening on \\\\.\\pipe\\WinBattery");
    crate::log::line("console service listening");
    runtime.block_on(async {
        let pipe_commands = commands.clone();
        let pipe = tokio::spawn(async move {
            if let Err(error) = crate::pipe::serve(pipe_commands).await {
                crate::log::line(format!("pipe server failed: {error}"));
                eprintln!("pipe server failed: {error}");
            }
        });
        let _ = tokio::signal::ctrl_c().await;
        let _ = commands.send(Command::Shutdown);
        pipe.abort();
    });
    let _ = worker.join();
    Ok(())
}

pub fn install() -> Result<()> {
    let manager =
        ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CREATE_SERVICE)?;
    let executable = std::env::current_exe()?;
    let info = ServiceInfo {
        name: OsString::from(SERVICE_NAME),
        display_name: OsString::from("WinBattery"),
        service_type: SERVICE_TYPE,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: executable,
        launch_arguments: Vec::new(),
        dependencies: Vec::new(),
        account_name: None,
        account_password: None,
    };

    let service =
        manager.create_service(&info, ServiceAccess::CHANGE_CONFIG | ServiceAccess::START)?;
    service.set_description("Keeps the laptop battery in a configurable charge band.")?;
    crate::log::line("service installed");
    println!("Installed WinBattery. Start it with: sc start WinBattery");
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service =
        manager.open_service(SERVICE_NAME, ServiceAccess::STOP | ServiceAccess::DELETE)?;
    let _ = service.stop();
    std::thread::sleep(Duration::from_millis(800));
    service.delete()?;
    crate::log::line("service uninstalled");
    println!("Removed WinBattery.");
    Ok(())
}
