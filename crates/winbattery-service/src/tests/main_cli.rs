use super::*;

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[test]
fn invalid_policy_is_not_silently_automatic() {
    assert!(parse_policy(&args(&["--policy", "typo"])).is_err());
}

#[test]
fn stop_rejects_parse_and_range_errors() {
    assert!(parse_stop(&args(&["--stop", "oops"])).is_err());
    assert!(parse_stop(&args(&["--stop", "79"])).is_err());
    assert_eq!(parse_stop(&args(&["--stop", "95"])).unwrap(), Some(95));
}

#[test]
fn direct_apply_requires_once_and_uses_service_settings() {
    assert!(validate_args(&args(&["--run", "--apply"])).is_err());
    assert!(validate_args(&args(&["--once", "--apply", "--stop", "90"])).is_err());
    assert!(validate_args(&args(&["--once", "--apply"])).is_ok());
}

#[test]
fn incomplete_mutation_outcome_is_an_error() {
    let result = print_response(Response::Mutation(winbattery_core::ipc::MutationOutcome {
        code: None,
        completed: false,
        persistence: winbattery_core::ipc::MutationStep::Succeeded,
        firmware: winbattery_core::ipc::MutationStep::Unknown,
        read_back: winbattery_core::ipc::MutationStep::Unknown,
        message: "not verified".into(),
    }));
    assert!(result.is_err());
}

#[test]
fn invalid_and_conflicting_cli_options_are_rejected() {
    assert!(validate_args(&args(&["--client", "band", "--stop", "x"])).is_err());
    assert!(validate_args(&args(&["--client", "resolve", "--resolution", "typo"])).is_err());
    assert!(validate_args(&args(&["--status", "--restore"])).is_err());
    assert!(validate_args(&args(&["--client", "apply"])).is_ok());
}
