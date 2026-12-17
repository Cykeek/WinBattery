use std::io::{Error, ErrorKind, Write};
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

pub fn ensure_data_dir() -> Result<PathBuf> {
    let dir = data_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    secure_dir(&dir)?;
    Ok(dir)
}

#[cfg(windows)]
fn secure_dir(dir: &Path) -> Result<()> {
    apply_sddl(dir, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)")
}

#[cfg(windows)]
pub(crate) fn secure_record(file: &Path) -> Result<()> {
    apply_sddl(file, "D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;BU)")
}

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
#[path = "tests/settings_acl.rs"]
mod acl_tests;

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

    settings.stop = settings.stop.clamp(MIN_STOP, MAX_STOP);
    Ok(settings)
}

pub fn save(settings: &Settings) -> std::io::Result<()> {
    save_to(&settings_path(), settings)
}

fn save_to(path: &Path, settings: &Settings) -> std::io::Result<()> {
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
#[path = "tests/settings.rs"]
mod tests;
