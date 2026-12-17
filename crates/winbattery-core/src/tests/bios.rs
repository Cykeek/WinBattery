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
