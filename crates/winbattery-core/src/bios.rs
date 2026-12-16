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
    #[serde(default = "unknown_editability")]
    pub edit_block_reason: Option<String>,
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

    /// Authentication may only re-submit the exact current value. Keep all
    /// inventory and setting constraints other than pending authentication.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn inventory() -> BiosInventory {
        BiosInventory {
            model: "test".into(),
            sku: String::new(),
            board: String::new(),
            bios_version: String::new(),
            captured_at_ms: 0,
            authentication: BiosAuthentication::NotRequired,
            edit_block_reason: None,
            settings: vec![BiosSetting {
                name: "Battery Care".into(),
                path: String::new(),
                current: "Enable".into(),
                possible: vec!["Enable".into(), "Disable".into()],
                read_only: false,
                security_level: 0,
                display_in_ui: true,
                edit_block_reason: None,
            }],
        }
    }

    #[test]
    fn authentication_preserves_metadata_blocks_and_refuses_ambiguous_targets() {
        let mut inv = inventory();
        assert!(inv.authentication_target().is_none());
        inv.authentication = BiosAuthentication::Required;
        assert_eq!(inv.authentication_target(), inv.settings.first());
        inv.edit_block_reason = Some("blocked".into());
        assert!(inv.authentication_target().is_none());
        inv.edit_block_reason = None;
        inv.settings[0].read_only = true;
        assert!(inv.authentication_target().is_none());
        inv.settings[0].read_only = false;
        inv.settings.push(inv.settings[0].clone());
        assert!(inv.authentication_target().is_none());
    }

    #[test]
    fn protected_or_unverified_inventory_never_authorizes_an_edit_by_omission() {
        let mut inv = inventory();
        for auth in [BiosAuthentication::Unknown, BiosAuthentication::Required] {
            inv.authentication = auth;
            assert!(inv.controls()[0].blocked_reason.is_some());
            assert!(
                inv.resolve_edit(&inv.settings[0].id(), "Enable", "Disable")
                    .is_err()
            );
        }
    }

    #[test]
    fn battery_only_controls_and_edits_exclude_unrelated_settings() {
        let mut inv = inventory();
        let template = inv.settings[0].clone();
        for name in [
            "Adaptive Battery Optimizer",
            "Battery Charge Limit",
            "Battery Care Status",
            "Battery Remaining Time",
        ] {
            inv.settings.push(BiosSetting {
                name: name.into(),
                ..template.clone()
            });
        }
        for name in [
            "Secure Boot",
            "TPM State",
            "USB Boot",
            "Fan Always On",
            "Thermal Management",
            "Virtualization Technology",
            "USB Charge Limit",
        ] {
            let setting = BiosSetting {
                name: name.into(),
                ..template.clone()
            };
            assert!(
                inv.resolve_edit(&setting.id(), "Enable", "Disable")
                    .is_err()
            );
            inv.settings.push(setting);
        }
        let controls = inv.controls();
        assert_eq!(controls.len(), 5);
        for control in &controls {
            assert!(inv.resolve_edit(&control.id, "Enable", "Disable").is_ok());
        }
        for setting in &inv.settings[5..] {
            assert!(
                inv.resolve_edit(&setting.id(), "Enable", "Disable")
                    .is_err(),
                "{}",
                setting.name
            );
            assert!(
                setting.validate_edit("Enable", "Disable").is_err(),
                "{}",
                setting.name
            );
        }
        inv.settings.clear();
        assert!(inv.controls().is_empty());
    }

    #[test]
    fn battery_only_controls_preserve_firmware_visibility_and_protection() {
        let mut inv = inventory();
        inv.settings[0].display_in_ui = false;
        assert!(inv.controls().is_empty());
        inv.settings[0].display_in_ui = true;
        inv.settings[0].read_only = true;
        assert_eq!(inv.controls().len(), 1);
        assert!(inv.controls()[0].blocked_reason.is_some());
        assert!(
            inv.resolve_edit(&inv.settings[0].id(), "Enable", "Disable")
                .is_err()
        );
    }

    #[test]
    fn edits_require_unique_id_fresh_current_and_enumerated_value() {
        let mut inv = inventory();
        let id = inv.settings[0].id();
        assert!(inv.resolve_edit(&id, "Enable", "Disable").is_ok());
        assert!(
            inv.resolve_edit("root\\unsafe", "Enable", "Disable")
                .is_err()
        );
        assert!(inv.resolve_edit(&id, "Disable", "Disable").is_err());
        assert!(inv.resolve_edit(&id, "Enable", "invalid").is_err());
        inv.settings.push(inv.settings[0].clone());
        assert!(inv.resolve_edit(&id, "Enable", "Disable").is_err());
    }

    #[test]
    fn unknown_or_protected_metadata_denies_edits() {
        let mut inv = inventory();
        let id = inv.settings[0].id();
        inv.edit_block_reason = Some("Authentication state unknown".into());
        assert!(inv.resolve_edit(&id, "Enable", "Disable").is_err());
        inv.edit_block_reason = None;
        inv.settings[0].edit_block_reason = Some("Physical presence required".into());
        assert!(inv.resolve_edit(&id, "Enable", "Disable").is_err());
        inv.settings[0].edit_block_reason = None;
        inv.settings[0].read_only = true;
        assert!(inv.resolve_edit(&id, "Enable", "Disable").is_err());
    }

    #[test]
    fn unknown_recommendations_are_not_invented() {
        assert!(inventory().controls()[0].recommendation.is_none());
    }

    #[test]
    fn controls_expose_the_same_validation_block_as_edits() {
        let mut inv = inventory();
        inv.settings[0].read_only = true;
        assert!(inv.controls()[0].blocked_reason.is_some());
        inv.authentication = BiosAuthentication::Required;
        assert_ne!(
            inv.controls()[0].blocked_reason.as_deref(),
            Some(AUTH_REQUIRED),
            "authentication must not hide a permanent metadata block"
        );
        inv.settings[0].read_only = false;
        assert_eq!(
            inv.controls()[0].blocked_reason.as_deref(),
            Some(AUTH_REQUIRED)
        );
        inv.authentication = BiosAuthentication::NotRequired;
        inv.settings[0].current.clear();
        assert!(inv.controls()[0].blocked_reason.is_some());
    }
}
