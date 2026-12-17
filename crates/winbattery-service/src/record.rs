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
#[path = "tests/record.rs"]
mod tests;
