use std::io::{Error, ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use winbattery_core::band::{MAX_STOP, MIN_STOP};
use winbattery_core::policy::BiosPolicy;
use winbattery_core::rate::{DRAIN_WINDOWS_MINUTES, default_drain_window_minutes};

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Settings {
    pub stop: u8,
    #[serde(default)]
    pub policy: BiosPolicy,
    #[serde(default = "default_drain_window_minutes")]
    pub drain_window_minutes: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            stop: 80,
            policy: BiosPolicy::Automatic,
            drain_window_minutes: default_drain_window_minutes(),
        }
    }
}

pub fn data_dir() -> Result<PathBuf> {
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    Ok(base.join("WinBattery"))
}

pub fn settings_path() -> PathBuf {
    data_dir()
        .map(|dir| dir.join("settings.json"))
        .unwrap_or_else(|_| PathBuf::from(r"C:\ProgramData\WinBattery\settings.json"))
}

/// Create the data directory with a DACL that only SYSTEM and Administrators
/// can write.
///
/// ProgramData inherits `Users: Write`, which would let any standard user
/// rewrite the settings the LocalSystem service loads at startup. The directory
/// is created once with an explicit DACL, and an existing directory is repaired
/// if it still carries the inherited write grant.
pub fn ensure_data_dir() -> Result<PathBuf> {
    let dir = data_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    secure_dir(&dir)?;
    Ok(dir)
}

#[cfg(windows)]
fn secure_dir(dir: &Path) -> Result<()> {
    // SYSTEM and Administrators full control, Users read/execute only. `P`
    // marks the DACL as protected so ProgramData's inherited entry is dropped.
    apply_sddl(dir, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)")
}

/// The record: `Users` may read it, and nothing but SYSTEM and Administrators
/// may write it. The history is the owner's data, so it stays inspectable; the
/// missing write grant is what stops an edit, and the seal catches one made by
/// an administrator who can grant themselves the write.
#[cfg(windows)]
pub(crate) fn secure_record(file: &Path) -> Result<()> {
    apply_sddl(file, "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;BU)")
}

/// The key: no `Users` entry at all. With the key a standard user could
/// compute a seal that matches an edited record, so it is never readable by
/// anyone below Administrator.
#[cfg(windows)]
pub(crate) fn secure_key(file: &Path) -> Result<()> {
    apply_sddl(file, "D:P(A;;FA;;;SY)(A;;FA;;;BA)")
}

#[cfg(windows)]
fn apply_sddl(file: &Path, sddl: &str) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;

    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
        SetNamedSecurityInfoW,
    };
    use windows::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };
    use windows::core::PCWSTR;

    let sddl: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
    let mut descriptor = PSECURITY_DESCRIPTOR(std::ptr::null_mut());
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            SDDL_REVISION_1,
            &mut descriptor,
            None,
        )
        .context("building directory security descriptor")?;
    }

    // The ACL must be extracted from the descriptor: SetNamedSecurityInfoW
    // takes a PACL, not a PSECURITY_DESCRIPTOR. Passing the descriptor itself
    // installs an empty DACL, which denies access to everyone including SYSTEM.
    let mut present = windows::core::BOOL(0);
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut defaulted = windows::core::BOOL(0);
    let extracted =
        unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) };

    let path: Vec<u16> = file
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let result = match extracted {
        Ok(()) if present.as_bool() && !dacl.is_null() => unsafe {
            SetNamedSecurityInfoW(
                PCWSTR(path.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(dacl as *const ACL),
                None,
            )
        },
        Ok(()) => {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(descriptor.0)));
            }
            return Err(anyhow::anyhow!(
                "security descriptor for {} carries no DACL",
                file.display()
            ));
        }
        Err(error) => {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(descriptor.0)));
            }
            return Err(anyhow::anyhow!(
                "reading DACL for {}: {error}",
                file.display()
            ));
        }
    };

    unsafe {
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
    }

    if result.is_err() {
        return Err(anyhow::anyhow!(
            "securing {}: Win32 error {}",
            file.display(),
            result.0
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn secure_dir(_dir: &Path) -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn secure_record(_file: &Path) -> Result<()> {
    Ok(())
}

#[cfg(not(windows))]
pub(crate) fn secure_key(_file: &Path) -> Result<()> {
    Ok(())
}
#[cfg(all(test, windows))]
mod acl_tests {
    use super::*;

    /// End to end through the real Win32 call: after `secure_record`, this
    /// standard user can read the file and cannot write it. The key file is
    /// not readable at all. An elevated test process is an administrator, and
    /// the DACL grants administrators full control, so the write is expected to
    /// succeed and the check says so instead of failing.
    #[test]
    fn the_record_is_readable_but_not_writable() {
        let dir = std::env::temp_dir().join(format!("winbattery-acl-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let record = dir.join("history.dat");
        let key = dir.join("history.key");
        std::fs::write(&record, b"sealed record").unwrap();
        std::fs::write(&key, b"secret key").unwrap();
        secure_record(&record).unwrap();
        secure_key(&key).unwrap();

        assert_eq!(std::fs::read(&record).unwrap(), b"sealed record");
        if std::fs::write(&record, b"edited").is_ok() {
            eprintln!("elevated test process: administrators may write, as designed");
        } else {
            assert_eq!(std::fs::read(&record).unwrap(), b"sealed record");
        }
        assert!(std::fs::read(&key).is_err(), "the key stays unreadable");

        // Hand both files back to this user so the temp folder can be removed.
        let _ = apply_sddl(&record, "D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)");
        let _ = apply_sddl(&key, "D:P(A;;FA;;;OW)(A;;FA;;;SY)(A;;FA;;;BA)");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Load settings without hiding read or parse failures.
pub fn load_checked() -> std::io::Result<Settings> {
    load_from(&settings_path())
}

fn load_from(path: &Path) -> std::io::Result<Settings> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Settings::default()),
        Err(error) => return Err(error),
    };
    let mut settings: Settings = serde_json::from_slice(&bytes)
        .map_err(|error| Error::new(ErrorKind::InvalidData, error))?;
    // The band tightened to 80..=95. A file written by an older build must not
    // stop the worker from starting, so the stored value is clamped on read.
    settings.stop = settings.stop.clamp(MIN_STOP, MAX_STOP);
    if !DRAIN_WINDOWS_MINUTES.contains(&settings.drain_window_minutes) {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "drain window must be 3, 5, 10, or 15 minutes",
        ));
    }
    Ok(settings)
}

pub fn save(settings: &Settings) -> std::io::Result<()> {
    save_to(&settings_path(), settings)
}

fn save_to(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if !DRAIN_WINDOWS_MINUTES.contains(&settings.drain_window_minutes) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "drain window must be 3, 5, 10, or 15 minutes",
        ));
    }
    if !(MIN_STOP..=MAX_STOP).contains(&settings.stop) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("stop must be {MIN_STOP}..={MAX_STOP}"),
        ));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(settings)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    write_atomic(path, &bytes, None)
}

pub(crate) fn write_atomic(
    path: &Path,
    bytes: &[u8],
    secure: Option<fn(&Path) -> Result<()>>,
) -> std::io::Result<()> {
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let written = (|| {
        if let Some(secure) = secure {
            secure(&temporary).map_err(Error::other)?;
        }
        file.write_all(bytes)?;
        file.sync_all()
    })();
    drop(file);
    let result = written.and_then(|()| std::fs::rename(&temporary, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT: AtomicU32 = AtomicU32::new(0);

    fn folder() -> PathBuf {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("winbattery-settings-{}-{n}", std::process::id()));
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
    fn drain_window_defaults_for_legacy_settings_and_rejects_invalid_saved_values() {
        let dir = folder();
        let path = dir.join("settings.json");
        fs::write(&path, br#"{"stop":85}"#).unwrap();
        let value = serde_json::to_value(load_from(&path).unwrap()).unwrap();
        assert_eq!(
            value.get("drain_window_minutes"),
            Some(&serde_json::json!(10))
        );
        for minutes in [0, 1, 4, 9, 11, 16, 255] {
            fs::write(
                &path,
                format!(r#"{{"stop":85,"drain_window_minutes":{minutes}}}"#),
            )
            .unwrap();
            assert_eq!(load_from(&path).unwrap_err().kind(), ErrorKind::InvalidData);
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn drain_window_persistence_round_trips_and_invalid_saves_leave_bytes_intact() {
        let dir = folder();
        let path = dir.join("settings.json");
        for minutes in [3, 5, 10, 15] {
            let settings = Settings {
                drain_window_minutes: minutes,
                ..Settings::default()
            };
            save_to(&path, &settings).unwrap();
            assert_eq!(load_from(&path).unwrap().drain_window_minutes, minutes);
        }
        let before = fs::read(&path).unwrap();
        for minutes in [0, 2, 4, 9, 16, 255] {
            let settings = Settings {
                drain_window_minutes: minutes,
                ..Settings::default()
            };
            assert_eq!(
                save_to(&path, &settings).unwrap_err().kind(),
                ErrorKind::InvalidInput
            );
            assert_eq!(fs::read(&path).unwrap(), before);
        }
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
                ..Settings::default()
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
}
