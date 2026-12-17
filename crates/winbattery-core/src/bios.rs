use serde::{Deserialize, Serialize};

pub const INVENTORY_TTL_MS: u64 = 5 * 60 * 1000;
pub const AUTH_REQUIRED: &str = "BIOS authentication required";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BiosAuthentication {
    #[default]
    Unknown,
    NotRequired,
    Required,
    Authenticated,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiosSetting {
    pub name: String,
    pub path: String,
    pub current: String,
    pub possible: Vec<String>,
    pub read_only: bool,
    pub security_level: u32,
    pub display_in_ui: bool,
    #[serde(default = "unknown_editability")]
    pub edit_block_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiosInventory {
    pub model: String,
    pub sku: String,
    pub board: String,
    pub bios_version: String,
    pub settings: Vec<BiosSetting>,
    pub captured_at_ms: u64,
    #[serde(default)]
    pub authentication: BiosAuthentication,
    #[serde(default = "unknown_editability")]
    pub edit_block_reason: Option<String>,
}

fn unknown_editability() -> Option<String> {
    Some("Firmware editability has not been verified".into())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiosControl {
    pub id: String,
    pub name: String,
    pub current: String,
    pub possible: Vec<String>,
    pub blocked_reason: Option<String>,
    pub recommendation: Option<VerifiedRecommendation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedRecommendation {
    pub value: String,
    pub applicability: String,
    pub rationale: String,
    pub evidence: String,
}

impl BiosSetting {
    pub fn id(&self) -> String {
        use std::fmt::Write;
        let mut id = String::from("hp-enum-");
        for byte in self.name.as_bytes() {
            write!(id, "{byte:02x}").expect("writing a String cannot fail");
        }
        id
    }

    pub fn validate_edit(&self, expected_current: &str, value: &str) -> Result<(), String> {
        if !crate::classify::is_battery_related(&self.name) {
            return Err("Only recognized battery-related BIOS settings may be changed".into());
        }
        if let Some(reason) = &self.edit_block_reason {
            return Err(reason.clone());
        }
        if self.read_only || self.security_level != 0 || !self.display_in_ui {
            return Err("Setting is read-only, protected, or hidden".into());
        }
        if self.current.is_empty() || self.current != expected_current {
            return Err(
                "Setting changed or is unreadable; wait for the next status update before editing"
                    .into(),
            );
        }
        if value.is_empty() || value.len() > 1024 || !self.possible.iter().any(|v| v == value) {
            return Err("Value is not one of the firmware's enumerated choices".into());
        }
        Ok(())
    }
}

impl BiosInventory {
    fn edit_block(&self) -> Option<String> {
        self.edit_block_reason
            .clone()
            .or_else(|| match self.authentication {
                BiosAuthentication::Required => Some(AUTH_REQUIRED.into()),
                BiosAuthentication::Unknown => Some("BIOS authentication unknown".into()),
                BiosAuthentication::Authenticated | BiosAuthentication::NotRequired => None,
            })
    }

    pub fn authentication_target(&self) -> Option<&BiosSetting> {
        if self.authentication != BiosAuthentication::Required || self.edit_block_reason.is_some() {
            return None;
        }
        self.named().find(|s| {
            s.validate_edit(&s.current, &s.current).is_ok()
                && self
                    .named()
                    .filter(|other| other.name.eq_ignore_ascii_case(&s.name))
                    .count()
                    == 1
        })
    }

    pub fn controls(&self) -> Vec<BiosControl> {
        self.named()
            .filter(|s| s.display_in_ui && crate::classify::is_battery_related(&s.name))
            .map(|s| BiosControl {
                id: s.id(),
                name: s.name.clone(),
                current: s.current.clone(),
                possible: s.possible.clone(),
                blocked_reason: s
                    .validate_edit(&s.current, &s.current)
                    .err()
                    .or_else(|| self.edit_block()),
                recommendation: None,
            })
            .collect()
    }

    pub fn resolve_edit(
        &self,
        id: &str,
        expected_current: &str,
        value: &str,
    ) -> Result<&BiosSetting, String> {
        if let Some(reason) = self.edit_block() {
            return Err(reason);
        }
        let mut matches = self.named().filter(|s| s.id() == id);
        let setting = matches.next().ok_or("Unknown BIOS setting ID")?;
        if matches.next().is_some() {
            return Err("Ambiguous BIOS setting ID".into());
        }
        setting.validate_edit(expected_current, value)?;
        Ok(setting)
    }

    pub fn find(&self, name: &str) -> Option<&BiosSetting> {
        self.settings
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    }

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiosFeature {
    pub id: String,
    pub name: String,
    pub kind: BiosFeatureKind,
    pub current: String,
    pub possible: Vec<String>,
    pub enabled: bool,

    #[serde(default)]
    pub enabled_known: bool,
    pub status: Option<String>,
    pub read_only: bool,
}

#[cfg(test)]
#[path = "tests/bios.rs"]
mod tests;
