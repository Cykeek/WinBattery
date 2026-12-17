use super::*;

#[test]
fn figma_templates_keep_exact_copy_and_dynamic_values() {
    use winbattery_core::error_codes::DiagnosticCode as Code;
    assert_eq!(
        process_message(None, Some(85)),
        "Battery Limit is now updated to 85%"
    );
    assert_eq!(
        process_message(None, None),
        "Your action has been successfully applied"
    );
    assert_eq!(
        process_message(Some(Code::SettingsSave), Some(80)),
        "Something went wrong. Battery limit can’t be applied. Error Code 0x501"
    );
    assert_eq!(
        process_message(Some(Code::ReadBackUnavailable), None),
        "Something went wrong. Error code 0x503"
    );
    assert!(uncertain(Code::ReadBackUnavailable));
    assert!(!uncertain(Code::SettingsSave));
    let mut center = Center::default();
    center.push(
        "Action Status".into(),
        process_message(Some(Code::SettingsSave), None),
        Some("secret test path".into()),
        Severity::Error,
        Some(NoticeAction::CopyError),
        Instant::now(),
    );
    let copied = center.items()[0].clipboard_text();
    assert!(copied.contains("0x501"));
    assert!(!copied.contains("secret test path"));
    assert_eq!(service_message(None), "Winbattery Services is running");
    assert_eq!(
        service_message(Some(Code::RequestTimeout)),
        "Service not responding"
    );
    assert_eq!(
        service_message(Some(Code::ProtocolMismatch)),
        "Something went wrong. Error code 0x301"
    );
    assert_eq!(
        service_message(Some(Code::MissingStatus)),
        "Something went wrong. Error code 0x303"
    );
}

fn push(
    center: &mut Center,
    severity: Severity,
    action: Option<NoticeAction>,
    now: Instant,
) -> u64 {
    center.push(
        "Event".into(),
        "Measured result".into(),
        None,
        severity,
        action,
        now,
    )
}

fn at(start: Instant, milliseconds: u64) -> Instant {
    start + Duration::from_millis(milliseconds)
}

fn fill_alerts(center: &mut Center, now: Instant) -> Vec<u64> {
    (0..MAX_VISIBLE)
        .map(|_| push(center, Severity::Warning, None, now))
        .collect()
}

#[test]
fn decision_survives_timeout_cancel_and_replaced_ids_cannot_submit() {
    let now = Instant::now();
    let mut center = Center::default();
    center.sync_condition(
        Topic::Decision,
        Some("Set 80%?".into()),
        Some(NoticeAction::SetLimit(80)),
        now,
    );
    let first = center.items()[0].id;
    center.tick(at(now, 60_000));
    assert_eq!(center.items()[0].id, first);
    center.sync_condition(
        Topic::Decision,
        Some("Set 85%?".into()),
        Some(NoticeAction::SetLimit(85)),
        at(now, 60_000),
    );
    assert!(!center.dismiss(first));
    let second = center.items()[0].id;
    assert_eq!(center.items()[0].action, Some(NoticeAction::SetLimit(85)));
    assert!(center.dismiss(second));
    assert!(!center.dismiss(second));
    assert!(center.items().is_empty());
}

#[test]
fn condition_poll_deduplicates_after_dismissal_until_changed_or_cleared() {
    let now = Instant::now();
    let mut center = Center::default();
    for _ in 0..5 {
        center.sync_condition(
            Topic::History,
            Some("History changed".into()),
            Some(NoticeAction::Settings),
            now,
        );
    }
    assert_eq!(center.items().len(), 1);
    let first = center.items()[0].id;
    center.dismiss(first);
    center.sync_condition(
        Topic::History,
        Some("History changed".into()),
        Some(NoticeAction::Settings),
        now,
    );
    assert!(center.items().is_empty());
    center.sync_condition(Topic::History, None, None, now);
    center.sync_condition(
        Topic::History,
        Some("History changed".into()),
        Some(NoticeAction::Settings),
        now,
    );
    assert_ne!(center.items()[0].id, first);
    center.sync_condition(
        Topic::History,
        Some("New incident".into()),
        Some(NoticeAction::Settings),
        now,
    );
    assert_eq!(center.items().len(), 1);
    assert_eq!(center.items()[0].body, "New incident");
}

#[test]
fn settings_save_failures_stay_visible_until_dismissed_or_saved() {
    let now = Instant::now();
    let mut center = Center::default();
    let fail = |center: &mut Center| {
        center.sync_condition(
            Topic::Preferences,
            Some("Not saved".into()),
            Some(NoticeAction::Acknowledge),
            now,
        );
    };
    fail(&mut center);
    fail(&mut center);
    assert_eq!(center.items().len(), 1);
    assert!(center.dismiss(center.items()[0].id));
    fail(&mut center);
    assert_eq!(center.items().len(), 1);
    center.sync_condition(Topic::Preferences, None, None, now);
    assert!(center.items().is_empty());
}

#[test]
fn cancel_queued_decision_allows_same_choice_again() {
    let now = Instant::now();
    let mut center = Center::default();
    fill_alerts(&mut center, now);
    center.sync_condition(
        Topic::Decision,
        Some("Set limit?".into()),
        Some(NoticeAction::SetLimit(80)),
        now,
    );
    let id = center.pending[0].id;
    assert!(center.dismiss(id));
    center.sync_condition(
        Topic::Decision,
        Some("Set limit?".into()),
        Some(NoticeAction::SetLimit(80)),
        now,
    );
    assert_eq!(center.pending_count(), 1);
    assert_ne!(center.pending[0].id, id);
    center.sync_condition(Topic::Decision, None, None, now);
    assert_eq!(center.pending_count(), 0);
}

#[test]
fn success_info_and_read_only_details_expire_at_exactly_4000ms() {
    let now = Instant::now();
    for severity in [Severity::Success, Severity::Info] {
        for action in [None, Some(NoticeAction::Acknowledge)] {
            let mut center = Center::default();
            push(&mut center, severity, action, now);
            assert!(!center.tick(at(now, 3999)));
            assert_eq!(center.items().len(), 1);
            assert!(center.tick(now + CONFIRMATION_LIFETIME));
            assert!(center.items().is_empty());
            assert!(!center.tick(at(now, 4001)));
        }
    }
}

#[test]
fn warnings_errors_and_required_actions_are_persistent() {
    let now = Instant::now();
    for severity in [
        Severity::Success,
        Severity::Info,
        Severity::Warning,
        Severity::Error,
    ] {
        for action in [
            None,
            Some(NoticeAction::CopyError),
            Some(NoticeAction::Acknowledge),
        ] {
            if matches!(severity, Severity::Success | Severity::Info)
                && matches!(action, None | Some(NoticeAction::Acknowledge))
            {
                continue;
            }
            let mut center = Center::default();
            let id = push(&mut center, severity, action, now);
            assert!(!center.tick(at(now, 3_600_000)));
            assert_eq!(center.items()[0].id, id);
            assert!(center.dismiss(id));
        }
    }
}

#[test]
fn service_status_notices_expire_and_recovery_replaces_the_stale_error() {
    let now = Instant::now();
    let mut center = Center::default();
    let condition = push(&mut center, Severity::Warning, None, now);
    let (error, removed) = center.replace_service_status(
        "Service not responding".into(),
        Some("0x201: The service did not answer".into()),
        Severity::Error,
        at(now, 100),
    );
    assert!(removed.is_empty());
    assert_eq!(center.items().len(), 2);
    assert!(!center.tick(at(now, 10_099)));
    let (success, removed) = center.replace_service_status(
        service_message(None),
        None,
        Severity::Success,
        at(now, 10_099),
    );
    assert_eq!(
        removed.iter().map(|notice| notice.id).collect::<Vec<_>>(),
        [error]
    );
    assert_eq!(
        center
            .items()
            .iter()
            .map(|notice| notice.id)
            .collect::<Vec<_>>(),
        [condition, success]
    );
    assert!(!center.dismiss(error));
    assert!(!center.tick(at(now, 14_098)));
    assert!(center.tick(at(now, 14_099)));
    assert_eq!(
        center
            .items()
            .iter()
            .map(|notice| notice.id)
            .collect::<Vec<_>>(),
        [condition]
    );
}

#[test]
fn service_error_keeps_its_budget_while_interaction_pauses_the_center() {
    let now = Instant::now();
    let mut center = Center::default();
    let (error, _) =
        center.replace_service_status("Service not responding".into(), None, Severity::Error, now);
    center.set_paused(true, at(now, 2_000));
    assert!(!center.tick(at(now, 60_000)));
    center.set_paused(false, at(now, 60_000));
    assert!(!center.tick(at(now, 67_999)));
    assert_eq!(center.items()[0].id, error);
    assert!(center.tick(at(now, 68_000)));
    assert!(center.items().is_empty());
}

#[test]
fn hover_focus_pause_and_repeated_pause_preserve_remaining_time() {
    let now = Instant::now();
    let mut center = Center::default();
    push(&mut center, Severity::Success, None, now);
    center.set_paused(true, at(now, 1500));
    assert!(!center.tick(at(now, 10_000)));
    center.set_paused(true, at(now, 20_000));
    center.set_paused(false, at(now, 30_000));
    assert!(!center.tick(at(now, 32_499)));
    assert_eq!(center.items().len(), 1);
    assert!(center.tick(at(now, 32_500)));
    assert!(center.items().is_empty());
}

#[test]
fn notices_pushed_while_hidden_receive_the_full_budget_after_resume() {
    let now = Instant::now();
    let mut center = Center::default();
    center.set_paused(true, now);
    push(&mut center, Severity::Info, None, at(now, 100));
    assert!(!center.tick(at(now, 10_000)));
    center.set_paused(false, at(now, 20_000));
    assert!(!center.tick(at(now, 23_999)));
    assert!(center.tick(at(now, 24_000)));
}

#[test]
fn repeated_resume_does_not_reset_or_discard_elapsed_time() {
    let now = Instant::now();
    let mut center = Center::default();
    push(&mut center, Severity::Success, None, now);
    center.set_paused(false, at(now, 1000));
    center.set_paused(false, at(now, 3000));
    assert!(!center.tick(at(now, 3999)));
    assert!(center.tick(at(now, 4000)));
}

#[test]
fn duplicate_text_is_a_new_event_with_independent_deadline_and_metadata() {
    let now = Instant::now();
    let mut center = Center::default();
    let first = center.push(
        "Saved".into(),
        "Read back".into(),
        Some("Evidence".into()),
        Severity::Info,
        Some(NoticeAction::Acknowledge),
        now,
    );
    let second = center.push(
        "Saved".into(),
        "Read back".into(),
        Some("Evidence".into()),
        Severity::Info,
        Some(NoticeAction::Acknowledge),
        at(now, 1000),
    );
    assert_ne!(first, second);
    let notice = &center.items()[0];
    assert_eq!(notice.title, "Saved");
    assert_eq!(notice.body, "Read back");
    assert_eq!(notice.detail.as_deref(), Some("Evidence"));
    assert_eq!(notice.severity, Severity::Info);
    assert_eq!(notice.action, Some(NoticeAction::Acknowledge));
    assert_eq!(notice.created_at, now);
    assert!(center.tick(at(now, 4000)));
    assert_eq!(center.items().len(), 1);
    assert_eq!(center.items()[0].id, second);
    assert_eq!(center.items()[0].created_at, at(now, 1000));
    assert!(!center.tick(at(now, 4999)));
    assert!(center.tick(at(now, 5000)));
}

#[test]
fn stale_dismissal_ids_cannot_remove_a_new_event() {
    let now = Instant::now();
    let mut center = Center::default();
    let first = push(&mut center, Severity::Success, None, now);
    assert!(center.dismiss(first));
    let second = push(&mut center, Severity::Success, None, now);
    for stale in [first, 0, u64::MAX] {
        assert!(!center.dismiss(stale));
        assert_eq!(center.items()[0].id, second);
    }
    assert!(center.dismiss(second));
    assert!(!center.dismiss(second));
}

#[test]
fn fourth_notice_evicts_oldest_visible_transient_not_alerts() {
    let now = Instant::now();
    let mut center = Center::default();
    let warning = push(&mut center, Severity::Warning, None, now);
    let transient = push(&mut center, Severity::Success, None, now);
    let error = push(&mut center, Severity::Error, None, now);
    let latest = push(&mut center, Severity::Info, None, now);
    assert_eq!(
        center
            .items()
            .iter()
            .map(|notice| notice.id)
            .collect::<Vec<_>>(),
        [warning, error, latest]
    );
    assert!(!center.dismiss(transient));
    assert_eq!(center.pending_count(), 0);
}

#[test]
fn queued_confirmation_does_not_age_before_promotion() {
    let now = Instant::now();
    let mut center = Center::default();
    let alerts = fill_alerts(&mut center, now);
    let queued = push(&mut center, Severity::Success, None, at(now, 100));
    assert_eq!(center.items().len(), MAX_VISIBLE);
    assert_eq!(center.pending_count(), 1);
    assert!(!center.tick(at(now, 3_600_000)));
    assert!(center.dismiss(alerts[0]));
    assert!(center.tick(at(now, 3_600_000)));
    assert_eq!(center.items()[2].id, queued);
    assert_eq!(center.items()[2].created_at, at(now, 100));
    assert_eq!(center.pending_count(), 0);
    assert!(!center.tick(at(now, 3_603_999)));
    assert!(center.tick(at(now, 3_604_000)));
    assert_eq!(center.items().len(), 2);
}

#[test]
fn dismiss_to_tick_gap_does_not_charge_hidden_time_to_pending_notice() {
    let now = Instant::now();
    let mut center = Center::default();
    let alerts = fill_alerts(&mut center, now);
    let queued = push(&mut center, Severity::Info, None, now);
    assert!(center.dismiss(alerts[0]));
    assert_eq!(center.items().len(), 2);
    assert!(center.tick(at(now, 60_000)));
    assert_eq!(center.items()[2].id, queued);
    assert!(!center.tick(at(now, 63_999)));
    assert!(center.tick(at(now, 64_000)));
}

#[test]
fn expiry_promotes_fifo_without_charging_prior_elapsed_time() {
    let now = Instant::now();
    let mut center = Center::default();
    let alerts = fill_alerts(&mut center, now);
    let first = push(&mut center, Severity::Success, None, now);
    let second = push(&mut center, Severity::Info, None, now);
    assert!(center.dismiss(alerts[0]));
    assert!(center.tick(now));
    assert_eq!(center.items()[2].id, first);
    assert!(center.tick(at(now, 60_000)));
    assert_eq!(center.items()[2].id, second);
    assert!(!center.tick(at(now, 63_999)));
    assert!(center.tick(at(now, 64_000)));
}

#[test]
fn queued_dismissal_does_not_remove_or_promote_visible_items() {
    let now = Instant::now();
    let mut center = Center::default();
    let alerts = fill_alerts(&mut center, now);
    let queued = push(&mut center, Severity::Success, None, now);
    let next = push(&mut center, Severity::Error, None, now);
    assert!(center.dismiss(queued));
    assert!(!center.dismiss(queued));
    assert_eq!(center.pending_count(), 1);
    assert_eq!(
        center
            .items()
            .iter()
            .map(|notice| notice.id)
            .collect::<Vec<_>>(),
        alerts
    );
    assert!(center.dismiss(alerts[0]));
    assert!(center.tick(now));
    assert_eq!(center.items()[2].id, next);
}

#[test]
fn pending_overflow_evicts_transient_not_accepted_alerts() {
    let now = Instant::now();
    let mut center = Center::default();
    let mut alerts = fill_alerts(&mut center, now);
    let transient = push(&mut center, Severity::Info, None, now);
    for _ in 1..MAX_PENDING {
        alerts.push(push(&mut center, Severity::Error, None, now));
    }
    let newest = push(&mut center, Severity::Warning, None, now);
    assert_ne!(newest, 0);
    assert_eq!(center.items().len(), MAX_VISIBLE);
    assert_eq!(center.pending_count(), MAX_PENDING);
    assert!(!center.dismiss(transient));
    for id in alerts.into_iter().chain([newest]) {
        assert!(center.dismiss(id));
    }
    assert_eq!(center.pending_count(), 0);
    assert!(center.items().is_empty());
}

#[test]
fn all_persistent_overflow_rejects_new_events_without_dropping_alerts() {
    let now = Instant::now();
    let mut center = Center::default();
    let mut alerts = fill_alerts(&mut center, now);
    for _ in 0..MAX_PENDING {
        alerts.push(push(&mut center, Severity::Error, None, now));
    }
    assert_eq!(push(&mut center, Severity::Warning, None, now), 0);
    assert_eq!(push(&mut center, Severity::Success, None, now), 0);
    assert_eq!(center.items().len(), MAX_VISIBLE);
    assert_eq!(center.pending_count(), MAX_PENDING);
    for id in alerts {
        assert!(center.dismiss(id));
    }
    assert!(!center.tick(now));
    assert!(center.items().is_empty());
    assert_eq!(center.pending_count(), 0);
}

#[test]
fn id_exhaustion_rejects_without_reusing_or_evicting_an_event() {
    let now = Instant::now();
    let mut center = Center::default();
    let first = push(&mut center, Severity::Success, None, now);
    center.last_id = u64::MAX;
    assert_eq!(push(&mut center, Severity::Warning, None, now), 0);
    assert_eq!(center.items().len(), 1);
    assert_eq!(center.items()[0].id, first);
}
