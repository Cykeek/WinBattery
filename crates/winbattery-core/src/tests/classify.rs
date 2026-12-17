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
