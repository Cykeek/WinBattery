use serde::{Deserialize, Serialize};

pub const MAX_AGE_MS: u64 = 10 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthTelemetry {
    pub designed_capacity_mwh: Option<u32>,
    pub full_charge_capacity_mwh: Option<u32>,
    pub cycles: Option<u32>,
    pub read_at_ms: u64,
}

impl HealthTelemetry {
    pub fn percent(&self) -> Option<f64> {
        let design = self
            .designed_capacity_mwh
            .filter(|value| (1..u32::MAX).contains(value))?;
        let full = self
            .full_charge_capacity_mwh
            .filter(|value| (1..u32::MAX).contains(value))?;
        Some(f64::from(full) * 100.0 / f64::from(design))
    }

    pub fn is_current(&self, now_ms: u64) -> bool {
        self.read_at_ms > 0 && self.read_at_ms <= now_ms && now_ms - self.read_at_ms <= MAX_AGE_MS
    }
}

#[cfg(test)]
#[path = "tests/health.rs"]
mod tests;
