//! Development logging for the app.
//!
//! Compiled in only under the `dev-logs` feature (`build.ps1 -DevLogs`).
//! Events go to a bounded channel drained by one writer thread, so logging
//! can never block the UI or a pipe request; a full queue drops events and
//! the writer reports the drop count as its own line. Files rotate at 10 MiB
//! keeping five generations: `%LOCALAPPDATA%\WinBattery\app-dev.log[.N]`.

#[cfg(any(feature = "dev-logs", test))]
use std::fs::{File, OpenOptions};
#[cfg(any(feature = "dev-logs", test))]
use std::io::{BufWriter, Write};
#[cfg(any(feature = "dev-logs", test))]
use std::path::PathBuf;
#[cfg(feature = "dev-logs")]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(feature = "dev-logs")]
use std::sync::{OnceLock, mpsc};
#[cfg(feature = "dev-logs")]
use std::time::Duration;

use serde_json::Value;
use winbattery_core::devlog::{Level, LogContext, LogEvent};

#[cfg(feature = "dev-logs")]
pub const SOURCE: &str = "app";

#[cfg(feature = "dev-logs")]
const MAX_BYTES: u64 = 10 * 1024 * 1024;
#[cfg(feature = "dev-logs")]
const KEEP_FILES: usize = 5;
#[cfg(feature = "dev-logs")]
const CHANNEL_CAPACITY: usize = 8192;

#[cfg(feature = "dev-logs")]
static SENDER: OnceLock<mpsc::SyncSender<LogEvent>> = OnceLock::new();
#[cfg(feature = "dev-logs")]
static DROPPED: AtomicU64 = AtomicU64::new(0);

pub fn enabled() -> bool {
    cfg!(feature = "dev-logs")
}

pub fn init() {
    #[cfg(feature = "dev-logs")]
    {
        if SENDER.get().is_some() {
            return;
        }
        let (sender, receiver) = mpsc::sync_channel(CHANNEL_CAPACITY);
        let path = log_path();
        let _ = std::thread::Builder::new()
            .name("devlog-writer".into())
            .spawn(move || run_writer(receiver, path));
        let _ = SENDER.set(sender);
    }
}

pub fn flush() {
    #[cfg(feature = "dev-logs")]
    {
        if SENDER.get().is_some() {
            std::thread::sleep(Duration::from_millis(400));
        }
    }
}

#[cfg(feature = "dev-logs")]
pub fn log_path() -> PathBuf {
    if let Ok(override_path) = std::env::var("WINBATTERY_APP_LOG")
        && !override_path.is_empty()
    {
        return PathBuf::from(override_path);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("WinBattery").join("app-dev.log")
}

pub fn emit(mut event: LogEvent) {
    #[cfg(feature = "dev-logs")]
    {
        let Some(sender) = SENDER.get() else {
            return;
        };
        event.source = SOURCE.into();
        event.pid = std::process::id();
        if sender.try_send(event).is_err() {
            DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "dev-logs"))]
    {
        let _ = &mut event;
    }
}

pub fn detailed(
    level: Level,
    event: &str,
    message: impl Into<String>,
    code: Option<String>,
    duration_ms: Option<u64>,
    outcome: Option<&str>,
    fields: Value,
) {
    detailed_with_op(
        level,
        event,
        message,
        LogContext {
            code,
            op: None,
            dur_ms: duration_ms,
            outcome: outcome.map(str::to_string),
            fields,
        },
    );
}

pub fn detailed_with_op(
    level: Level,
    event: &str,
    message: impl Into<String>,
    context: LogContext,
) {
    let mut record = LogEvent::new(level, event, message);
    record.code = context.code;
    record.op = context.op;
    record.dur_ms = context.dur_ms;
    record.outcome = context.outcome;
    record.fields = context.fields;
    emit(record);
}

pub fn debug(event: &str, message: impl Into<String>) {
    detailed(Level::Debug, event, message, None, None, None, Value::Null);
}

pub fn info(event: &str, message: impl Into<String>) {
    detailed(Level::Info, event, message, None, None, None, Value::Null);
}

pub fn warn(event: &str, message: impl Into<String>) {
    detailed(Level::Warn, event, message, None, None, None, Value::Null);
}

pub fn error(event: &str, message: impl Into<String>) {
    detailed(Level::Error, event, message, None, None, None, Value::Null);
}

pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = if let Some(text) = info.payload().downcast_ref::<&str>() {
            (*text).to_string()
        } else if let Some(text) = info.payload().downcast_ref::<String>() {
            text.clone()
        } else {
            "unknown panic payload".to_string()
        };
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
        detailed(
            Level::Error,
            "app.panic",
            payload,
            None,
            None,
            Some("panic"),
            serde_json::json!({"location": location}),
        );
        previous(info);
    }));
}

pub fn spawn_dev_console() {
    #[cfg(feature = "dev-logs")]
    {
        use std::os::windows::ffi::OsStrExt;

        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{PCWSTR, w};

        if std::env::var_os("BG_INSTANCE").is_some() {
            return;
        }
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let viewer = exe.with_file_name("winbattery-devlog.exe");
        if !viewer.exists() {
            return;
        }
        // This app is a windows-subsystem binary, so it owns no console and its
        // standard handles are invalid. A child started through Command would
        // inherit those handles and print into nothing, leaving a titled but
        // empty console window. ShellExecuteW opens the viewer through the
        // shell, which gives it a real console and valid stdout.
        let file: Vec<u16> = viewer
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let directory: Vec<u16> = viewer
            .parent()
            .map(|parent| {
                parent
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect()
            })
            .unwrap_or_default();
        let started = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(file.as_ptr()),
                PCWSTR::null(),
                if directory.is_empty() {
                    PCWSTR::null()
                } else {
                    PCWSTR(directory.as_ptr())
                },
                SW_SHOWNORMAL,
            )
        };
        let code = started.0 as isize;
        if code <= 32 {
            crate::log::detailed(
                Level::Warn,
                "app.dev_console_failed",
                format!("the log console did not open (ShellExecuteW returned {code})"),
                None,
                None,
                Some("failed"),
                serde_json::json!({"code": code}),
            );
        }
    }
}

#[cfg(feature = "dev-logs")]
fn run_writer(receiver: mpsc::Receiver<LogEvent>, path: PathBuf) {
    let mut writer = RotatingWriter::new(path, MAX_BYTES, KEEP_FILES);
    let mut reported_drops = 0u64;
    loop {
        match receiver.recv_timeout(Duration::from_millis(250)) {
            Ok(event) => {
                let mut line = event.to_json_line();
                line.push('\n');
                if writer.write_line(&line).is_err() {
                    writer.invalidate();
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let dropped = DROPPED.load(Ordering::Relaxed);
                if dropped > reported_drops {
                    let count = dropped - reported_drops;
                    reported_drops = dropped;
                    let mut event = LogEvent::new(
                        Level::Warn,
                        "log.dropped",
                        format!("{count} log events dropped, queue full"),
                    );
                    event.source = SOURCE.into();
                    event.pid = std::process::id();
                    event.fields =
                        serde_json::json!({"dropped_count": count, "dropped_total": dropped});
                    let mut line = event.to_json_line();
                    line.push('\n');
                    if writer.write_line(&line).is_err() {
                        writer.invalidate();
                    }
                }
                writer.flush();
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                writer.flush();
                break;
            }
        }
    }
}

#[cfg(any(feature = "dev-logs", test))]
fn rotated_path(path: &std::path::Path, generation: usize) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{generation}"));
    PathBuf::from(name)
}

#[cfg(any(feature = "dev-logs", test))]
struct RotatingWriter {
    path: PathBuf,
    max_bytes: u64,
    keep: usize,
    file: Option<BufWriter<File>>,
    size: u64,
}

#[cfg(any(feature = "dev-logs", test))]
impl RotatingWriter {
    fn new(path: PathBuf, max_bytes: u64, keep: usize) -> Self {
        Self {
            path,
            max_bytes,
            keep,
            file: None,
            size: 0,
        }
    }

    #[cfg(feature = "dev-logs")]
    fn invalidate(&mut self) {
        self.file = None;
        self.size = 0;
    }

    fn ensure_open(&mut self) -> std::io::Result<()> {
        if self.file.is_some() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        self.size = file.metadata().map(|meta| meta.len()).unwrap_or(0);
        self.file = Some(BufWriter::new(file));
        Ok(())
    }

    fn write_line(&mut self, line: &str) -> std::io::Result<()> {
        self.ensure_open()?;
        if self.size > 0 && self.size + line.len() as u64 > self.max_bytes {
            self.rotate();
            self.ensure_open()?;
        }
        let file = self.file.as_mut().expect("writer open");
        file.write_all(line.as_bytes())?;
        self.size += line.len() as u64;
        Ok(())
    }

    fn rotate(&mut self) {
        self.file = None;
        self.size = 0;
        if self.keep == 0 {
            let _ = std::fs::remove_file(&self.path);
            return;
        }
        let oldest = rotated_path(&self.path, self.keep);
        let _ = std::fs::remove_file(&oldest);
        for generation in (1..self.keep).rev() {
            let source = rotated_path(&self.path, generation);
            let destination = rotated_path(&self.path, generation + 1);
            let _ = std::fs::remove_file(&destination);
            let _ = std::fs::rename(&source, &destination);
        }
        let first = rotated_path(&self.path, 1);
        let _ = std::fs::remove_file(&first);
        let _ = std::fs::rename(&self.path, &first);
    }

    fn flush(&mut self) {
        if let Some(file) = self.file.as_mut() {
            let _ = file.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "winbattery-devlog-{name}-{}-{stamp}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn rotating_writer_bounds_files_and_keeps_newest_lines() {
        let base = scratch("rotation");
        let path = base.join("nested").join("app-dev.log");
        let mut writer = RotatingWriter::new(path.clone(), 200, 3);
        for index in 0..120 {
            writer
                .write_line(&format!("line-{index:03} {}\n", "x".repeat(20)))
                .expect("write");
        }
        writer.flush();
        let newest = std::fs::read_to_string(&path).expect("newest log");
        assert!(
            newest.contains("line-119"),
            "newest lines retained: {newest}"
        );
        assert!(!newest.contains("line-000"), "oldest lines rotated away");
        for generation in 1..=3 {
            let rotated = rotated_path(&path, generation);
            assert!(rotated.exists(), "generation {generation} retained");
            assert!(std::fs::metadata(&rotated).expect("meta").len() <= 200 + 64);
        }
        assert!(!rotated_path(&path, 4).exists(), "generations bounded");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rotating_writer_creates_missing_parent_and_recovers_after_rotation() {
        let base = scratch("parent");
        let path = base.join("deep").join("deeper").join("app-dev.log");
        let mut writer = RotatingWriter::new(path.clone(), 40, 2);
        writer
            .write_line("first line that is long\n")
            .expect("write");
        writer
            .write_line("second line that is long\n")
            .expect("write");
        writer.flush();
        assert!(rotated_path(&path, 1).exists());
        let _ = std::fs::remove_dir_all(&base);
    }
}
