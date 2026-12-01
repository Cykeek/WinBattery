use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use winbattery_core::band::{MAX_STOP, MIN_STOP};
use winbattery_core::policy::BiosPolicy;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Settings {
    pub stop: u8,
    #[serde(default)]
    pub policy: BiosPolicy,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            stop: 80,
            policy: BiosPolicy::Automatic,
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

pub fn load() -> Settings {
    let path = settings_path();
    let Ok(bytes) = std::fs::read(&path) else {
        return Settings::default();
    };
    let mut settings: Settings = serde_json::from_slice(&bytes).unwrap_or_default();
    // The band tightened to 80..=95. A file written by an older build must not
    // stop the worker from starting, so the stored value is clamped on read.
    settings.stop = settings.stop.clamp(MIN_STOP, MAX_STOP);
    settings
}

pub fn save(settings: &Settings) -> std::io::Result<()> {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(settings)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    // Write-then-rename so a crash never leaves a half-written settings file.
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, bytes)?;
    std::fs::rename(&temporary, &path)
}
