use std::time::{Duration, Instant};

use gpui::{Div, FontWeight, div, prelude::*, px};
use winbattery_core::ipc::StatusSnapshot;
use winbattery_core::provider::SupportState;

const CLOSE_AFTER: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct Gate {
    blocked: bool,
    shown_at: Option<Instant>,
}

impl Gate {
    pub(crate) fn sync(&mut self, status: Option<&StatusSnapshot>, now_ms: u64) {
        self.blocked = status.is_some_and(|status| {
            let support = status.charge_support;
            crate::client::require_protocol(status.protocol_version).is_ok()
                && support.state == SupportState::Unsupported
                && status.provider.is_none()
                && support.reported_at_ms > 0
                && support.reported_at_ms <= now_ms
                && now_ms - support.reported_at_ms <= 15_000
        });
        if !self.blocked {
            self.shown_at = None;
        }
    }

    pub(crate) fn blocked(&self) -> bool {
        self.blocked
    }

    pub(crate) fn shown(&mut self, now: Instant) -> bool {
        let first = self.blocked && self.shown_at.is_none();
        if first {
            self.shown_at = Some(now);
        }
        first
    }

    pub(crate) fn seconds(&self, now: Instant) -> u64 {
        let remaining = CLOSE_AFTER.saturating_sub(
            self.shown_at
                .map(|at| now.saturating_duration_since(at))
                .unwrap_or_default(),
        );
        remaining.as_secs() + u64::from(remaining.subsec_nanos() > 0)
    }

    pub(crate) fn expired(&self, now: Instant) -> bool {
        self.blocked
            && self
                .shown_at
                .is_some_and(|at| now.saturating_duration_since(at) >= CLOSE_AFTER)
    }
}

pub(crate) fn overlay(width: f32, height: f32, p: crate::Palette, seconds: u64) -> Div {
    div()
        .w(px(width))
        .h(px(height))
        .bg(crate::rgba(p.bg))
        .font_family("Stack Sans Headline")
        .line_height(gpui::relative(1.2))
        .flex()
        .items_center()
        .justify_center()
        .occlude()
        .child(div().w(px((width - 56.0).clamp(0.0, 415.0))).flex().flex_col().gap_4()
            .child(crate::txt("Unsupported device", 18, p.text).font_weight(FontWeight::SEMIBOLD))
            .child(crate::txt("WinBattery has no verified battery charge-control support for this hardware and BIOS. It cannot apply a charge limit on this device.", 12, p.text))
            .child(crate::txt(format!("Closing in {seconds} {}", if seconds == 1 { "second" } else { "seconds" }), 13, p.muted)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use winbattery_core::provider::{ChargeSupport, SupportState};

    fn status(state: SupportState, reported_at_ms: u64) -> StatusSnapshot {
        let mut status: StatusSnapshot = serde_json::from_str(
            r#"{
            "protocol_version":7,"service_version":"test","provider":null,"state":null,
            "band_stop":80,"band_resume":75,"policy":"monitor_only","effective":"monitor",
            "conflict":{"state":"clear"},"bios_features":[],"last_error":null,"updated_at_ms":0
        }"#,
        )
        .unwrap();
        status.charge_support = ChargeSupport {
            state,
            reported_at_ms,
        };
        status
    }

    #[test]
    fn only_explicit_fresh_compatible_unsupported_evidence_blocks() {
        let mut gate = Gate::default();
        gate.sync(Some(&status(SupportState::Unsupported, 100)), 100);
        assert!(gate.blocked());
        for state in [SupportState::Supported, SupportState::Unknown] {
            gate.sync(Some(&status(state, 100)), 100);
            assert!(!gate.blocked());
        }
        for stamp in [0, 101] {
            gate.sync(Some(&status(SupportState::Unsupported, stamp)), 100);
            assert!(!gate.blocked());
        }
        gate.sync(Some(&status(SupportState::Unsupported, 100)), 15_101);
        assert!(!gate.blocked());
        let mut incompatible = status(SupportState::Unsupported, 100);
        incompatible.protocol_version = 0;
        gate.sync(Some(&incompatible), 100);
        assert!(!gate.blocked());
        let legacy = serde_json::from_str::<StatusSnapshot>(
            r#"{
            "protocol_version":7,"service_version":"test","provider":null,"state":null,
            "band_stop":80,"band_resume":75,"policy":"monitor_only","effective":"monitor",
            "conflict":{"state":"clear"},"bios_features":[],"last_error":null,"updated_at_ms":0
        }"#,
        )
        .unwrap()
        .charge_support;
        assert_eq!(legacy.state, SupportState::Unknown);
        let mut contradictory = status(SupportState::Unsupported, 100);
        contradictory.provider = Some("test".into());
        gate.sync(Some(&contradictory), 100);
        assert!(!gate.blocked());
    }

    #[test]
    fn five_seconds_from_first_display_not_reply_or_repeat_polls() {
        let mut gate = Gate::default();
        let now = Instant::now();
        let status = status(SupportState::Unsupported, 100);
        gate.sync(Some(&status), 100);
        assert!(!gate.expired(now + Duration::from_secs(50)));
        gate.shown(now);
        assert_eq!(gate.seconds(now), 5);
        gate.sync(Some(&status), 200);
        gate.shown(now + Duration::from_secs(2));
        assert_eq!(gate.seconds(now + Duration::from_millis(1001)), 4);
        assert_eq!(gate.seconds(now + Duration::from_millis(4999)), 1);
        assert!(!gate.expired(now + Duration::from_millis(4999)));
        assert!(gate.expired(now + Duration::from_secs(5)));
        gate.sync(None, 200);
        assert!(!gate.blocked());
        assert!(!gate.expired(now + Duration::from_secs(10)));
        gate.sync(Some(&status), 200);
        gate.shown(now + Duration::from_secs(10));
        assert!(!gate.expired(now + Duration::from_secs(14)));
        for state in [SupportState::Unknown, SupportState::Supported] {
            gate.sync(Some(&super::tests::status(state, 100)), 200);
            assert!(!gate.blocked());
            assert!(!gate.expired(now + Duration::from_secs(50)));
        }
    }
}
