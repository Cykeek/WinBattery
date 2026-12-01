//! The daily record on disk and what vouches for it.
//!
//! One file holds both the seal and the record, written by rename, so a crash
//! never leaves a record with a seal that describes different bytes. The key
//! lives beside it with a DACL that excludes `Users`: a standard user can read
//! the history but cannot forge the seal that protects it.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use winbattery_core::history::{History, Reading};
use winbattery_core::ipc::{RecordState, RecordStatus};
use winbattery_core::seal::{KEY_LEN, Seal, Verdict};

use crate::settings;

pub const SAVE_INTERVAL_MS: u64 = 60_000;
const FILE: &str = "history.dat";
const KEY_FILE: &str = "history.key";

pub struct Store {
    history: History,
    dir: PathBuf,
    key: [u8; KEY_LEN],
    seq: u64,
    saved_at_ms: u64,
    state: RecordState,
    last_save_ms: u64,
    dirty: bool,
    enabled: bool,
    secure: bool,
}

impl Store {
    pub fn open_default(now_ms: u64) -> Result<Self> {
        Self::open_in(settings::ensure_data_dir()?, now_ms, true)
    }

    /// `secure` is the DACL on the record and its key. The tests turn it off:
    /// a file only `SY` and `BA` may touch is not one the test process can edit
    /// to prove the seal notices.
    fn open_in(dir: PathBuf, now_ms: u64, secure: bool) -> Result<Self> {
        let key = load_key(&dir, secure)?;
        let mut store = Self {
            history: History::new(),
            dir,
            key,
            seq: 0,
            saved_at_ms: 0,
            state: RecordState::Absent,
            last_save_ms: 0,
            dirty: false,
            enabled: true,
            secure,
        };

        let path = store.dir.join(FILE);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(store),
            Err(error) => return Err(error).context("reading the record"),
        };

        let Some(split) = bytes.iter().position(|byte| *byte == b'\n') else {
            store.quarantine(now_ms, RecordState::Unreadable)?;
            return Ok(store);
        };
        let Ok(seal) = serde_json::from_slice::<Seal>(&bytes[..split]) else {
            store.quarantine(now_ms, RecordState::Unreadable)?;
            return Ok(store);
        };
        let record = &bytes[split + 1..];
        match seal.check(&store.key, record) {
            Verdict::Sealed => match serde_json::from_slice::<History>(record) {
                Ok(history) => {
                    store.history = history;
                    store.seq = seal.seq;
                    store.saved_at_ms = seal.saved_at_ms;
                    store.state = RecordState::Sealed;
                }
                Err(_) => store.quarantine(now_ms, RecordState::Unreadable)?,
            },
            Verdict::Modified => store.quarantine(now_ms, RecordState::Modified)?,
            Verdict::Unreadable => store.quarantine(now_ms, RecordState::Unreadable)?,
        }
        Ok(store)
    }

    /// Keep the evidence, start a clean chain, and remember the incident
    /// inside it: a recovered record must not read as if nothing happened.
    fn quarantine(&mut self, now_ms: u64, verdict: RecordState) -> Result<()> {
        let path = self.dir.join(FILE);
        let kept = self.dir.join(format!("history.{now_ms}.quarantine"));
        fs::hard_link(&path, &kept).context("preserving the failed record")?;
        fs::remove_file(&path).context("quarantining the failed record")?;
        crate::log::line(format!(
            "record failed its seal ({verdict:?}); kept at {}",
            kept.display()
        ));
        self.state = verdict;
        self.history = History::new();
        self.history.incident_at_ms = now_ms;
        self.seq = 0;
        self.saved_at_ms = 0;
        Ok(())
    }

    pub fn disabled() -> Self {
        Self {
            history: History::new(),
            dir: PathBuf::new(),
            key: [0; KEY_LEN],
            seq: 0,
            saved_at_ms: 0,
            state: RecordState::Unreadable,
            last_save_ms: 0,
            dirty: false,
            enabled: false,
            secure: false,
        }
    }

    pub fn record(
        &mut self,
        at_ms: u64,
        percent: u8,
        percent_known: bool,
        ac_online: bool,
        charging: bool,
        discharging: bool,
    ) {
        self.history.record(
            &local_day(),
            Reading {
                at_ms,
                percent,
                percent_known,
                ac_online,
                charging,
                discharging,
            },
        );
        if self.enabled {
            self.dirty = true;
        }
    }

    pub fn maybe_save(&mut self, now_ms: u64) {
        if !self.enabled || !self.dirty {
            return;
        }
        if self.last_save_ms != 0 && now_ms.saturating_sub(self.last_save_ms) < SAVE_INTERVAL_MS {
            return;
        }
        if let Err(error) = self.save(now_ms) {
            crate::log::line(format!("record save failed: {error:#}"));
        }
    }

    pub fn flush(&mut self, now_ms: u64) {
        if !self.enabled || !self.dirty {
            return;
        }
        if let Err(error) = self.save(now_ms) {
            crate::log::line(format!("record flush failed: {error:#}"));
        }
    }

    pub fn save(&mut self, now_ms: u64) -> Result<()> {
        if !self.enabled {
            anyhow::bail!("record storage is disabled");
        }
        self.last_save_ms = now_ms;
        let result = self.write_record(now_ms);
        if result.is_err() {
            self.state = RecordState::Unreadable;
        }
        result
    }

    fn write_record(&mut self, now_ms: u64) -> Result<()> {
        let record = serde_json::to_vec(&self.history).context("encoding the record")?;
        let seq = self
            .seq
            .checked_add(1)
            .context("record sequence exhausted")?;
        let seal = Seal::make(&self.key, seq, now_ms, &record);
        let mut file = serde_json::to_vec(&seal).context("encoding the seal")?;
        file.push(b'\n');
        file.extend_from_slice(&record);

        let path = self.dir.join(FILE);
        let secure = self
            .secure
            .then_some(settings::secure_record as fn(&Path) -> Result<()>);
        settings::write_atomic(&path, &file, secure).context("writing the record")?;

        self.seq = seq;
        self.saved_at_ms = now_ms;
        self.state = RecordState::Sealed;
        self.last_save_ms = now_ms;
        self.dirty = false;
        Ok(())
    }

    /// One row per calendar day ending today. A day the service did not run
    /// comes back with zero samples rather than being skipped.
    pub fn published(&self) -> Vec<winbattery_core::history::DayBucket> {
        self.history
            .window(&local_day(), winbattery_core::history::SHOW_DAYS)
    }

    pub fn status(&self) -> RecordStatus {
        RecordStatus {
            state: self.state,
            seq: self.seq,
            saved_at_ms: self.saved_at_ms,
            incident_at_ms: self.history.incident_at_ms,
        }
    }
}

fn load_key(dir: &Path, secure: bool) -> Result<[u8; KEY_LEN]> {
    let path = dir.join(KEY_FILE);
    match fs::read(&path) {
        Ok(bytes) if bytes.len() == KEY_LEN => {
            let mut key = [0u8; KEY_LEN];
            key.copy_from_slice(&bytes);
            if secure {
                settings::secure_key(&path).context("securing the record key")?;
            }
            Ok(key)
        }
        Ok(_) => Err(anyhow::anyhow!("key file has the wrong length")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            for record in [dir.join(FILE), dir.join("history.dat.tmp")] {
                match fs::symlink_metadata(record) {
                    Ok(_) => anyhow::bail!("record key is missing; preserving existing history"),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).context("checking for existing history"),
                }
            }
            let key = random_key()?;
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .context("creating the record key")?;
            if secure {
                settings::secure_key(&path).context("securing the record key")?;
            }
            file.write_all(&key).context("writing the record key")?;
            file.sync_all().context("syncing the record key")?;
            Ok(key)
        }
        Err(error) => Err(error).context("reading the record key"),
    }
}

#[cfg(windows)]
fn random_key() -> Result<[u8; KEY_LEN]> {
    use windows::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };

    let mut key = [0u8; KEY_LEN];
    let status = unsafe { BCryptGenRandom(None, &mut key, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    if status.0 < 0 {
        return Err(anyhow::anyhow!("BCryptGenRandom failed: {status:?}"));
    }
    Ok(key)
}

/// The local calendar day, from the same clock the samples carry.
pub fn local_day() -> String {
    #[cfg(windows)]
    {
        let time = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!("{:04}-{:02}-{:02}", time.wYear, time.wMonth, time.wDay)
    }
    #[cfg(not(windows))]
    {
        "1970-01-01".to_string()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    /// A fresh folder per test. Production files carry a DACL only `SY` and
    /// `BA` may touch, so the tests open with `secure` off; the folder itself
    /// is disposable and is left to the temp cleaner.
    fn folder() -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("winbattery-record-{}-{n}", std::process::id()));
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

    /// A window built by this round still has to read the service it finds on
    /// disk, which is the previous build and sends none of the new fields.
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
}
