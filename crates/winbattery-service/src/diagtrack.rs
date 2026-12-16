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
mod tests {
    use super::*;

    #[test]
    fn readback_mismatch_and_partial_error_never_report_success() {
        let state = TelemetryCollection {
            runtime: Some("Stopped".into()),
            startup: Some("Automatic".into()),
            measured_at_ms: winbattery_core::now_ms(),
            error: None,
        };
        for result in [Ok(()), Err(anyhow::anyhow!("start denied"))] {
            let Response::TelemetryCollection {
                state: actual,
                error,
            } = changed_response(true, result, state.clone())
            else {
                panic!()
            };
            assert!(error.is_some());
            assert_eq!(actual, state);
        }
        let running = TelemetryCollection {
            runtime: Some("Running".into()),
            ..state
        };
        let Response::TelemetryCollection { error, .. } = changed_response(true, Ok(()), running)
        else {
            panic!()
        };
        assert!(error.is_none());
    }

    #[test]
    #[ignore = "explicit owner-authorized DiagTrack stop/start; final state enabled; requires elevation"]
    fn live_diagtrack_disable_then_enable_readback() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let disabled = runtime.block_on(set(false));
        let enabled = runtime.block_on(set(true));
        for (requested, response) in [(false, disabled), (true, enabled)] {
            println!("{}", serde_json::to_string(&response).unwrap());
            let Response::TelemetryCollection { state, error } = response else {
                panic!()
            };
            assert!(error.is_none(), "{error:?}");
            assert!(state.matches(requested, winbattery_core::now_ms()));
        }
    }

    #[tokio::test]
    async fn pending_operation_refuses_second_mutation_and_read_without_waiting() {
        let _permit = OPERATIONS.acquire().await.unwrap();
        let started = Instant::now();
        assert!(read().await.error.is_some());
        let Response::TelemetryCollection { error, .. } = set(true).await else {
            panic!()
        };
        assert!(error.is_some());
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    #[ignore = "reads current Windows SCM state"]
    fn live_diagtrack_query_is_read_only() {
        let state = read_native();
        println!("{}", serde_json::to_string(&state).unwrap());
        assert!(
            state.current(winbattery_core::now_ms()),
            "{:?}",
            state.error
        );
    }
}
