use super::*;

#[test]
fn notice_entry_and_exit_have_time_to_settle() {
    let now = Instant::now();
    let state = Position {
        from: 0.0,
        to: -100.0,
        changed_at: now,
        opacity_from: 0.0,
        opacity_at: now,
        duration: MOTION,
        reduced: false,
        scrollable: false,
    };
    let middle = state.opacity(now + Duration::from_millis(500));
    assert!(middle > 0.0 && middle < 1.0);
    let mut fade = ExitFade {
        from: 0.5,
        at: now,
        reduced: false,
    };
    let opacity = fade.sample(now + Duration::from_millis(300), false);
    assert!(opacity > 0.0 && opacity < 0.5);
    assert_eq!(fade.sample(now + Duration::from_millis(600), false), 0.0);
}

#[test]
fn collapsed_expiry_never_reveals_hidden_notice_content() {
    let now = Instant::now();
    let mut center = crate::notifications::Center::default();
    center.push(
        "Action Status".into(),
        "Hidden result".into(),
        None,
        Severity::Success,
        Some(NoticeAction::Acknowledge),
        now,
    );
    let notice = center.items()[0].clone();
    let mut painted = PaintedNotice {
        bounds: Bounds::new(
            point(px(595.0), px(158.0)),
            gpui::size(px(375.0), px(129.0)),
        ),
        clip: Bounds::new(point(px(0.0), px(0.0)), gpui::size(px(982.0), px(568.0))),
        layout: AlertLayout::new(982.0, 568.0),
        content: true,
        opacity: 0.25,
    };
    let exit = NoticeExit::new(notice.clone(), now, painted).unwrap();
    assert_eq!(exit.opacity(now, false), 0.25);
    assert_eq!(exit.painted.bounds, painted.bounds);
    assert_eq!(exit.painted.clip, painted.clip);
    painted.content = false;
    assert!(NoticeExit::new(notice, now, painted).is_none());
}

#[test]
fn notification_clock_is_eased_except_for_reduced_motion() {
    assert!(motion::ease(0.5, motion::APPEARANCE, false) > 0.9);
    assert_eq!(motion::ease(0.5, motion::APPEARANCE, true), 0.5);
    assert_eq!(motion::ease(-1.0, motion::APPEARANCE, false), 0.0);
    assert_eq!(motion::ease(2.0, motion::APPEARANCE, false), 1.0);
}

#[test]
fn notice_retarget_and_preference_change_preserve_current_opacity() {
    let now = Instant::now();
    let mut state = Position {
        from: 0.0,
        to: -100.0,
        changed_at: now,
        opacity_from: 0.0,
        opacity_at: now,
        duration: MOTION,
        reduced: false,
        scrollable: false,
    };
    let middle = now + MOTION / 2;
    let expected = -100.0 * motion::ease(0.625, motion::REPOSITION, false);
    let opacity = state.opacity(middle);
    assert_eq!(
        state.sample(-200.0, false, false, middle),
        (expected, opacity, true)
    );
    assert_eq!(
        state.sample(-200.0, false, false, middle),
        (expected, opacity, true)
    );
    assert_eq!(
        state.sample(-200.0, false, false, middle + motion::NOTICE_MOVE),
        (-200.0, 1.0, false)
    );
    let mut fade = ExitFade {
        from: 0.5,
        at: now,
        reduced: false,
    };
    let middle_exit = now + motion::NOTICE_EXIT / 2;
    let remaining = 0.5 * (1.0 - motion::ease(0.5, motion::FADE, false));
    assert_eq!(fade.sample(middle_exit, true), remaining);
    assert_eq!(fade.sample(middle_exit, true), remaining);
    assert_eq!(
        fade.sample(middle_exit + motion::REDUCED / 2, true),
        remaining / 2.0
    );
    let mut state = Position {
        from: 0.0,
        to: 0.0,
        changed_at: now,
        opacity_from: 0.0,
        opacity_at: now,
        duration: MOTION,
        reduced: false,
        scrollable: false,
    };
    assert_eq!(state.sample(0.0, true, true, middle), (0.0, opacity, true));
    assert_eq!(state.sample(0.0, true, true, middle), (0.0, opacity, true));
    assert_eq!(
        state.sample(0.0, true, false, middle + motion::REDUCED),
        (0.0, 1.0, false)
    );
}

#[test]
fn alert_geometry_tracks_home_metrics_at_compact_and_full_sizes() {
    let compact = AlertLayout::new(980.0, 560.0);
    let compact_metrics = crate::Metrics::new(980.0, 560.0);
    assert_eq!(compact.width, compact_metrics.lerp(360.0, 415.0));
    assert_eq!(compact.padding, compact_metrics.lerp(12.0, 21.0));
    assert_eq!(compact.title_size, compact_metrics.type_lerp(13, 16));
    assert_eq!(compact.body_size, compact_metrics.type_lerp(10, 12));
    assert!(compact.action_size >= 12.0);

    let full = AlertLayout::new(1920.0, 1024.0);
    assert_eq!(full.width, 415.0);
    assert_eq!(full.padding, 21.0);
    assert_eq!(full.title_size, 16);
    assert_eq!(full.body_size, 12);
}

#[test]
fn alert_geometry_responds_to_height_and_expanded_stack_scrolls_when_needed() {
    let short = AlertLayout::new(1920.0, 560.0);
    let tall = AlertLayout::new(1920.0, 1024.0);
    assert!(short.padding < tall.padding);
    assert!(short.title_size < tall.title_size);
    assert!(short.icon_size < tall.icon_size);

    let viewport = stack_viewport(900.0, 560.0);
    assert!(viewport.height <= 536.0);
    assert!(viewport.scrollable);
}
