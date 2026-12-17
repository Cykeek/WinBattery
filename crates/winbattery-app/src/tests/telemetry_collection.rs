use super::*;

#[test]
fn toggle_rejects_unknown_stale_pending_and_false_success() {
    let mut state = TelemetryCollection {
        runtime: Some("Stopped".into()),
        startup: Some("Disabled".into()),
        measured_at_ms: 100,
        error: None,
    };
    assert!(!actionable(None, 100));
    assert!(actionable(Some(&state), 100));
    assert!(!actionable(Some(&state), 15_101));
    let response = |state| Ok(Response::TelemetryCollection { state, error: None });
    assert!(confirmed(&response(state.clone()), true, 100).is_err());
    assert!(confirmed(&response(state.clone()), false, 100).is_ok());
    state.runtime = Some("Starting".into());
    assert!(!actionable(Some(&state), 100));
    state.runtime = Some("Running".into());
    state.startup = Some("Automatic".into());
    assert!(confirmed(&response(state), true, 100).is_ok());
    assert!(confirmed(&Ok(Response::Ok), true, 100).is_err());
}
