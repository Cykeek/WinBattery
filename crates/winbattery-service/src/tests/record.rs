use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

static NEXT: AtomicU32 = AtomicU32::new(0);

fn folder() -> PathBuf {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("winbattery-record-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn fill(store: &mut Store) {
    store.record(1_000, 50, true, true, true, false);
    store.record(61_000, 51, true, true, true, false);
}

#[test]
fn a_saved_record_reopens_sealed() {
    let dir = folder();
    let mut store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fill(&mut store);
    store.save(120_000).unwrap();
    drop(store);

    let reopened = Store::open_in(dir.clone(), 200_000, false).unwrap();
    let status = reopened.status();
    assert_eq!(status.state, RecordState::Sealed);
    assert_eq!(status.seq, 1);
    assert_eq!(status.incident_at_ms, 0);
    let today = reopened.published().pop().unwrap();
    assert_eq!(today.samples, 2);
    assert!(today.charged >= 0.9, "charged {}", today.charged);
    assert_eq!(today.min, 50);
    assert_eq!(today.max, 51);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn one_edited_byte_reads_as_modified() {
    let dir = folder();
    let mut store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fill(&mut store);
    store.save(120_000).unwrap();
    drop(store);

    let path = dir.join(FILE);
    let mut bytes = fs::read(&path).unwrap();
    let split = bytes.iter().position(|byte| *byte == b'\n').unwrap();
    bytes[split + 3] ^= 0x01;
    fs::write(&path, &bytes).unwrap();

    let reopened = Store::open_in(dir.clone(), 300_000, false).unwrap();
    let status = reopened.status();
    assert_eq!(status.state, RecordState::Modified);
    assert_eq!(status.seq, 0);
    assert_eq!(status.incident_at_ms, 300_000);
    assert!(reopened.published().iter().all(|day| day.samples == 0));
    let kept = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .any(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            name.starts_with("history.") && name.ends_with(".quarantine")
        });
    assert!(kept, "the failed file is kept beside the new one");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_missing_record_reads_as_absent() {
    let dir = folder();
    let store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    assert_eq!(store.status().state, RecordState::Absent);
    assert_eq!(store.status().incident_at_ms, 0);
    assert!(store.published().iter().all(|day| day.samples == 0));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_file_without_a_seal_reads_as_unreadable() {
    let dir = folder();
    let _store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fs::write(dir.join(FILE), b"not a sealed record").unwrap();

    let reopened = Store::open_in(dir.clone(), 400_000, false).unwrap();
    assert_eq!(reopened.status().state, RecordState::Unreadable);
    assert_eq!(reopened.status().incident_at_ms, 400_000);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_snapshot_from_the_previous_build_reads_with_defaults() {
    let json = r#"{"protocol_version":1,"service_version":"0.1.0","provider":null,"state":null,"band_stop":80,"band_resume":75,"policy":"automatic","effective":"enforce","conflict":{"state":"clear"},"bios_features":[],"last_error":null,"updated_at_ms":1000}"#;
    let snapshot: winbattery_core::ipc::StatusSnapshot = serde_json::from_str(json).unwrap();
    assert!(snapshot.rate.points.is_empty());
    assert!(snapshot.history.is_empty());
    assert_eq!(snapshot.record.state, RecordState::Absent);
    assert_eq!(snapshot.record.seq, 0);
}

#[test]
fn persistence_missing_key_does_not_replace_history_with_a_new_chain() {
    let dir = folder();
    let mut store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fill(&mut store);
    store.save(120_000).unwrap();
    let before = fs::read(dir.join(FILE)).unwrap();
    fs::remove_file(dir.join(KEY_FILE)).unwrap();

    assert!(Store::open_in(dir.clone(), 200_000, false).is_err());
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), before);
    assert!(!dir.join(KEY_FILE).exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_missing_key_preserves_staged_history() {
    let dir = folder();
    let staged = dir.join("history.dat.tmp");
    fs::write(&staged, b"interrupted record").unwrap();

    assert!(Store::open_in(dir.clone(), 200_000, false).is_err());
    assert_eq!(fs::read(staged).unwrap(), b"interrupted record");
    assert!(!dir.join(KEY_FILE).exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_invalid_key_does_not_change_the_key_or_record() {
    let dir = folder();
    fs::write(dir.join(KEY_FILE), b"invalid key").unwrap();
    fs::write(dir.join(FILE), b"original record").unwrap();

    assert!(Store::open_in(dir.clone(), 200_000, false).is_err());
    assert_eq!(fs::read(dir.join(KEY_FILE)).unwrap(), b"invalid key");
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), b"original record");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_unreadable_history_does_not_open_a_writable_empty_store() {
    let dir = folder();
    let _store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fs::create_dir(dir.join(FILE)).unwrap();

    assert!(Store::open_in(dir.clone(), 200_000, false).is_err());
    assert!(dir.join(FILE).is_dir());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_failed_quarantine_keeps_the_source_and_refuses_to_open() {
    let dir = folder();
    let _store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fs::write(dir.join(FILE), b"damaged record").unwrap();
    fs::create_dir(dir.join("history.200000.quarantine")).unwrap();

    assert!(Store::open_in(dir.clone(), 200_000, false).is_err());
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), b"damaged record");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_quarantine_collision_never_replaces_earlier_evidence() {
    let dir = folder();
    let _store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fs::write(dir.join(FILE), b"new damaged record").unwrap();
    let kept = dir.join("history.200000.quarantine");
    fs::write(&kept, b"earlier evidence").unwrap();

    assert!(Store::open_in(dir.clone(), 200_000, false).is_err());
    assert_eq!(fs::read(kept).unwrap(), b"earlier evidence");
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), b"new damaged record");
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_existing_record_staging_is_not_overwritten() {
    let dir = folder();
    let mut store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fill(&mut store);
    store.save(120_000).unwrap();
    let before = fs::read(dir.join(FILE)).unwrap();
    let staged = dir.join("history.dat.tmp");
    fs::write(&staged, b"previous interrupted save").unwrap();
    fill(&mut store);

    assert!(store.save(200_000).is_err());
    assert_eq!(fs::read(staged).unwrap(), b"previous interrupted save");
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), before);
    assert_eq!(store.status().seq, 1);
    assert_eq!(store.status().saved_at_ms, 120_000);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_failed_save_reports_unreadable_without_advancing_the_seal() {
    let dir = folder();
    let mut store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fill(&mut store);
    store.save(120_000).unwrap();
    fs::create_dir(dir.join("history.dat.tmp")).unwrap();
    fill(&mut store);

    assert!(store.save(200_000).is_err());
    assert_eq!(store.status().state, RecordState::Unreadable);
    assert_eq!(store.status().seq, 1);
    assert_eq!(store.status().saved_at_ms, 120_000);
    assert!(store.dirty);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_disabled_store_refuses_explicit_saves() {
    let dir = folder();
    let mut store = Store::disabled();
    store.dir = dir.clone();

    assert!(store.save(200_000).is_err());
    assert!(!dir.join(FILE).exists());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_sequence_exhaustion_returns_an_error_without_losing_history() {
    let dir = folder();
    let mut store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fill(&mut store);
    store.save(120_000).unwrap();
    let before = fs::read(dir.join(FILE)).unwrap();
    store.seq = u64::MAX;

    assert!(store.save(200_000).is_err());
    assert_eq!(fs::read(dir.join(FILE)).unwrap(), before);
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn persistence_failed_periodic_saves_wait_before_retrying() {
    let dir = folder();
    let mut store = Store::open_in(dir.clone(), 1_000, false).unwrap();
    fill(&mut store);
    let staged = dir.join("history.dat.tmp");
    fs::create_dir(&staged).unwrap();
    store.maybe_save(1_000);
    fs::remove_dir(&staged).unwrap();

    store.maybe_save(2_000);
    assert!(!dir.join(FILE).exists());
    store.maybe_save(1_000 + SAVE_INTERVAL_MS);
    assert_eq!(store.status().state, RecordState::Sealed);
    fs::remove_dir_all(dir).unwrap();
}
