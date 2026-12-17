use super::*;

#[test]
fn progress_takes_twelve_hundred_ms_and_retarget_keeps_velocity() {
    let now = Instant::now();
    let mut state = State::new();
    let attempt = state.begin(now).unwrap();
    state.advance(attempt, Stage::Starting, now);
    let middle = now + Duration::from_millis(600);
    let value = state.displayed_percent(middle);
    assert!(value > 25.0 && value < 50.0);
    let step = Duration::from_millis(1);
    let before = (value - state.displayed_percent(middle - step)) / step.as_secs_f32();
    state.advance(attempt, Stage::ReadingStatus, middle);
    assert_eq!(state.displayed_percent(middle), value);
    let after = (state.displayed_percent(middle + step) - value) / step.as_secs_f32();
    assert!(
        (before - after).abs() < 0.15,
        "velocity {before} vs {after}"
    );
    assert_eq!(
        state.displayed_percent(middle + Duration::from_millis(1200)),
        75.0
    );
}

#[test]
fn home_settles_after_loader_finishes_on_one_start() {
    let now = Instant::now();
    let mut state = State::new();
    state.presentation = Presentation::Handoff {
        started: now,
        reduced: false,
    };
    assert!(
        state
            .handoff_progress(now + Duration::from_millis(500))
            .unwrap()
            < 1.0
    );
    assert_eq!(
        state.handoff_progress(now + Duration::from_millis(1000)),
        Some(1.0)
    );
    assert!(
        state
            .entrance(now + Duration::from_millis(1000))
            .fraction(motion::BATTERY)
            < 1.0
    );
    assert!(!state.handoff_finished(now + Duration::from_millis(1000)));
    assert!(state.handoff_finished(now + Duration::from_millis(1800)));
    assert_eq!(
        state
            .entrance(now + Duration::from_millis(1800))
            .fraction(motion::BATTERY),
        1.0
    );
}

#[test]
fn internal_visualizations_keep_the_shared_clock_until_eighteen_hundred_ms() {
    let now = Instant::now();
    let mut state = State::new();
    state.presentation = Presentation::Handoff {
        started: now,
        reduced: false,
    };
    assert!(!state.handoff_finished(now + Duration::from_millis(1799)));
    assert!(state.handoff_finished(now + Duration::from_millis(1800)));
}

#[test]
fn rapid_progress_updates_merge_without_stopping_or_queuing() {
    for gap in [0, 1, 16, 100, 1199] {
        let now = Instant::now();
        let mut state = State::new();
        let attempt = state.begin(now).unwrap();
        state.advance(attempt, Stage::Starting, now);
        let mut at = now + Duration::from_millis(gap);
        for stage in [Some(Stage::ReadingStatus), None] {
            let current = state.displayed_percent(at);
            let elapsed =
                at.duration_since(state.fill_at).as_secs_f32() / motion::PROGRESS.as_secs_f32();
            let velocity =
                motion::progress(elapsed, state.fill_slope).1 * (state.fill_to - state.fill_from);
            if let Some(stage) = stage {
                state.advance(attempt, stage, at);
            } else {
                assert!(state.finish(attempt, None, at));
            }
            assert_eq!(state.displayed_percent(at), current);
            let retargeted =
                motion::progress(0.0, state.fill_slope).1 * (state.fill_to - state.fill_from);
            assert!((velocity - retargeted).abs() < 0.0001);
            let mut previous = current;
            for ms in 0..=1200 {
                let value = state.displayed_percent(at + Duration::from_millis(ms));
                assert!(value >= previous && value <= state.fill_to);
                previous = value;
            }
            assert_eq!(previous, state.fill_to);
            at += Duration::from_millis(1);
        }
        assert!(state.ready);
        assert!(state.prepare_handoff(attempt, at + motion::PROGRESS));
    }
}

#[test]
fn navigation_or_changed_presentation_settles_every_card_without_replay() {
    let now = Instant::now();
    let context = PresentationContext {
        size: (980.0, 560.0),
        scale: 1.0,
        dark: true,
        reduced: false,
    };
    for (next, home) in [
        (context, false),
        (
            PresentationContext {
                size: (1000.0, 560.0),
                ..context
            },
            true,
        ),
        (
            PresentationContext {
                scale: 2.0,
                ..context
            },
            true,
        ),
        (
            PresentationContext {
                dark: false,
                ..context
            },
            true,
        ),
        (
            PresentationContext {
                reduced: true,
                ..context
            },
            true,
        ),
    ] {
        let mut state = State::new();
        state.ready = true;
        state.presentation = Presentation::Handoff {
            started: now,
            reduced: false,
        };
        assert!(!state.update_context(context, true));
        assert!(!state.update_context(context, true));
        assert!(state.update_context(next, home));
        assert!(state.ready);
        for beat in [
            motion::BATTERY,
            motion::HEALTH,
            motion::USAGE,
            motion::RATE,
            motion::ROUTINE,
        ] {
            assert_eq!(state.entrance(now).fraction(beat), 1.0);
        }
        assert!(!state.update_context(context, true));
        assert_eq!(state.entrance(now).fraction(motion::BATTERY), 1.0);
    }
}

#[test]
fn first_load_visualizations_start_empty() {
    let now = Instant::now();
    let mut state = State::new();
    state.presentation = Presentation::Handoff {
        started: now,
        reduced: false,
    };
    assert_eq!(state.entrance(now).fraction(motion::BATTERY), 0.0);
    assert_eq!(state.entrance(now).fraction(motion::HEALTH), 0.0);
}

#[test]
fn incoming_page_appears_on_the_shared_clock_without_moving_reduced_or_cancelled_views() {
    let now = Instant::now();
    let mut state = State::new();
    assert_eq!(state.entrance(now).fraction(motion::BATTERY), 1.0);
    let attempt = state.begin(now).unwrap();
    state.finish(attempt, None, now);
    assert!(state.ready);
    assert_eq!(state.entrance(now).fraction(motion::BATTERY), 1.0);
    state.presentation = Presentation::Capturing(now);
    assert!(state.start_handoff(attempt, now, false));
    let mut previous = 0.0;
    for ms in 0..=1800 {
        let fraction = state
            .entrance(now + Duration::from_millis(ms))
            .fraction(motion::BATTERY);
        assert!(fraction >= previous && (0.0..=1.0).contains(&fraction));
        previous = fraction;
    }
    assert_eq!(previous, 1.0);
    assert!(state.cancel_handoff());
    assert!(state.ready);
    assert_eq!(state.entrance(now).fraction(motion::BATTERY), 1.0);
    state.presentation = Presentation::Capturing(now);
    assert!(state.start_handoff(attempt, now, true));
    for ms in [0, 30, 60, 120] {
        assert_eq!(
            state
                .entrance(now + Duration::from_millis(ms))
                .fraction(motion::BATTERY),
            1.0
        );
    }
    state.end_handoff();
    let attempt = state.begin(now).unwrap();
    state.finish(
        attempt,
        Some(DiagnosticError::new(DiagnosticCode::Internal, "test")),
        now,
    );
    assert_eq!(state.entrance(now).fraction(motion::BATTERY), 1.0);
}

#[test]
fn verified_target_does_not_teleport_the_displayed_fill() {
    let now = Instant::now();
    let mut state = State::new();
    let attempt = state.begin(now).unwrap();
    state.advance(attempt, Stage::Starting, now);
    assert_eq!(state.percent(), 50);
    assert_eq!(state.displayed_percent(now), 25.0);
}

#[test]
fn fill_retargets_from_current_freezes_on_failure_and_resets_on_retry() {
    let now = Instant::now();
    let mut state = State::new();
    let attempt = state.begin(now).unwrap();
    state.advance(attempt, Stage::Starting, now);
    let middle = now + motion::PROGRESS / 2;
    let current = state.displayed_percent(middle);
    assert!((current - 45.060085).abs() < 0.0001);
    state.advance(attempt, Stage::ReadingStatus, middle);
    assert_eq!(state.displayed_percent(middle), current);
    let failed = middle + motion::PROGRESS / 2;
    let frozen = state.displayed_percent(failed);
    assert!(frozen > current && frozen < 75.0);
    state.finish(
        attempt,
        Some(DiagnosticError::new(DiagnosticCode::Internal, "test")),
        failed,
    );
    assert_eq!(state.percent(), 75);
    assert_eq!(
        state.displayed_percent(failed + Duration::from_secs(10)),
        frozen
    );
    let attempt = state.begin(failed).unwrap();
    assert_eq!(state.displayed_percent(failed), 25.0);
    state.finish(attempt, None, failed);
    for ms in 0..=1200 {
        assert!(state.displayed_percent(failed + Duration::from_millis(ms)) <= 100.0);
    }
    assert_eq!(state.displayed_percent(failed + motion::PROGRESS), 100.0);
}

#[test]
fn handoff_uses_approved_easing_and_reveal_duration() {
    let now = Instant::now();
    let mut state = State::new();
    state.presentation = Presentation::Handoff {
        started: now,
        reduced: false,
    };
    for (ms, expected) in [(0, 0.0), (500, 0.7755613), (1000, 1.0), (1500, 1.0)] {
        let actual = state
            .handoff_progress(now + Duration::from_millis(ms))
            .unwrap();
        assert!((actual - expected).abs() < 0.00001);
    }
}

#[test]
fn late_capture_cannot_start_even_without_a_watchdog_render() {
    let now = Instant::now();
    let mut state = State::new();
    let attempt = state.begin(now).unwrap();
    state.finish(attempt, None, now);
    state.presentation = Presentation::Capturing(now);
    assert!(!state.start_handoff(
        attempt,
        now + CAPTURE_BUDGET + Duration::from_millis(1),
        false
    ));
    assert!(!state.show_loading());
    state.presentation = Presentation::Capturing(now);
    assert!(state.start_handoff(attempt, now + CAPTURE_BUDGET, false));
}

#[test]
fn close_cancels_ready_visuals_without_cancelling_service_startup() {
    let now = Instant::now();
    let mut state = State::new();
    let attempt = state.begin(now).unwrap();
    assert!(!state.cancel_handoff());
    assert!(state.accepts(attempt));
    state.finish(attempt, None, now);
    for presentation in [
        Presentation::Complete,
        Presentation::Capturing(now),
        Presentation::Handoff {
            started: now,
            reduced: false,
        },
    ] {
        state.ready = true;
        state.presentation = presentation;
        assert!(state.cancel_handoff());
        assert!(!state.show_loading());
        assert!(state.ready);
        assert!(!state.cancel_handoff());
        assert!(!state.start_handoff(attempt, now, false));
    }
}

#[test]
fn completion_paints_before_handoff_without_delaying_readiness() {
    let now = Instant::now();
    let mut state = State::new();
    let attempt = state.begin(now).unwrap();
    state.finish(attempt, None, now);
    assert!(state.ready);
    assert_eq!(state.percent(), 100);
    assert!(matches!(state.presentation, Presentation::Complete));
    assert!(!state.prepare_handoff(attempt, now));
    let now = now + motion::PROGRESS;
    assert!(state.prepare_handoff(attempt, now));
    assert!(!state.prepare_handoff(attempt, now));
    assert!(state.start_handoff(attempt, now, false));
    assert_eq!(state.handoff_progress(now), Some(0.0));
    let mid = state
        .handoff_progress(now + Duration::from_millis(500))
        .unwrap();
    assert!((mid - 0.7755613).abs() < 0.00001);
    assert_eq!(
        state.handoff_progress(now + Duration::from_millis(1000)),
        Some(1.0)
    );
    state.end_handoff();
    assert!(matches!(state.presentation, Presentation::Home));
    assert!(!state.start_handoff(attempt, now, false));
    state.presentation = Presentation::Capturing(now);
    assert!(state.start_handoff(attempt, now, true));
    assert_eq!(state.handoff_progress(now), Some(0.0));
    assert_eq!(
        state.handoff_progress(now + Duration::from_millis(120)),
        Some(1.0)
    );
}

#[test]
fn handoff_resets_and_rejects_stale_attempts_and_failure() {
    let now = Instant::now();
    let mut state = State::new();
    let old = state.begin(now).unwrap();
    state.finish(old, None, now);
    state.prepare_handoff(old, now + motion::PROGRESS);
    let attempt = state.begin(now).unwrap();
    assert!(!state.start_handoff(old, now, false));
    assert!(matches!(state.presentation, Presentation::Loading));
    state.finish(
        attempt,
        Some(DiagnosticError::new(DiagnosticCode::Internal, "test")),
        now,
    );
    assert!(!state.prepare_handoff(attempt, now + motion::PROGRESS));
    let attempt = state.begin(now).unwrap();
    state.finish(attempt, None, now);
    state.prepare_handoff(attempt, now + motion::PROGRESS);
    assert!(state.start_handoff(attempt, now, true));
    assert_eq!(
        state.handoff_progress(now + Duration::from_millis(120)),
        Some(1.0)
    );
    state.end_handoff();
    assert!(!state.start_handoff(attempt, now, true));
}

#[test]
fn failure_labels_follow_verified_startup_checks() {
    for &code in DiagnosticCode::ALL {
        if matches!(
            code,
            DiagnosticCode::ServiceImage
                | DiagnosticCode::ServiceRegistration
                | DiagnosticCode::ServiceStart
                | DiagnosticCode::ServiceRestart
        ) {
            continue;
        }
        let response_failed = matches!(
            code,
            DiagnosticCode::ProtocolMismatch
                | DiagnosticCode::InvalidResponse
                | DiagnosticCode::MissingStatus
        );
        for stage in [Stage::Starting, Stage::ReadingStatus] {
            let now = Instant::now();
            let mut state = State::new();
            let attempt = state.begin(now).unwrap();
            state.advance(attempt, stage, now);
            state.finish(
                attempt,
                Some(DiagnosticError::new(code, "private diagnostic detail")),
                now,
            );
            let expected = if stage == Stage::ReadingStatus {
                (
                    "The first service status could not be read.",
                    if response_failed {
                        "Connected"
                    } else {
                        "Not responding"
                    },
                    "First status is unavailable.",
                )
            } else if response_failed {
                (
                    "The service response could not be read.",
                    "Unavailable",
                    "Service is not available",
                )
            } else {
                (
                    "The service did not respond.",
                    "Not responding",
                    "Service is not available",
                )
            };
            assert_eq!(state.labels(), expected, "{code:?}, {stage:?}");
        }
    }
}

#[test]
fn setup_failure_labels_keep_specific_errors_and_permission_guidance() {
    for (code, operation, service) in [
        (
            DiagnosticCode::ServiceImage,
            "Service setup could not finish.",
            "Unavailable",
        ),
        (
            DiagnosticCode::ServiceRegistration,
            "Service setup could not finish.",
            "Unavailable",
        ),
        (
            DiagnosticCode::ServiceStart,
            "The service could not start.",
            "Not running",
        ),
        (
            DiagnosticCode::ServiceRestart,
            "The service could not start.",
            "Not running",
        ),
    ] {
        for message in [
            "setup failed",
            "requires the elevated app",
            "(os error 5)",
            "FAILED 5:",
        ] {
            let mut state = State::new();
            state.error = Some(DiagnosticError::new(code, message));
            let expected = if message == "setup failed" {
                (operation, service, "Service is not available")
            } else {
                (
                    "Service setup was denied.",
                    "Access denied",
                    "Administrator privileges are required for service setup.",
                )
            };
            assert_eq!(state.labels(), expected, "{code:?}, {message}");
        }
    }
}

#[test]
fn loading_labels_follow_backend_stages_and_ready_state() {
    let now = Instant::now();
    let mut state = State::new();
    let attempt = state.begin(now).unwrap();
    for (stage, operation, service) in [
        (Stage::Checking, "Checking the service…", "Checking"),
        (Stage::Preparing, "Preparing the service…", "Preparing"),
        (Stage::Starting, "Starting the service…", "Starting"),
        (
            Stage::Waiting,
            "Waiting for the service to respond…",
            "Waiting",
        ),
        (
            Stage::ReadingStatus,
            "Reading the first status…",
            "Connected",
        ),
    ] {
        state.advance(attempt, stage, now);
        let labels = state.labels();
        assert_eq!((labels.0, labels.1), (operation, service));
    }
    state.finish(attempt, None, now);
    let labels = state.labels();
    assert_eq!((labels.0, labels.1), ("Ready.", "Connected"));
}

#[test]
fn first_status_accepts_missing_optional_telemetry_but_rejects_wrong_protocol() {
    let status:StatusSnapshot=serde_json::from_value(serde_json::json!({
            "protocol_version":winbattery_core::ipc::PROTOCOL_VERSION,"service_version":"test","provider":null,
            "state":null,"band_stop":80,"band_resume":75,"policy":"always","effective":"enforce",
            "conflict":{"state":"clear"},"bios_features":[],"last_error":null,"updated_at_ms":1
        })).unwrap();
    assert!(status.health.is_none());
    assert!(status.energy.is_none());
    assert!(first_status(Ok(Response::Status(Box::new(status.clone())))).is_ok());
    let mut incompatible = status;
    incompatible.protocol_version = 0;
    assert_eq!(
        first_status(Ok(Response::Status(Box::new(incompatible))))
            .unwrap_err()
            .code,
        DiagnosticCode::ProtocolMismatch
    );
    assert_eq!(
        first_status(Ok(Response::Error {
            code: Some(DiagnosticCode::PipeUnavailable),
            message: "controlled failure".into()
        }))
        .unwrap_err()
        .code,
        DiagnosticCode::PipeUnavailable
    );
}

#[test]
fn progress_counts_checks_not_time_and_pipe_does_not_open_home() {
    let now = Instant::now();
    let mut state = State::new();
    let attempt = state.begin(now).unwrap();
    assert_eq!(state.percent(), 25);
    assert_eq!(state.elapsed(now + Duration::from_secs(30)).as_secs(), 30);
    assert_eq!(state.percent(), 25);
    state.advance(attempt, Stage::Starting, now);
    assert_eq!(state.percent(), 50);
    state.advance(attempt, Stage::ReadingStatus, now);
    assert_eq!(state.percent(), 75);
    assert!(!state.ready);
    assert!(first_status(Ok(Response::Pong)).is_err());
    assert!(state.finish(attempt, None, now + Duration::from_secs(31)));
    assert!(state.ready);
    assert_eq!(state.percent(), 100);
}

#[test]
fn failure_freezes_progress_retry_is_single_flight_and_old_updates_are_rejected() {
    let now = Instant::now();
    let mut state = State::new();
    let old = state.begin(now).unwrap();
    assert!(state.begin(now).is_none());
    state.advance(old, Stage::Starting, now);
    let failure = DiagnosticError::new(DiagnosticCode::RequestTimeout, "test timeout");
    assert!(state.finish(old, Some(failure.clone()), now + Duration::from_secs(2)));
    state.advance(old, Stage::ReadingStatus, now);
    assert_eq!(state.percent(), 50);
    assert_eq!(state.elapsed(now + Duration::from_secs(99)).as_secs(), 2);
    let next = state.begin(now + Duration::from_secs(100)).unwrap();
    assert_eq!(state.percent(), 25);
    assert!(!state.finish(old, None, now));
    state.advance(old, Stage::ReadingStatus, now);
    assert_eq!(state.percent(), 25);
    assert!(state.accepts(next));
    assert!(state.error.is_none());
}
