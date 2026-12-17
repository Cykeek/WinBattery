use super::*;

#[test]
fn mutation_requests_are_version_gated() {
    let auth = Request::AuthenticateBios {
        password: winbattery_core::ipc::BiosPassword::new("synthetic".into()),
    };
    assert!(is_mutation(&auth));
    assert!(require_completed_mutation(&Response::Ok, &auth).is_ok());
    assert!(require_completed_mutation(&Response::Pong, &auth).is_err());
    assert!(require_completed_mutation(&Response::Ok, &Request::ApplyOnce).is_err());
    assert!(is_mutation(&Request::ApplyOnce));
    assert!(is_mutation(&Request::SetBiosSetting {
        id: "setting".into(),
        expected_current: "old".into(),
        value: "new".into(),
    }));
    assert!(!is_mutation(&Request::GetStatus));
}

#[test]
fn protocol_mismatch_rejects_mutation_before_send() {
    assert!(require_protocol_version(PROTOCOL_VERSION).is_ok());
    assert!(require_protocol_version(PROTOCOL_VERSION - 1).is_err());
}

#[test]
fn response_deadline_allows_the_worker_reply_window() {
    assert!(std::hint::black_box(RESPONSE_TIMEOUT) > Duration::from_secs(30));
}

#[test]
fn mutations_require_an_explicit_completed_outcome() {
    let telemetry = Response::TelemetryCollection {
        state: winbattery_core::ipc::TelemetryCollection {
            runtime: Some("Running".into()),
            startup: Some("Automatic".into()),
            measured_at_ms: winbattery_core::now_ms(),
            error: None,
        },
        error: None,
    };
    assert!(require_completed_mutation(&telemetry, &Request::ApplyOnce).is_err());
    assert!(
        require_completed_mutation(
            &telemetry,
            &Request::SetTelemetryCollection { enabled: true }
        )
        .is_ok()
    );
    assert!(
        require_completed_mutation(
            &telemetry,
            &Request::SetTelemetryCollection { enabled: false }
        )
        .is_err()
    );
    assert!(require_completed_mutation(&Response::Ok, &Request::ApplyOnce).is_err());
    assert!(
        require_completed_mutation(
            &Response::Error {
                code: None,
                message: "injected rejection".into(),
            },
            &Request::ApplyOnce
        )
        .is_err()
    );
    let mut outcome = winbattery_core::ipc::MutationOutcome {
        code: None,
        completed: false,
        persistence: winbattery_core::ipc::MutationStep::Succeeded,
        firmware: winbattery_core::ipc::MutationStep::Unknown,
        read_back: winbattery_core::ipc::MutationStep::Unknown,
        message: "not verified".into(),
    };
    assert!(
        require_completed_mutation(&Response::Mutation(outcome.clone()), &Request::ApplyOnce)
            .is_err()
    );
    outcome.completed = true;
    assert!(require_completed_mutation(&Response::Mutation(outcome), &Request::ApplyOnce).is_ok());
}
