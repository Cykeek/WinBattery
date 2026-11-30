use serde::{Deserialize, Serialize};

use crate::bios::{BiosFeature, BiosInventory};
use crate::charge::ChargeState;
use crate::charging::ChargingReport;
use crate::conflict::{ConflictResolution, ConflictState};
use crate::policy::{BiosPolicy, EffectiveMode};

pub const PIPE_NAME: &str = r"\\.\pipe\WinBattery";
pub const PROTOCOL_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Ping,
    GetStatus,
    GetDiagnostics,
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
    /// The service chooses the destination; the client never supplies a path.
    ExportDiagnostics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Pong,
    Status(StatusSnapshot),
    Diagnostics(DiagnosticsSnapshot),
    Ok,
    Exported { path: String },
    Error { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub protocol_version: u32,
    pub service_version: String,
    pub provider: Option<String>,
    pub state: Option<ChargeState>,
    pub band_stop: u8,
    pub band_resume: u8,
    pub policy: BiosPolicy,
    pub effective: EffectiveMode,
    pub conflict: ConflictState,
    pub bios_features: Vec<BiosFeature>,
    pub last_error: Option<String>,
    /// What the service can prove about charging, separate from what the
    /// firmware was asked to do.
    #[serde(default)]
    pub charging: ChargingReport,
    pub updated_at_ms: u64,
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
