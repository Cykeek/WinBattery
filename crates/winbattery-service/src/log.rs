#[cfg(not(test))]
use std::io::Write;

/// Append a line to `%ProgramData%\WinBattery\service.log`.
///
/// A Windows service has no console, so file logging is the only way to see
/// startup failures and enforcement errors in the field.
#[cfg(not(test))]
pub fn line(message: impl AsRef<str>) {
    let path = crate::settings::settings_path().with_file_name("service.log");
    if let Err(error) = crate::settings::ensure_data_dir() {
        eprintln!("cannot secure data directory: {error:#}");
        return;
    }
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(file, "[{}] {}", winbattery_core::now_ms(), message.as_ref());
    }
}

#[cfg(test)]
pub fn line(_message: impl AsRef<str>) {}
