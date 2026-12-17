use super::*;

#[test]
fn charge_state_wire_shape_preserves_runtime_and_ignores_extra_fields() {
    let mut state = ChargeState::unknown(20_000);
    state.remaining_seconds = Some(3_600);
    let expected = serde_json::json!({
        "mode": "auto",
        "percent": 0,
        "percent_known": false,
        "ac_online": false,
        "charging": false,
        "discharging": false,
        "charge_rate_mw": null,
        "remaining_seconds": 3_600,
        "remaining_mwh": null,
        "full_charge_mwh": null,
        "windows_code": null,
        "bios": null,
        "read_at_ms": 20_000,
    });
    let mut legacy = expected.clone();
    legacy["retired_metric"] = 25.0.into();
    assert_eq!(
        serde_json::from_value::<ChargeState>(legacy).unwrap(),
        state
    );
    assert_eq!(serde_json::to_value(state).unwrap(), expected);
}
