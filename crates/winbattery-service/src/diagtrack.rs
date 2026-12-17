use std::ffi::OsStr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::sync::Semaphore;
use winbattery_core::ipc::{Response, TelemetryCollection};
use windows::Win32::System::Services::{
    ChangeServiceConfigW, ENUM_SERVICE_TYPE, SC_HANDLE, SERVICE_AUTO_START, SERVICE_DISABLED,
    SERVICE_ERROR, SERVICE_NO_CHANGE,
};
use windows::core::PCWSTR;
use windows_service::service::{Service, ServiceAccess, ServiceStartType, ServiceState};
use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};

static OPERATIONS: Semaphore = Semaphore::const_new(1);

fn open(access: ServiceAccess) -> Result<Service> {
    ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?
        .open_service("DiagTrack", access)
        .context("opening Windows telemetry collection (DiagTrack)")
}

fn query(service: &Service) -> Result<TelemetryCollection> {
    let runtime = match service.query_status()?.current_state {
        ServiceState::Running => "Running",
        ServiceState::Stopped => "Stopped",
        ServiceState::StartPending => "Starting",
        ServiceState::StopPending => "Stopping",
        ServiceState::Paused => "Paused",
        ServiceState::PausePending => "Pausing",
        ServiceState::ContinuePending => "Resuming",
    };
    let startup = match service.query_config()?.start_type {
        ServiceStartType::AutoStart => "Automatic",
        ServiceStartType::OnDemand => "Manual",
        ServiceStartType::Disabled => "Disabled",
        ServiceStartType::BootStart => "Boot",
        ServiceStartType::SystemStart => "System",
    };
    Ok(TelemetryCollection {
        runtime: Some(runtime.into()),
        startup: Some(startup.into()),
        measured_at_ms: winbattery_core::now_ms(),
        error: None,
    })
}

fn unavailable(error: impl ToString) -> TelemetryCollection {
    TelemetryCollection {
        error: Some(error.to_string()),
        ..Default::default()
    }
}

fn read_native() -> TelemetryCollection {
    open(ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG)
        .and_then(|service| query(&service))
        .unwrap_or_else(|error| unavailable(format!("{error:#}")))
}

pub async fn read() -> TelemetryCollection {
    let Ok(permit) = OPERATIONS.try_acquire() else {
        return unavailable(
            "DiagTrack operation pending; current state unavailable until it completes",
        );
    };
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read_native()
    });
    match tokio::time::timeout(Duration::from_millis(750), task).await {
        Ok(Ok(state)) => state,
        _ => unavailable("DiagTrack query did not return; current state unavailable"),
    }
}

fn apply_native(enabled: bool) -> Result<()> {
    let service = open(
        ServiceAccess::QUERY_STATUS
            | ServiceAccess::QUERY_CONFIG
            | ServiceAccess::CHANGE_CONFIG
            | if enabled {
                ServiceAccess::START
            } else {
                ServiceAccess::STOP
            },
    )?;
    let prior = query(&service)?;
    if prior.matches(enabled, winbattery_core::now_ms()) {
        return Ok(());
    }
    unsafe {
        ChangeServiceConfigW(
            SC_HANDLE(service.raw_handle() as _),
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            if enabled {
                SERVICE_AUTO_START
            } else {
                SERVICE_DISABLED
            },
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    }
    .context("changing DiagTrack startup type")?;
    let state = service.query_status()?.current_state;
    if enabled && state == ServiceState::Stopped {
        service.start::<&OsStr>(&[]).context("starting DiagTrack")?;
    } else if !enabled && state != ServiceState::Stopped && state != ServiceState::StopPending {
        service.stop().context("stopping DiagTrack")?;
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = query(&service)?;
        if state.matches(enabled, winbattery_core::now_ms()) {
            return Ok(());
        }
        anyhow::ensure!(
            Instant::now() < deadline,
            "DiagTrack change not confirmed within eight seconds; wait for the next status update before retrying"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn changed_response(enabled: bool, result: Result<()>, state: TelemetryCollection) -> Response {
    let error = result.err().map(|error| format!("{error:#}")).or_else(|| {
        (!state.matches(enabled, winbattery_core::now_ms()))
            .then(|| "DiagTrack change not confirmed by Windows read-back".into())
    });
    crate::log::detailed(
        if error.is_some() {
            winbattery_core::devlog::Level::Warn
        } else {
            winbattery_core::devlog::Level::Info
        },
        "telemetry.collection_changed",
        "DiagTrack change read-back",
        None,
        None,
        Some(if error.is_some() { "error" } else { "ok" }),
        serde_json::json!({"enabled_requested": enabled, "state": state, "error": error}),
    );
    Response::TelemetryCollection { state, error }
}

pub async fn set(enabled: bool) -> Response {
    let Ok(permit) = OPERATIONS.try_acquire() else {
        return changed_response(
            enabled,
            Err(anyhow::anyhow!(
                "DiagTrack operation already pending; wait for the next status update before retrying"
            )),
            unavailable("Operation pending"),
        );
    };
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let result = apply_native(enabled);
        changed_response(enabled, result, read_native())
    });
    match tokio::time::timeout(Duration::from_secs(11), task).await {
        Ok(Ok(response)) => response,
        _ => changed_response(
            enabled,
            Err(anyhow::anyhow!(
                "DiagTrack outcome unknown; wait for the next status update before retrying"
            )),
            unavailable("Operation did not return"),
        ),
    }
}

#[cfg(test)]
#[path = "tests/diagtrack.rs"]
mod tests;
