use serde::{Deserialize, Serialize};

use crate::appusage::AppUsage;
use crate::bios::{BiosFeature, BiosInventory};
use crate::charge::ChargeState;
use crate::charging::ChargingReport;
use crate::conflict::{ConflictResolution, ConflictState};
use crate::energy::EnergyTelemetry;
use crate::error_codes::DiagnosticCode;
use crate::health::HealthTelemetry;
use crate::history::DayBucket;
use crate::policy::{BiosPolicy, EffectiveMode};
use crate::rate::RateSeries;

pub const PIPE_NAME: &str = r"\\.\pipe\WinBattery";
pub const PROTOCOL_VERSION: u32 = 8;

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BiosPassword(String);

impl BiosPassword {
    pub const MAX_BYTES: usize = 1024;

    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn valid(&self) -> bool {
        !self.0.is_empty()
            && self.0.len() <= Self::MAX_BYTES
            && !self.0.chars().any(char::is_control)
    }
}

impl Drop for BiosPassword {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.0);
    }
}

impl std::fmt::Debug for BiosPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[redacted]")
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Ping,
    GetStatus,
    GetDiagnostics,
    SetTelemetryCollection {
        enabled: bool,
    },
    SetBand {
        stop: u8,
    },
    SetPolicy {
        policy: BiosPolicy,
    },
    ResolveConflict {
        resolution: ConflictResolution,
    },
    RestoreAuto,
    ApplyOnce,
    AuthenticateBios {
        password: BiosPassword,
    },
    SetBiosSetting {
        id: String,
        expected_current: String,
        value: String,
    },
    /// The service chooses the destination; the client never supplies a path.
    ExportDiagnostics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Pong,
    Status(Box<StatusSnapshot>),
    Diagnostics(Box<DiagnosticsSnapshot>),
    TelemetryCollection {
        state: TelemetryCollection,
        error: Option<String>,
    },
    Ok,
    Mutation(MutationOutcome),
    Exported {
        path: String,
    },
    Error {
        message: String,
        #[serde(default)]
        code: Option<DiagnosticCode>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub protocol_version: u32,
    pub service_version: String,
    pub provider: Option<String>,
    #[serde(default)]
    pub charge_support: crate::provider::ChargeSupport,
    pub state: Option<ChargeState>,
    pub band_stop: u8,
    pub band_resume: u8,
    pub policy: BiosPolicy,
    pub effective: EffectiveMode,
    pub conflict: ConflictState,
    pub bios_features: Vec<BiosFeature>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_error_code: Option<DiagnosticCode>,
    #[serde(default)]
    pub provider_error_code: Option<DiagnosticCode>,
    #[serde(default)]
    pub inventory_error_code: Option<DiagnosticCode>,
    #[serde(default)]
    pub bios_controls: Vec<crate::bios::BiosControl>,
    #[serde(default)]
    pub bios_authentication: crate::bios::BiosAuthentication,
    #[serde(default)]
    pub bios_captured_at_ms: u64,
    #[serde(default)]
    pub inventory_error: Option<String>,
    #[serde(default)]
    pub provider_error: Option<String>,
    /// What the service can prove about charging, separate from what the
    /// firmware was asked to do.
    #[serde(default)]
    pub charging: ChargingReport,
    /// The measured rate over the last quarter of an hour, one point per step.
    #[serde(default)]
    pub rate: RateSeries,
    /// One row per local day ending today, oldest first. A row with zero
    /// samples is a day the service did not record, not a day at zero.
    #[serde(default)]
    pub history: Vec<DayBucket>,
    /// What the service can vouch for about its own daily record.
    #[serde(default)]
    pub record: RecordStatus,
    /// Optional pack-health evidence with its own sampling time and freshness bound.
    #[serde(default)]
    pub health: Option<HealthTelemetry>,
    /// Estimated top apps by battery usage: measured CPU time attributed
    /// against measured discharge. Always an estimate, never measured energy.
    #[serde(default)]
    pub app_usage: AppUsage,
    #[serde(default)]
    pub energy: Option<EnergyTelemetry>,
    #[serde(default)]
    pub telemetry_collection: Option<TelemetryCollection>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TelemetryCollection {
    pub runtime: Option<String>,
    pub startup: Option<String>,
    pub measured_at_ms: u64,
    pub error: Option<String>,
}

impl TelemetryCollection {
    pub fn current(&self, now_ms: u64) -> bool {
        self.error.is_none()
            && self.runtime.is_some()
            && self.startup.is_some()
            && self.measured_at_ms > 0
            && self.measured_at_ms <= now_ms
            && now_ms - self.measured_at_ms <= 15_000
    }

    pub fn matches(&self, enabled: bool, now_ms: u64) -> bool {
        self.current(now_ms)
            && self.runtime.as_deref() == Some(if enabled { "Running" } else { "Stopped" })
            && self.startup.as_deref() == Some(if enabled { "Automatic" } else { "Disabled" })
    }
}

#[cfg(test)]
mod telemetry_tests {
    use super::*;

    #[test]
    fn telemetry_requires_fresh_complete_readback_not_just_startup_or_runtime() {
        let mut state = TelemetryCollection {
            runtime: Some("Running".into()),
            startup: Some("Automatic".into()),
            measured_at_ms: 100,
            error: None,
        };
        assert!(state.matches(true, 100));
        assert!(!state.matches(false, 100));
        for runtime in ["Stopped", "Starting", "Stopping", "Paused", "Unknown"] {
            state.runtime = Some(runtime.into());
            assert!(!state.matches(true, 100));
        }
        state.runtime = Some("Stopped".into());
        state.startup = Some("Disabled".into());
        assert!(state.matches(false, 100));
        assert!(!state.current(99));
        assert!(!state.current(15_101));
        state.error = Some("access denied".into());
        assert!(!state.current(100));
        state.error = None;
        state.runtime = None;
        assert!(!state.current(100));
        let legacy: TelemetryCollection = Default::default();
        assert!(!legacy.current(0));
    }
}

impl StatusSnapshot {
    /// Active diagnostics derived from typed service evidence, never message text.
    pub fn diagnostic_codes(&self, now_ms: u64) -> Vec<DiagnosticCode> {
        use crate::conflict::DegradedReason;
        let mut codes = Vec::new();
        if let Some(code) = self.last_error_code {
            codes.push(code);
        }
        if let Some(code) = self.provider_error_code {
            codes.push(code);
        }
        if let Some(code) = self.inventory_error_code {
            codes.push(code);
        }
        if !self.reading_is_current(now_ms) && self.last_error.is_none() {
            codes.push(DiagnosticCode::StaleTelemetry);
        }
        if let ConflictState::Degraded { reason, .. } = self.conflict {
            codes.push(match reason {
                DegradedReason::WriteRejected => DiagnosticCode::WriteMismatch,
                DegradedReason::BiosOverride => DiagnosticCode::BiosOverride,
            });
        }
        if self.record.incident_at_ms > 0 || self.record.state == RecordState::Modified {
            codes.push(DiagnosticCode::HistoryModified);
        }
        if self.record.state == RecordState::Unreadable {
            codes.push(DiagnosticCode::HistoryUnreadable);
        }
        let mut seen = std::collections::HashSet::new();
        codes.retain(|code| seen.insert(*code));
        codes
    }

    /// Whether error-free battery evidence is present and at most fifteen seconds old.
    pub fn reading_is_current(&self, now_ms: u64) -> bool {
        self.last_error.is_none()
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.read_at_ms == self.updated_at_ms)
            && self.updated_at_ms > 0
            && self.updated_at_ms <= now_ms
            && now_ms - self.updated_at_ms <= crate::charging::GAP_MS
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MutationStep {
    NotAttempted,
    Succeeded,
    Failed,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutationOutcome {
    #[serde(default)]
    pub code: Option<DiagnosticCode>,
    #[serde(default)]
    pub completed: bool,
    pub persistence: MutationStep,
    pub firmware: MutationStep,
    pub read_back: MutationStep,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordState {
    /// No record file yet: the service has not saved an hour of data.
    #[default]
    Absent,
    /// The bytes match the seal the service wrote.
    Sealed,
    /// The bytes and the seal disagree: the record was edited after it was written.
    Modified,
    /// A file exists but its seal cannot be read.
    Unreadable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RecordStatus {
    pub state: RecordState,
    pub seq: u64,
    pub saved_at_ms: u64,
    /// When an earlier record failed its seal. Carried inside the record, so a
    /// tampered day is remembered after the service recovers from it.
    #[serde(default)]
    pub incident_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictEventRecord {
    pub at_ms: u64,
    pub kind: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsSnapshot {
    pub status: StatusSnapshot,
    pub inventory: Option<BiosInventory>,
    pub conflict_events: Vec<ConflictEventRecord>,
    pub provider_quirks: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bios_password_is_redacted_and_validated() {
        let password = BiosPassword::new("hunter2".into());
        assert_eq!(format!("{password:?}"), "[redacted]");
        assert!(password.valid());
        assert!(!BiosPassword::new(String::new()).valid());
        assert!(!BiosPassword::new("a\nb".into()).valid());
        assert!(!BiosPassword::new("x".repeat(1025)).valid());
    }

    #[test]
    fn authenticate_request_serializes_password_but_never_logs_it() {
        let request = Request::AuthenticateBios {
            password: BiosPassword::new("hunter2".into()),
        };
        let json = serde_json::to_string(&request).unwrap();
        assert!(json.contains("authenticate_bios"));
        let back: Request = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, Request::AuthenticateBios { .. }));
        assert!(!format!("{request:?}").contains("hunter2"));
    }
}
