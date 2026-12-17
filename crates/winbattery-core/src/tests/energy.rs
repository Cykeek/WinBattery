use super::*;

#[test]
fn channel_intervals_round_trip_and_missing_or_zero_is_invalid() {
    let value = serde_json::json!({
        "source": "Windows Energy Meter",
        "unit": "mWh / W",
        "measured_at_ms": 100,
        "channels": [
            {"name": "a", "coverage": "test", "interval_ms": 1,
             "energy_mwh": 0.001, "average_watts": 3.6},
            {"name": "b", "coverage": "test", "interval_ms": 2,
             "energy_mwh": 0.001, "average_watts": 1.8}
        ]
    });
    let telemetry: EnergyTelemetry = serde_json::from_value(value.clone()).unwrap();
    assert!(telemetry.valid());
    for bad in [f64::NAN, f64::INFINITY, -1.0] {
        let mut invalid = telemetry.clone();
        invalid.channels[0].energy_mwh = bad;
        assert!(!invalid.valid());
        invalid = telemetry.clone();
        invalid.channels[0].average_watts = bad;
        assert!(!invalid.valid());
    }
    assert_eq!(serde_json::to_value(telemetry).unwrap(), value);
    for interval in [None, Some(serde_json::json!(0))] {
        let mut invalid = value.clone();
        let channel = invalid["channels"][0].as_object_mut().unwrap();
        channel.remove("interval_ms");
        if let Some(interval) = interval {
            channel.insert("interval_ms".into(), interval);
        }
        let telemetry: EnergyTelemetry = serde_json::from_value(invalid).unwrap();
        assert!(!telemetry.valid());
    }
}
