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
