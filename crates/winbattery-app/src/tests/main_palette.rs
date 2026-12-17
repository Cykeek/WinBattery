#[test]
fn home_wake_keeps_usage_and_day_progress_when_order_changes() {
    use std::time::{Duration, Instant};
    let now = winbattery_core::now_ms();
    let clock = Instant::now();
    let mut status = home_snapshot();
    status.updated_at_ms = now;
    status.state.as_mut().unwrap().read_at_ms = now;
    status.app_usage = winbattery_core::appusage::attribute(
        vec![("chrome.exe".into(), 700), ("game.exe".into(), 300)],
        &std::collections::HashMap::new(),
        2000.0,
        3_600_000,
    );
    let day = |name: &str, max| winbattery_core::history::DayBucket {
        day: name.into(),
        max,
        samples: 1,
        charged: 0.0,
        discharged: 0.0,
        ac_ms: 0,
        bat_ms: 0,
        min: 0,
    };
    status.history = vec![day("2026-12-11", 80), day("2026-12-12", 90)];
    status.record.state = winbattery_core::ipc::RecordState::Sealed;
    let mut values = super::HomeValues::default();
    let entrance = super::motion::Entrance::new(clock, clock + Duration::from_millis(700), false);
    let before = values.sample(&status, entrance);
    assert!(
        before
            .routine
            .iter()
            .all(|value| *value > 0.0 && *value < 80.0)
    );
    status.app_usage.rows.swap(0, 1);
    status.history.swap(0, 1);
    let reordered = values.sample(&status, entrance);
    assert_eq!(reordered.usage, vec![before.usage[1], before.usage[0]]);
    assert_eq!(
        reordered.routine,
        vec![before.routine[1], before.routine[0]]
    );
    status.state.as_mut().unwrap().read_at_ms = 1;
    status.updated_at_ms = 1;
    assert_eq!(values.sample(&status, entrance).battery, None);
    status.app_usage.rows.clear();
    status.record.state = winbattery_core::ipc::RecordState::Absent;
    let missing = values.sample(&status, entrance);
    assert!(missing.usage.is_empty());
    assert_eq!(missing.routine, vec![0.0, 0.0]);
}

#[test]
fn home_presentation_grows_real_values_retargets_and_keeps_unknowns() {
    use super::{HomeValues, motion};
    use std::time::{Duration, Instant};
    let now = winbattery_core::now_ms();
    let clock = Instant::now();
    let mut status = home_snapshot();
    status.updated_at_ms = now;
    status.state.as_mut().unwrap().read_at_ms = now;
    status.health = Some(winbattery_core::health::HealthTelemetry {
        designed_capacity_mwh: Some(40_000),
        full_charge_capacity_mwh: Some(40_000),
        cycles: Some(184),
        read_at_ms: now,
    });
    status.app_usage = winbattery_core::appusage::attribute(
        vec![("chrome.exe".into(), 700), ("game.exe".into(), 300)],
        &std::collections::HashMap::new(),
        2000.0,
        3_600_000,
    );
    let mut values = HomeValues::default();
    let entrance = |ms| motion::Entrance::new(clock, clock + Duration::from_millis(ms), false);
    let empty = values.sample(&status, entrance(0));
    assert_eq!(empty.battery, Some(0.0));
    assert_eq!(empty.health, Some(0.0));
    assert_eq!(empty.cycles, Some(0.0));
    assert_eq!(empty.usage, vec![0.0, 0.0]);
    let partial = values.sample(&status, entrance(700));
    assert!(partial.battery.unwrap() > 0.0 && partial.battery.unwrap() < 80.0);
    assert!(partial.health.unwrap() > 0.0 && partial.health.unwrap() < 100.0);
    assert!(partial.cycles.unwrap() > 0.0 && partial.cycles.unwrap() < 184.0);
    status.state.as_mut().unwrap().percent = 90;
    status.app_usage.rows[0].share = 0.8;
    let retarget = values.sample(&status, entrance(700));
    assert_eq!(retarget.battery, partial.battery);
    assert_eq!(retarget.usage, partial.usage);
    let final_values = values.sample(&status, entrance(1800));
    assert_eq!(final_values.battery, Some(90.0));
    assert_eq!(final_values.health, Some(100.0));
    assert_eq!(final_values.cycles, Some(184.0));
    assert_eq!(final_values.usage[0], 0.8);
    let reduced = HomeValues::default().sample(&status, motion::Entrance::new(clock, clock, true));
    assert_eq!(reduced.battery, Some(90.0));
    assert_eq!(reduced.health, Some(100.0));
    assert_eq!(reduced.cycles, Some(184.0));
    status.state.as_mut().unwrap().percent_known = false;
    status.health = None;
    let unknown = values.sample(&status, entrance(800));
    assert_eq!(unknown.battery, None);
    assert_eq!(unknown.health, None);
    assert_eq!(unknown.cycles, None);
    assert!(status.state.as_ref().unwrap().percent == 90 && status.band_stop == 80);
}

#[test]
fn app_display_names_preserve_unicode_and_case_insensitive_suffixes() {
    for (name, expected) in [
        ("测试🙂", "测试🙂"),
        ("测试🙂x", "测试🙂x"),
        ("测试.EXE", "测试"),
        ("🙂.exe", "🙂"),
        ("app.ExE", "app"),
        (".exe", ""),
        ("é", "é"),
        ("", ""),
    ] {
        assert_eq!(super::app_display_name(name), expected);
    }
}

#[test]
fn inline_notice_budget_never_changes_the_home_layout_mode() {
    let m = super::Metrics::grid(980.0, 500.0);
    assert!(!m.stacked);
    assert!(m.health_width < m.content);
    assert!(m.card_height * 2.0 + m.caption_height + m.gutter * 2.0 + m.gap <= 500.01);
}

#[test]
fn high_zoom_cards_fit_the_available_column_without_horizontal_scroll() {
    for scale in [1.25, 1.5, 1.75, 2.0] {
        let width = 980.0 / scale;
        let m = super::Metrics::new(width, 560.0 / scale);
        assert!((m.content + m.sidebar + m.gutter * 2.0 - width).abs() < 0.01);
        assert_eq!(m.health_width, m.content);
        assert_eq!(m.app_usage_width(), m.content);
        assert_eq!(m.lower_card_width(), m.content);
        assert!(m.card_height >= 267.0);
        assert!(m.display_size() >= super::Metrics::new(980.0, 560.0).display_size());
    }
}

#[test]
fn app_usage_rows_show_share_and_a_derived_identity() {
    use winbattery_core::appusage::attribute;
    let usage = attribute(
        vec![("chrome.exe".into(), 700), ("game.exe".into(), 300)],
        &std::collections::HashMap::new(),
        2000.0,
        3_600_000,
    );
    let row = &usage.rows[0];
    assert_eq!(row.name, "chrome.exe");

    assert_eq!(super::app_display_name(&row.name), "chrome");
    assert_eq!(super::monogram(&row.name), "C");

    assert_eq!(super::app_usage_percent(row), "70%");
    assert_eq!(super::app_usage_percent(&usage.rows[1]), "30%");

    assert_eq!(super::app_display_name("svchost"), "svchost");
    assert_eq!(super::monogram("svchost"), "S");
}

#[test]
fn app_usage_caption_states_are_honest() {
    assert_eq!(super::app_usage_caption(true), "Collecting app activity");
    assert_eq!(
        super::app_usage_caption(false),
        "Battery reading unavailable"
    );
}

#[test]
fn lower_home_row_follows_final_design_proportions() {
    for width in [980.0, 1366.0, 1920.0] {
        let m = super::Metrics::new(width, 560.0);
        assert!(
            (m.app_usage_width() + m.lower_card_width() * 2.0 + m.gap * 2.0 - m.content).abs()
                < 0.001
        );
        assert!((m.app_usage_width() / m.lower_card_width() - 496.0 / 530.0).abs() < 0.001);
    }
}

#[test]
fn battery_power_label_uses_measured_watts_not_a_placeholder() {
    let mut status = home_snapshot();
    let now = status.updated_at_ms;
    let state = status.state.as_mut().unwrap();
    state.charge_rate_mw = Some(25_600);
    state.charging = true;
    state.discharging = false;
    assert_eq!(super::battery_power_label(&status, now), "on AC . 25.6 W");
    status.state.as_mut().unwrap().charge_rate_mw = Some(0);
    assert_eq!(super::battery_power_label(&status, now), "on AC . 0 W");
    status.state.as_mut().unwrap().charge_rate_mw = None;
    assert_eq!(super::battery_power_label(&status, now), "on AC . — W");
    let state = status.state.as_mut().unwrap();
    state.ac_online = false;
    state.charging = false;
    state.discharging = true;
    state.charge_rate_mw = Some(-18_200);
    assert_eq!(
        super::battery_power_label(&status, now),
        "on battery . -18.2 W"
    );
    assert_eq!(
        super::battery_power_label(&status, now + 15_001),
        "Unknown power . — W"
    );
    status.state.as_mut().unwrap().charge_rate_mw = Some(i32::MIN);
    assert_eq!(super::battery_power_label(&status, now), "on battery . — W");
    status.state.as_mut().unwrap().read_at_ms -= 1;
    assert_eq!(
        super::battery_power_label(&status, now),
        "Unknown power . — W"
    );
    status.state = None;
    assert_eq!(
        super::battery_power_label(&status, now),
        "Unknown power . — W"
    );
}

#[test]
fn mutation_feedback_preserves_unknown_steps_without_success_claims() {
    use winbattery_core::ipc::MutationStep;
    let mut outcome = super::bios_controls::unknown_outcome("Read-back unavailable".into());
    let feedback = super::mutation_feedback(&outcome);
    assert_eq!(feedback.0, "Change needs attention");
    assert_eq!(feedback.1, super::notifications::Severity::Error);
    assert!(feedback.2.contains("Persistence: Unknown"));
    assert!(feedback.2.contains("Read-back: Unknown"));
    outcome.completed = true;
    outcome.persistence = MutationStep::Succeeded;
    outcome.firmware = MutationStep::NotAttempted;
    outcome.read_back = MutationStep::NotAttempted;
    let feedback = super::mutation_feedback(&outcome);
    assert_eq!(feedback.0, "Change needs attention");
    assert_eq!(feedback.1, super::notifications::Severity::Error);
    assert!(feedback.2.contains("Firmware: Not attempted"));
}

#[test]
fn success_requires_the_steps_owned_by_the_requested_action() {
    use winbattery_core::ipc::{MutationStep, Request};
    let mut outcome = super::bios_controls::unknown_outcome("test".into());
    outcome.completed = true;
    outcome.code = None;
    outcome.persistence = MutationStep::NotAttempted;
    outcome.firmware = MutationStep::NotAttempted;
    outcome.read_back = MutationStep::NotAttempted;
    assert!(!super::mutation_confirmed(
        &outcome,
        &Request::SetBand { stop: 85 }
    ));
    assert!(!super::mutation_confirmed(&outcome, &Request::RestoreAuto));
    outcome.persistence = MutationStep::Succeeded;
    assert!(super::mutation_confirmed(
        &outcome,
        &Request::SetBand { stop: 85 }
    ));
    outcome.firmware = MutationStep::Succeeded;
    assert!(!super::mutation_confirmed(
        &outcome,
        &Request::SetBand { stop: 85 }
    ));
    outcome.read_back = MutationStep::Succeeded;
    assert!(super::mutation_confirmed(&outcome, &Request::RestoreAuto));
    outcome.persistence = MutationStep::NotAttempted;
    assert!(!super::mutation_confirmed(&outcome, &Request::RestoreAuto));
}

#[test]
fn history_incident_routes_to_actionable_popup() {
    let mut status = home_snapshot();
    let history = |status: &super::StatusSnapshot| {
        super::notifications::status_conditions(status)
            .into_iter()
            .find(|(topic, _, _)| *topic == super::notifications::Topic::History)
            .unwrap()
    };
    assert!(history(&status).1.is_none());
    status.record.incident_at_ms = 1;
    let (_, body, action) = history(&status);
    assert!(body.unwrap().contains("History changed"));
    assert_eq!(action, Some(super::notifications::NoticeAction::Settings));
}

#[test]
fn health_display_keeps_partial_stale_and_above_full_evidence_honest() {
    use winbattery_core::health::{HealthTelemetry, MAX_AGE_MS};
    let mut snapshot = home_snapshot();
    assert_eq!(super::health_values(&snapshot, 1_000), (None, None));
    snapshot.health = Some(HealthTelemetry {
        designed_capacity_mwh: Some(40_000),
        full_charge_capacity_mwh: Some(44_000),
        cycles: Some(181),
        read_at_ms: 1_000,
    });
    assert_eq!(
        super::health_values(&snapshot, 1_000),
        (Some(110), Some(181))
    );
    assert_eq!(
        super::health_values(&snapshot, 1_001 + MAX_AGE_MS),
        (None, None)
    );
    assert_eq!(super::health_values(&snapshot, 999), (None, None));
    snapshot.health.as_mut().unwrap().designed_capacity_mwh = None;
    assert_eq!(super::health_values(&snapshot, 1_000), (None, Some(181)));
    snapshot.health.as_mut().unwrap().cycles = Some(0);
    assert_eq!(super::health_values(&snapshot, 1_000), (None, None));
    snapshot.health.as_mut().unwrap().designed_capacity_mwh = Some(40_000);
    snapshot.health.as_mut().unwrap().cycles = Some(u32::MAX);
    assert_eq!(super::health_values(&snapshot, 1_000), (Some(110), None));
}

#[test]
fn health_shades_keep_approved_bands_and_reference_anchors() {
    use super::{health_color, health_segments};
    assert_eq!(health_color(10), 0xDA0000FF);
    assert_eq!(health_color(50), 0xCE9700FF);
    assert_eq!(health_color(100), 0x0060CEFF);
    for percent in 0..=100 {
        let color = health_color(percent);
        assert_eq!(color & 0xFF, 0xFF);
        match percent {
            0..=20 => assert_eq!(color & 0x00FFFF00, 0),
            21..=80 => {
                assert_eq!(color & 0x0000FF00, 0);
                assert!(color >> 24 > (color >> 16) & 0xFF);
                assert!((color >> 16) & 0xFF > 0);
            }
            _ => {
                assert_eq!(color >> 24, 0);
                assert!((color >> 8) & 0xFF > (color >> 16) & 0xFF);
            }
        }
        if ![0, 21, 81].contains(&percent) {
            assert!(color >= health_color(percent - 1));
        }
    }
    assert_ne!(health_color(0), health_color(20));
    assert_ne!(health_color(21), health_color(80));
    assert_ne!(health_color(81), health_color(100));
    assert_eq!(health_segments(0), 0);
    assert_eq!(health_segments(10), 4);
    assert_eq!(health_segments(50), 19);
    assert_eq!(health_segments(100), 37);
    assert_eq!(health_segments(120), 37);
}

#[test]
fn graph_columns_align_bars_labels_and_nearest_hit_regions() {
    for count in 1..=7 {
        let plot = 714.0;
        let bar = 35.0;
        let mut previous_right = 0.0;
        for index in 0..count {
            let (center, left, right) = super::graph_column(plot, bar, count, index);
            assert!((left - previous_right).abs() < 0.001);
            assert!(left <= center && center <= right);
            if index == 0 && count > 1 {
                assert_eq!(center, bar / 2.0);
            }
            if index == count - 1 && count > 1 {
                assert_eq!(center, plot - bar / 2.0);
            }
            previous_right = right;
        }
        assert_eq!(previous_right, plot);
    }
    assert_eq!(super::full_weekday("2026-12-02"), "wednesday");
    assert_eq!(super::full_weekday("invalid"), "—");
}

fn home_snapshot() -> super::StatusSnapshot {
    serde_json::from_value(serde_json::json!({
            "protocol_version": winbattery_core::ipc::PROTOCOL_VERSION, "service_version": "test", "provider": "fixture",
            "state": {"mode":"inhibit","percent":80,"percent_known":true,"ac_online":true,"charging":false,"discharging":false,"charge_rate_mw":0,"remaining_mwh":48000,"full_charge_mwh":60000,"windows_code":2,"bios":null,"read_at_ms":1000000},
            "band_stop":80,"band_resume":75,"policy":"always","effective":"enforce",
            "conflict":{"state":"clear"},"bios_features":[],"last_error":null,"updated_at_ms":1000000,
            "charging":{"flow":"held","confidence":"high","evidence":[],"trend_percent_per_hour":0.0,"window_ms":180000,"contradicted":false,"trend_gap":false,"windows_code":2,"at_ms":1000000}
        })).unwrap()
}

#[test]
fn settings_does_not_report_enforcement_when_provider_is_blocked() {
    let mut status = home_snapshot();
    status.updated_at_ms = winbattery_core::now_ms();
    status.state.as_mut().unwrap().read_at_ms = status.updated_at_ms;
    status.charge_support = winbattery_core::provider::ChargeSupport {
        state: winbattery_core::provider::SupportState::Supported,
        reported_at_ms: status.updated_at_ms,
    };
    assert_eq!(super::effective_name(&status), "Enforcing");
    status.conflict = super::ConflictState::OverrideSuspected {
        since_ms: status.updated_at_ms,
        percent: 82,
    };
    assert_eq!(super::effective_name(&status), "Paused");
    assert!(super::bios_controls::restore_block(Some(&status)).is_some());
    status.conflict = super::ConflictState::Clear;
    status.provider_error = Some("unconfirmed write".into());
    assert_ne!(super::effective_name(&status), "Enforcing");
}

#[test]
fn home_enforcement_claim_requires_writable_confirmed_state() {
    let mut snapshot = home_snapshot();
    assert_eq!(super::home_status_label(&snapshot, 1000000), "Charged");
    snapshot.provider_error = Some("read-back unavailable".into());
    assert_eq!(super::home_status_label(&snapshot, 1000000), "Monitoring");
    assert!(!super::band_change_allowed(Some(&snapshot), false, 1000000));
    snapshot.provider_error = None;
    snapshot.conflict = winbattery_core::conflict::ConflictState::Degraded {
        since_ms: 999000,
        reason: winbattery_core::conflict::DegradedReason::WriteRejected,
    };
    assert_eq!(super::home_status_label(&snapshot, 1000000), "Degraded");
    snapshot.conflict = winbattery_core::conflict::ConflictState::Clear;
    snapshot.state.as_mut().unwrap().mode = winbattery_core::charge::ChargeMode::Auto;
    assert_eq!(super::home_status_label(&snapshot, 1000000), "Not charging");
    assert!(!super::band_change_allowed(Some(&snapshot), false, 1020000));
    assert!(!super::band_change_allowed(None, false, 1000000));
    assert!(!super::band_change_allowed(Some(&snapshot), true, 1000000));
}

#[test]
fn home_unknown_and_stale_are_not_success() {
    use super::{ChargeFlow, home_charge_label};
    assert_eq!(
        home_charge_label(None, 80, true, false, ChargeFlow::Held, false),
        "Unknown"
    );
    assert_eq!(
        home_charge_label(Some(80), 80, false, false, ChargeFlow::Held, false),
        "Unknown"
    );
    assert_eq!(
        home_charge_label(Some(84), 80, true, false, ChargeFlow::Charging, true),
        "Still charging"
    );
    assert_eq!(
        home_charge_label(Some(80), 80, true, true, ChargeFlow::Held, false),
        "Monitoring"
    );
    assert_eq!(
        home_charge_label(Some(80), 80, true, false, ChargeFlow::Held, false),
        "Charged"
    );
    assert_eq!(
        home_charge_label(Some(100), 80, true, false, ChargeFlow::Held, false),
        "Charged over limit"
    );
    assert_eq!(
        home_charge_label(Some(50), 80, true, false, ChargeFlow::Charging, false),
        "Charging"
    );
}
use super::palette;

#[test]
fn home_muted_text_meets_contrast_on_each_surface() {
    fn relative_luminance(color: u32) -> f64 {
        let linear = |shift: u32| {
            let channel = ((color >> shift) & 0xFF) as f64 / 255.0;
            if channel <= 0.04045 {
                channel / 12.92
            } else {
                ((channel + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(24) + 0.7152 * linear(16) + 0.0722 * linear(8)
    }

    for dark in [false, true] {
        let p = super::home_palette(palette(dark));
        assert_eq!(p.muted & 0xFF, 0xFF);
        for (role, background) in [
            ("window", p.bg),
            ("card", p.surface),
            ("hover", p.surface_hover),
            ("pressed", if dark { p.border } else { p.surface_hover }),
        ] {
            assert_eq!(background & 0xFF, 0xFF);
            let foreground = relative_luminance(p.muted);
            let background = relative_luminance(background);
            let ratio = (foreground.max(background) + 0.05) / (foreground.min(background) + 0.05);
            assert!(ratio >= 4.5, "dark={dark} {role}: {ratio:.6}:1");
        }
    }
}

#[test]
fn rate_points_preserve_negative_values_and_break_gaps() {
    use super::{RateSeries, rate_segments};
    use winbattery_core::rate::RatePoint;
    let mut series = RateSeries {
        step_ms: 5000,
        window_ms: 900000,
        points: vec![
            RatePoint {
                at_ms: 1000000,
                percent_per_hour: -8.0,
            },
            RatePoint {
                at_ms: 1005000,
                percent_per_hour: -7.0,
            },
            RatePoint {
                at_ms: 1050000,
                percent_per_hour: 62.8,
            },
        ],
    };
    let segments = rate_segments(&series, 1050000);
    assert_eq!(segments.len(), 2);
    assert_eq!(segments[0][0].1, -8.0);
    assert_eq!(segments[1][0].1, 62.8);
    assert!(segments[0][1].0 < segments[1][0].0);
    assert!(rate_segments(&series, 1100000).is_empty());
    assert!(rate_segments(&series, 1040000).is_empty());
    series.points[1].percent_per_hour = f32::NAN;
    assert!(
        rate_segments(&series, 1050000)
            .iter()
            .flatten()
            .all(|(_, value)| value.is_finite())
    );
}

#[test]
fn charging_chart_requires_current_matching_charging_flow() {
    use winbattery_core::rate::RatePoint;
    let mut status = home_snapshot();
    status.rate = super::RateSeries {
        step_ms: 5_000,
        window_ms: 900_000,
        points: vec![
            RatePoint {
                at_ms: 995_000,
                percent_per_hour: 12.0,
            },
            RatePoint {
                at_ms: 1_000_000,
                percent_per_hour: 12.0,
            },
        ],
    };
    for flow in [
        super::ChargeFlow::Held,
        super::ChargeFlow::Discharging,
        super::ChargeFlow::Idle,
        super::ChargeFlow::Unknown,
    ] {
        status.charging.flow = flow;
        assert_eq!(
            super::charging_rate_empty_state(&status, 1_000_000),
            "no charge detected"
        );
        assert!(
            super::charging_rate_segments(&status, 1_000_000).is_empty(),
            "{flow:?}"
        );
    }
    status.charging.flow = super::ChargeFlow::Charging;
    status.state.as_mut().unwrap().charging = false;
    assert_eq!(
        super::charging_rate_empty_state(&status, 1_000_000),
        "Analyzing Data"
    );
    assert_eq!(super::charging_rate_segments(&status, 1_000_000).len(), 1);
    status.charging.at_ms -= 1;
    assert_eq!(
        super::charging_rate_empty_state(&status, 1_000_000),
        "Rate unavailable"
    );
    assert!(super::charging_rate_segments(&status, 1_000_000).is_empty());
    status.charging.at_ms += 1;
    assert!(super::charging_rate_segments(&status, 1_015_001).is_empty());
    assert!(super::charging_rate_segments(&status, 999_999).is_empty());
    status.last_error = Some("Fixture read failure".into());
    assert!(super::charging_rate_segments(&status, 1_000_000).is_empty());
}

#[test]
fn charging_chart_does_not_expose_isolated_points_as_a_plot() {
    use winbattery_core::rate::RatePoint;
    let mut status = home_snapshot();
    status.charging.flow = super::ChargeFlow::Charging;
    status.rate = super::RateSeries {
        step_ms: 5_000,
        window_ms: 900_000,
        points: vec![RatePoint {
            at_ms: 1_000_000,
            percent_per_hour: 12.0,
        }],
    };
    assert!(super::charging_rate_segments(&status, 1_000_000).is_empty());
    assert_eq!(
        super::charging_rate_empty_state(&status, 1_000_000),
        "Analyzing Data"
    );
    status.rate.points.insert(
        0,
        RatePoint {
            at_ms: 980_000,
            percent_per_hour: 10.0,
        },
    );
    assert!(super::charging_rate_segments(&status, 1_000_000).is_empty());
    assert_eq!(
        super::charging_rate_empty_state(&status, 1_000_000),
        "Analyzing Data"
    );
    status.rate.points[0].at_ms = 995_000;
    assert_eq!(
        super::charging_rate_segments(&status, 1_000_000)[0].len(),
        2
    );
}

#[test]
fn health_gauge_fits_short_wide_notice_row() {
    let m = super::Metrics::new(1920.0, 472.0);
    let footer_height = 32.8;
    let (width, height) = super::health_gauge_size(&m, footer_height);
    let available = m.card_height - (m.card_pad() + 1.0) * 2.0 - m.body_gap() - footer_height;
    assert!(height <= available, "gauge {height} exceeds {available}");
    assert!(width <= m.health_width - (m.card_pad() + 1.0) * 2.0);
    assert!((height / width - 178.799 / 342.0).abs() < 0.0001);
}

#[test]
fn home_density_respects_both_dimensions() {
    let compact = super::Metrics::new(980.0, 560.0);
    let tall = super::Metrics::new(980.0, 1024.0);

    assert_eq!(tall.card_height, 267.0);
    assert!((compact.card_height - 241.84).abs() < 0.05);
    assert!(compact.display_size() <= tall.display_size());
    let short = super::Metrics::new(1920.0, 560.0);
    assert!(short.card_height * 2.0 + 12.0 + 20.0 <= 560.01);
    assert!(short.card_height < super::Metrics::new(1920.0, 1024.0).card_height);
    for width in [1213.0, 1214.0, 1215.0] {
        let m = super::Metrics::new(width, 760.0);
        assert!(
            m.content >= 874.0,
            "expanded sidebar must leave the compact content width"
        );
    }
}

#[test]
fn responsive_metrics_follow_the_window() {
    let reference = super::Metrics::new(1920.0, 1024.0);
    assert_eq!(
        (
            reference.sidebar,
            reference.content,
            reference.health_width,
            reference.gap,
            reference.card_height,
        ),
        (320.0, 1580.0, 380.0, 12.0, 394.4)
    );
    assert!((reference.rate_chart - 316.2).abs() < 0.001);
    assert!((reference.graph_chart - 291.4).abs() < 0.001);
    assert!((reference.lower_card_width() - 530.0).abs() < 0.001);
    assert!((reference.app_usage_width() - 496.0).abs() < 0.001);

    let laptop = super::Metrics::new(1366.0, 768.0);
    assert!(!laptop.rail);
    assert!(laptop.content >= 874.0);
    assert!(laptop.card_height > super::Metrics::new(980.0, 560.0).card_height);
    assert!(laptop.card_height < reference.card_height);
    assert!(
        laptop.card_height * 2.0 + laptop.gap + laptop.gutter * 2.0 <= 768.0,
        "the two rows must fit the height they were measured from"
    );

    let compact = super::Metrics::new(980.0, 560.0);
    assert_eq!(
        (
            compact.sidebar,
            compact.content,
            compact.health_width,
            compact.gap,
        ),
        (86.0, 874.0, 177.35, 6.0)
    );
    assert!((compact.card_height - 241.84).abs() < 0.05);
    assert!(compact.rail);
    assert!((compact.lower_card_width() - 293.6118).abs() < 0.001);

    for width in [820.0, 900.0, 980.0, 1280.0, 1366.0, 1536.0, 1920.0] {
        let metrics = super::Metrics::new(width, 760.0);
        assert!(
            metrics.content + metrics.sidebar + metrics.gutter * 2.0 <= width,
            "content must not force a horizontal overflow at {width}"
        );
        assert!(metrics.lower_card_width() > 0.0);
        assert!(metrics.rate_chart < metrics.card_height);
        assert!(metrics.graph_chart < metrics.card_height);
    }
    assert_eq!(super::weekday("2026-12-04"), "Fri");
    assert_eq!(super::weekday("not a date"), "—");
}

#[test]
fn wide_short_client_keeps_the_two_row_home() {
    let wide_short = super::Metrics::new(1350.4, 554.4);
    assert!(!wide_short.stacked);
    assert!(wide_short.content >= 874.0);
    assert!(
        wide_short.card_height * 2.0
            + wide_short.caption_height
            + wide_short.gutter * 2.0
            + wide_short.gap
            <= 554.41
    );

    assert!(super::Metrics::new(900.0, 900.0).stacked);
    assert!(super::Metrics::new(844.0, 346.5).stacked);
}

#[test]
fn caption_scales_with_the_window() {
    let reference = super::Metrics::new(1920.0, 1024.0);
    assert_eq!(
        (
            reference.caption_height,
            reference.caption_button,
            reference.caption_glyph,
            reference.caption_pad,
            reference.caption_gap,
        ),
        (62.0, 38.0, 18.0, 12.0, 10.0)
    );

    let compact = super::Metrics::new(980.0, 560.0);
    assert!(compact.caption_height < reference.caption_height);
    assert!(compact.caption_button < reference.caption_button);
    assert!(compact.caption_glyph < reference.caption_glyph);
    assert!(compact.caption_pad < reference.caption_pad);
    assert!((compact.caption_button - 32.16).abs() < 0.05);
    let laptop = super::Metrics::new(1366.0, 768.0);
    assert!(laptop.caption_button > compact.caption_button);
    assert!(laptop.caption_button < reference.caption_button);

    let used =
        compact.card_height * 2.0 + compact.caption_height + compact.gap + compact.gutter * 2.0;
    assert!(used <= 560.01, "rows use {used} of 560");
}

#[test]
fn rate_hover_snaps_only_to_a_measured_point() {
    use super::nearest_rate_point;
    let points = [(0.0, -8.0), (0.5, 62.8), (0.75, 1.0)];
    assert_eq!(nearest_rate_point(&points, 0.48), Some((0.5, 62.8)));
    assert_eq!(nearest_rate_point(&points, 0.51), Some((0.5, 62.8)));
    assert_eq!(nearest_rate_point(&points, 0.64), None);
    assert_eq!(nearest_rate_point(&points, f32::NAN), None);
    assert_eq!(nearest_rate_point(&[(0.5, f32::NAN)], 0.5), None);
    assert_eq!(nearest_rate_point(&[], 0.5), None);
}

#[test]
fn graph_hover_keeps_the_measured_bars_and_dims_only_siblings() {
    use super::graph_bar_color;
    let accent = 0x0060CEFF;
    let dim = 0x0060CE0D;
    for known in [false, true] {
        for hovered in [None, Some(1), Some(2)] {
            for index in 0..3 {
                let want = if known && hovered.is_none_or(|active| active == index) {
                    accent
                } else {
                    dim
                };
                assert_eq!(
                    graph_bar_color(accent, known, hovered, index),
                    want,
                    "known={known} hovered={hovered:?} index={index}"
                );
            }
        }
    }
}

#[test]
fn hover_pills_stay_inside_the_card() {
    use super::clamped_pill_left;
    assert_eq!(clamped_pill_left(40.0, 120.0, 315.0), 0.0);
    assert_eq!(clamped_pill_left(160.0, 120.0, 315.0), 100.0);
    assert_eq!(clamped_pill_left(300.0, 120.0, 315.0), 195.0);
    assert_eq!(clamped_pill_left(50.0, 120.0, 80.0), 0.0);
}

#[test]
fn the_scroll_thumb_is_grey_at_a_third_opacity() {
    use super::scroll_thumb_color;
    assert_eq!(scroll_thumb_color(0x838383FF), 0x83838359);
    assert_eq!(scroll_thumb_color(0x112233FF), 0x11223359);
    assert_eq!(scroll_thumb_color(0x838383FF) & 0xFF, 0x59);
}

#[test]
fn page_and_cards_are_fully_opaque() {
    for dark in [false, true] {
        let p = palette(dark);
        let mode = if dark { "dark" } else { "light" };
        for (name, color) in [
            ("bg", p.bg),
            ("surface", p.surface),
            ("surface_hover", p.surface_hover),
        ] {
            assert_eq!(
                color & 0xFF,
                0xFF,
                "{name} must be opaque in {mode} mode: got #{color:08X}"
            );
        }
    }
}
