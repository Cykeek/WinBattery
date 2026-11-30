use serde::{Deserialize, Serialize};

/// One named setting from `root\HP\InstrumentedBIOS`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiosSetting {
    pub name: String,
    pub path: String,
    pub current: String,
    pub possible: Vec<String>,
    pub read_only: bool,
    pub security_level: u32,
    pub display_in_ui: bool,
}

/// A full read-only snapshot of the firmware settings exposed by HP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiosInventory {
    pub model: String,
    pub sku: String,
    pub board: String,
    pub bios_version: String,
    pub settings: Vec<BiosSetting>,
    pub captured_at_ms: u64,
}

impl BiosInventory {
    pub fn find(&self, name: &str) -> Option<&BiosSetting> {
        self.settings
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

    /// Named settings only; the firmware exposes many blank placeholders.
    pub fn named(&self) -> impl Iterator<Item = &BiosSetting> {
        self.settings.iter().filter(|s| !s.name.trim().is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BiosFeatureKind {
    ChargeLimit,
    ChargeStatus,
    DisplayOnly,
    Thermal,
    Security,
    Other,
}

/// A charge-related feature distilled from the raw inventory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiosFeature {
    pub id: String,
    pub name: String,
    pub kind: BiosFeatureKind,
    pub current: String,
    pub possible: Vec<String>,
    pub enabled: bool,
    /// False when the firmware's current value could not be read as on/off.
    /// `enabled` is then not a reliable statement about the feature.
    #[serde(default)]
    pub enabled_known: bool,
    pub status: Option<String>,
    pub read_only: bool,
}
