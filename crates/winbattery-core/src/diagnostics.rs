use serde::{Deserialize, Serialize};

use crate::bios::BiosInventory;
use crate::ipc::{ConflictEventRecord, DiagnosticsSnapshot, StatusSnapshot};

/// Redact the tail of an identifier while keeping enough to correlate logs.
pub fn redact_identifier(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let tail: String = trimmed
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("***{tail}")
}

/// Build a diagnostics bundle with identity fields redacted.
pub fn redacted_bundle(
    status: StatusSnapshot,
    inventory: Option<BiosInventory>,
    conflict_events: Vec<ConflictEventRecord>,
    provider_quirks: Vec<String>,
) -> DiagnosticsSnapshot {
    let inventory = inventory.map(|mut inv| {
        inv.sku = redact_identifier(&inv.sku);
        inv.model = redact_identifier(&inv.model);
        inv
    });
    DiagnosticsSnapshot {
        status,
        inventory,
        conflict_events,
        provider_quirks,
    }
}

/// A small, stable envelope for writing diagnostics to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsExport {
    pub app: String,
    pub version: String,
    pub generated_at_ms: u64,
    pub bundle: DiagnosticsSnapshot,
}

impl DiagnosticsExport {
    pub fn new(version: impl Into<String>, bundle: DiagnosticsSnapshot) -> Self {
        Self {
            app: "WinBattery".to_string(),
            version: version.into(),
            generated_at_ms: crate::now_ms(),
            bundle,
        }
    }
}
