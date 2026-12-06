use serde::{Deserialize, Serialize};

/// Maximum age of optional pack-health evidence, independent of charge-state freshness.
pub const MAX_AGE_MS: u64 = 10 * 60 * 1000;

/// Firmware-reported capacity and cycles for one identified pack, without its identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthTelemetry {
    pub designed_capacity_mwh: Option<u32>,
    pub full_charge_capacity_mwh: Option<u32>,
    pub cycles: Option<u32>,
    pub read_at_ms: u64,
}

impl HealthTelemetry {
    /// Full-charge capacity relative to design capacity, preserving estimates above 100%.
    pub fn percent(&self) -> Option<f64> {
        let design = self
            .designed_capacity_mwh
            .filter(|value| (1..u32::MAX).contains(value))?;
        let full = self
            .full_charge_capacity_mwh
            .filter(|value| (1..u32::MAX).contains(value))?;
        Some(f64::from(full) * 100.0 / f64::from(design))
    }

    /// Whether this sample has a nonzero, nonfuture timestamp within its own age bound.
    pub fn is_current(&self, now_ms: u64) -> bool {
        self.read_at_ms > 0 && self.read_at_ms <= now_ms && now_ms - self.read_at_ms <= MAX_AGE_MS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn telemetry(design: Option<u32>, full: Option<u32>) -> HealthTelemetry {
        HealthTelemetry {
            designed_capacity_mwh: design,
            full_charge_capacity_mwh: full,
            cycles: Some(181),
            read_at_ms: 1_000,
        }
    }

    #[test]
    fn health_ratio_is_full_over_design_without_clamping() {
        assert_eq!(telemetry(Some(40_000), Some(32_000)).percent(), Some(80.0));
        assert_eq!(telemetry(Some(40_000), Some(44_000)).percent(), Some(110.0));
    }

    #[test]
    fn health_ratio_rejects_missing_zero_and_unknown_capacities() {
        for unknown in [None, Some(0), Some(u32::MAX)] {
            assert_eq!(telemetry(unknown, Some(40_000)).percent(), None);
            assert_eq!(telemetry(Some(40_000), unknown).percent(), None);
        }
    }

    #[test]
    fn health_freshness_uses_its_own_nonzero_timestamp() {
        let mut health = telemetry(Some(40_000), Some(32_000));
        assert!(health.is_current(1_000));
        assert!(health.is_current(1_000 + MAX_AGE_MS));
        assert!(!health.is_current(1_001 + MAX_AGE_MS));
        assert!(!health.is_current(999));
        health.read_at_ms = 0;
        assert!(!health.is_current(1));
    }
}
