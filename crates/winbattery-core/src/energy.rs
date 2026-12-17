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
#[path = "tests/energy.rs"]
mod tests;
