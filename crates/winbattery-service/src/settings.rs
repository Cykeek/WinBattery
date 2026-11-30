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

    // SYSTEM and Administrators full control, Users read/execute only. `P`
    // marks the DACL as protected so ProgramData's inherited entry is dropped.
    const SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)";

    let sddl: Vec<u16> = SDDL.encode_utf16().chain(std::iter::once(0)).collect();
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

    let path: Vec<u16> = dir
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
                dir.display()
            ));
        }
        Err(error) => {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(descriptor.0)));
            }
            return Err(anyhow::anyhow!(
                "reading DACL for {}: {error}",
                dir.display()
            ));
        }
    };

    unsafe {
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
    }

    if result.is_err() {
        return Err(anyhow::anyhow!(
            "securing {}: Win32 error {}",
            dir.display(),
            result.0
        ));
    }
    Ok(())
}

#[cfg(not(windows))]
fn secure_dir(_dir: &Path) -> Result<()> {
    Ok(())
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
