use super::*;

#[test]
fn telemetry_requires_fresh_complete_readback_not_just_startup_or_runtime() {
    let mut state = TelemetryCollection {
        runtime: Some("Running".into()),
        startup: Some("Automatic".into()),
        measured_at_ms: 100,
        error: None,
    };
    assert!(state.matches(true, 100));
    assert!(!state.matches(false, 100));
    for runtime in ["Stopped", "Starting", "Stopping", "Paused", "Unknown"] {
        state.runtime = Some(runtime.into());
        assert!(!state.matches(true, 100));
    }
    state.runtime = Some("Stopped".into());
    state.startup = Some("Disabled".into());
    assert!(state.matches(false, 100));
    assert!(!state.current(99));
    assert!(!state.current(15_101));
    state.error = Some("access denied".into());
    assert!(!state.current(100));
    state.error = None;
    state.runtime = None;
    assert!(!state.current(100));
    let legacy: TelemetryCollection = Default::default();
    assert!(!legacy.current(0));
}
