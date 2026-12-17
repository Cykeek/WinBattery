use super::*;
use std::fs;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT: AtomicU32 = AtomicU32::new(0);

fn folder() -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("winbattery-settings-{}-{n}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    dir
}

#[test]
fn persistence_missing_settings_use_defaults() {
    let dir = folder();
    let settings = load_from(&dir.join("settings.json")).unwrap();
    assert_eq!(settings.stop, Settings::default().stop);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn retired_drain_window_key_is_ignored_on_load_and_omitted_on_save() {
    let dir = folder();
    let path = dir.join("settings.json");

    fs::write(&path, br#"{"stop":85,"drain_window_minutes":10}"#).unwrap();
    let settings = load_from(&path).unwrap();
    assert_eq!(settings.stop, 85);
    assert_eq!(
        serde_json::to_value(settings)
            .unwrap()
            .get("drain_window_minutes"),
        None
    );
    save_to(&path, &settings).unwrap();
    let saved: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved.get("drain_window_minutes"), None);
    assert_eq!(saved.get("stop"), Some(&serde_json::json!(85)));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_invalid_settings_are_an_error_not_defaults() {
    let dir = folder();
    let path = dir.join("settings.json");
    fs::write(&path, b"not json").unwrap();
    assert!(load_from(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"not json");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_unreadable_settings_are_an_error_not_defaults() {
    let dir = folder();
    assert!(load_from(&dir).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_settings_round_trip_preserves_policy_and_clamps_legacy_stop() {
    let dir = folder();
    let path = dir.join("settings.json");
    save_to(&path, &Settings::default()).unwrap();
    save_to(
        &path,
        &Settings {
            stop: MAX_STOP,
            policy: BiosPolicy::MonitorOnly,
        },
    )
    .unwrap();
    assert_eq!(load_from(&path).unwrap().stop, MAX_STOP);
    assert_eq!(load_from(&path).unwrap().policy, BiosPolicy::MonitorOnly);
    fs::write(&path, br#"{"stop":100,"policy":"automatic"}"#).unwrap();
    assert_eq!(load_from(&path).unwrap().stop, MAX_STOP);
    fs::write(&path, br#"{"stop":20}"#).unwrap();
    assert_eq!(load_from(&path).unwrap().stop, MIN_STOP);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_invalid_settings_do_not_replace_saved_settings() {
    let dir = folder();
    let path = dir.join("settings.json");
    save_to(&path, &Settings::default()).unwrap();
    let before = fs::read(&path).unwrap();
    assert!(
        save_to(
            &path,
            &Settings {
                stop: MAX_STOP + 1,
                ..Settings::default()
            }
        )
        .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_existing_settings_staging_is_not_overwritten() {
    let dir = folder();
    let path = dir.join("settings.json");
    save_to(&path, &Settings::default()).unwrap();
    let before = fs::read(&path).unwrap();
    let staged = path.with_extension("json.tmp");
    fs::write(&staged, b"previous interrupted save").unwrap();
    assert!(
        save_to(
            &path,
            &Settings {
                stop: MAX_STOP,
                ..Settings::default()
            }
        )
        .is_err()
    );
    assert_eq!(fs::read(&path).unwrap(), before);
    assert_eq!(fs::read(staged).unwrap(), b"previous interrupted save");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_failed_security_keeps_the_previous_file_and_removes_staging() {
    let dir = folder();
    let path = dir.join("settings.json");
    fs::write(&path, b"previous settings").unwrap();

    let result = write_atomic(&path, b"new settings", Some(|_| anyhow::bail!("denied")));

    assert!(result.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"previous settings");
    assert!(!dir.join("settings.json.tmp").exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_failed_replace_preserves_target_and_removes_own_staging() {
    let dir = folder();
    let path = dir.join("settings.json");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("evidence"), b"keep").unwrap();

    assert!(save_to(&path, &Settings::default()).is_err());

    assert_eq!(fs::read(path.join("evidence")).unwrap(), b"keep");
    assert!(!dir.join("settings.json.tmp").exists());
    fs::remove_dir_all(dir).unwrap();
}
