use super::*;

#[test]
fn legacy_preferences_default_to_physical_pixel_scale() {
    let prefs: AppPrefs = serde_json::from_str(r#"{"exit_behavior":"exit"}"#).unwrap();
    let value = serde_json::to_value(prefs).unwrap();
    assert_eq!(value["exit_behavior"], "exit");
    assert_eq!(value["ui_scale"], 100);
}

#[test]
fn all_five_scales_round_trip_without_losing_exit_behavior() {
    for percent in [100, 125, 150, 175, 200] {
        let text = format!(r#"{{"exit_behavior":"exit","ui_scale":{percent}}}"#);
        let prefs: AppPrefs = serde_json::from_str(&text).unwrap();
        let value = serde_json::to_value(prefs).unwrap();
        assert_eq!(value["exit_behavior"], "exit");
        assert_eq!(value["ui_scale"], percent);
    }
}

#[test]
fn invalid_scales_are_rejected_at_the_storage_boundary() {
    for invalid in [
        "0", "99", "101", "201", "65535", "-1", "125.5", "null", "\"150\"",
    ] {
        let text = format!(r#"{{"exit_behavior":"exit","ui_scale":{invalid}}}"#);
        assert!(
            serde_json::from_str::<AppPrefs>(&text).is_err(),
            "{invalid}"
        );
    }
}
