use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnergyTelemetry {
    pub source: String,
    pub unit: String,
    pub measured_at_ms: u64,
    pub channels: Vec<EnergyChannel>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnergyChannel {
    pub name: String,
    pub coverage: String,
    #[serde(default)]
    pub interval_ms: u64,
    pub energy_mwh: f64,
    pub average_watts: f64,
}

impl EnergyTelemetry {
    pub fn valid(&self) -> bool {
        !self.source.is_empty()
            && self.unit == "mWh / W"
            && !self.channels.is_empty()
            && self.channels.iter().all(EnergyChannel::valid)
    }
}

impl EnergyChannel {
    fn valid(&self) -> bool {
        !self.name.is_empty()
            && !self.coverage.is_empty()
            && self.interval_ms > 0
            && self.energy_mwh.is_finite()
            && self.energy_mwh >= 0.0
            && self.average_watts.is_finite()
            && self.average_watts >= 0.0
    }
}

#[cfg(test)]
mod tests {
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
}
