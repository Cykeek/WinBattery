//! Rules for turning a raw HP BIOS inventory into charge-related features.
//!
//! HP naming is inconsistent across generations. The rules below cover the
//! known families and leave unknown settings in `Other` so diagnostics can
//! still surface them.

use crate::bios::{BiosFeature, BiosFeatureKind, BiosInventory, BiosSetting};

/// Names that represent a charge cap / battery-care feature.
const CHARGE_LIMIT_NAMES: &[&str] = &[
    "adaptive battery extender",
    "adaptive battery optimizer",
    "adaptive charging",
    "battery care function",
    "battery care",
    "battery health manager",
    "battery health charging",
    "battery health mode",
    "maximize battery health",
    "maximise battery health",
    "battery charge limit",
    "charge limit",
    "charging limit",
    "charge threshold",
    "charging threshold",
    "charge control",
    "conservation mode",
    "battery conservation",
    "battery charge configuration",
    "battery charge control",
    "battery charge",
];

/// Whether a setting belongs to a recognized battery-related BIOS family.
pub fn is_battery_related(name: &str) -> bool {
    let name = normalize(name);
    let base = name.strip_suffix(" status").unwrap_or(&name);
    CHARGE_LIMIT_NAMES.contains(&base) || name == "battery remaining time"
}

pub fn normalize(name: &str) -> String {
    name.trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn parse_on_off(value: &str) -> Option<bool> {
    match normalize(value).as_str() {
        "enable" | "enabled" | "on" | "yes" | "activated" | "available" => Some(true),
        "disable" | "disabled" | "off" | "no" | "not activated" => Some(false),
        _ => None,
    }
}

fn is_charge_limit_base(name: &str) -> bool {
    CHARGE_LIMIT_NAMES.contains(&name)
        || (name.contains("charge") && (name.contains("limit") || name.contains("threshold")))
        || (name.contains("battery") && (name.contains("health") || name.contains("care")))
}

/// Classify a setting, returning `None` when the value is unreadable.
pub fn parse_feature_state(value: &str) -> Option<bool> {
    parse_on_off(value)
}

pub fn classify_name(name: &str) -> BiosFeatureKind {
    let n = normalize(name);
    if n.is_empty() {
        return BiosFeatureKind::Other;
    }
    if let Some(base) = n.strip_suffix(" status") {
        if is_charge_limit_base(base) {
            return BiosFeatureKind::ChargeStatus;
        }
    }
    if is_charge_limit_base(&n) {
        return BiosFeatureKind::ChargeLimit;
    }
    if n == "battery remaining time" {
        return BiosFeatureKind::DisplayOnly;
    }
    if n.contains("fan") || n.contains("thermal") || n.contains("cooling") {
        return BiosFeatureKind::Thermal;
    }
    if n.contains("secure boot") || n.contains("tpm") || n.contains("password") {
        return BiosFeatureKind::Security;
    }
    BiosFeatureKind::Other
}

fn slug(name: &str) -> String {
    normalize(name)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .trim_matches('-')
        .to_string()
}

fn to_feature(setting: &BiosSetting, kind: BiosFeatureKind) -> BiosFeature {
    let parsed = parse_on_off(&setting.current);
    BiosFeature {
        id: slug(&setting.name),
        name: setting.name.trim().to_string(),
        kind,
        current: setting.current.trim().to_string(),
        possible: setting.possible.clone(),
        enabled: parsed.unwrap_or(false),
        enabled_known: parsed.is_some(),
        status: None,
        read_only: setting.read_only,
    }
}

/// Return only the charge-limit features, with their read-only status merged in.
pub fn charge_features(inventory: &BiosInventory) -> Vec<BiosFeature> {
    let mut limits: Vec<BiosFeature> = inventory
        .named()
        .filter(|s| classify_name(&s.name) == BiosFeatureKind::ChargeLimit)
        .map(|s| to_feature(s, BiosFeatureKind::ChargeLimit))
        .collect();

    for setting in inventory.named() {
        if classify_name(&setting.name) != BiosFeatureKind::ChargeStatus {
            continue;
        }
        let base = normalize(&setting.name)
            .trim_end_matches(" status")
            .to_string();
        if let Some(feature) = limits.iter_mut().find(|f| normalize(&f.name) == base) {
            feature.status = Some(setting.current.trim().to_string());
        }
    }

    limits
}

/// Return every classified feature. Used by diagnostics, not by enforcement.
pub fn all_features(inventory: &BiosInventory) -> Vec<BiosFeature> {
    inventory
        .named()
        .map(|s| {
            let kind = classify_name(&s.name);
            to_feature(s, kind)
        })
        .filter(|f| f.kind != BiosFeatureKind::Other)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bios::BiosSetting;

    fn setting(name: &str, current: &str, read_only: bool) -> BiosSetting {
        BiosSetting {
            name: name.to_string(),
            path: "\\System Configuration".to_string(),
            current: current.to_string(),
            possible: vec!["Disable".to_string(), "Enable".to_string()],
            read_only,
            security_level: 0,
            display_in_ui: true,
            edit_block_reason: None,
        }
    }

    fn inventory(settings: Vec<BiosSetting>) -> BiosInventory {
        BiosInventory {
            model: "HP Laptop 15-fc0xxx".to_string(),
            sku: "9D3M8PA#ACJ".to_string(),
            board: "8B2F".to_string(),
            bios_version: "F.25".to_string(),
            settings,
            captured_at_ms: 0,
            authentication: Default::default(),
            edit_block_reason: None,
        }
    }

    #[test]
    fn classifies_adaptive_battery_extender_and_status() {
        let inv = inventory(vec![
            setting("Adaptive Battery Extender", "Enable", false),
            setting("Adaptive Battery Extender Status", "Activated", true),
            setting("Battery Remaining Time", "Enable", true),
            setting("Fan Always On", "Enable", false),
            setting("Secure Boot", "Disable", true),
        ]);

        let features = charge_features(&inv);
        assert_eq!(features.len(), 1);
        assert_eq!(features[0].name, "Adaptive Battery Extender");
        assert!(features[0].enabled);
        assert_eq!(features[0].status.as_deref(), Some("Activated"));
        assert!(!features[0].read_only);
    }

    #[test]
    fn classifies_other_hp_families() {
        for name in [
            "Battery Care Function",
            "Battery Health Manager",
            "Maximize Battery Health",
            "Conservation Mode",
            "Battery Charge Limit",
        ] {
            assert_eq!(classify_name(name), BiosFeatureKind::ChargeLimit, "{name}");
        }
        assert_eq!(
            classify_name("Battery Health Manager Status"),
            BiosFeatureKind::ChargeStatus
        );
    }

    #[test]
    fn ignores_non_charge_settings() {
        assert_eq!(classify_name("Fan Always On"), BiosFeatureKind::Thermal);
        assert_eq!(
            classify_name("Battery Remaining Time"),
            BiosFeatureKind::DisplayOnly
        );
        assert_eq!(classify_name("TPM State"), BiosFeatureKind::Security);
        assert_eq!(classify_name("USB Boot"), BiosFeatureKind::Other);
    }

    #[test]
    fn parses_hp_boolean_spellings() {
        assert_eq!(parse_on_off("Enable"), Some(true));
        assert_eq!(parse_on_off("Enabled"), Some(true));
        assert_eq!(parse_on_off("Activated"), Some(true));
        assert_eq!(parse_on_off("Disable"), Some(false));
        assert_eq!(parse_on_off("Not Activated"), Some(false));
        assert_eq!(parse_on_off("Bogus"), None);
    }
}
