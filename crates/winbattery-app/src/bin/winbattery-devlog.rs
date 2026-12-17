use std::fs::File;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::w;

const TAIL_BYTES: u64 = 64 * 1024;
const STALE_AFTER: Duration = Duration::from_secs(120);

struct Tail {
    label: &'static str,
    path: PathBuf,
    offset: u64,
    waiting: bool,
    positioned: bool,
    stale_reported: bool,
}

fn next_offset(current: u64, len: u64) -> u64 {
    if len < current { 0 } else { current }
}

fn initial_offset(len: u64, sample: &[u8]) -> u64 {
    let start = len.saturating_sub(sample.len() as u64);
    match sample.iter().position(|byte| *byte == b'\n') {
        Some(index) => start + index as u64 + 1,
        None => len,
    }
}

impl Tail {
    fn new(label: &'static str, path: PathBuf) -> Self {
        Self {
            label,
            path,
            offset: 0,
            waiting: false,
            positioned: false,
            stale_reported: false,
        }
    }

    fn poll(&mut self, color: bool) -> Vec<String> {
        let mut lines = Vec::new();
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(_) => {
                if !self.waiting {
                    self.waiting = true;
                    lines.push(format!(
                        "[{}] waiting for {} (not created yet)",
                        self.label,
                        self.path.display()
                    ));
                }
                return lines;
            }
        };
        if self.waiting {
            self.waiting = false;
            lines.push(format!(
                "[{}] following {}",
                self.label,
                self.path.display()
            ));
        }
        let meta = file.metadata().ok();
        let len = meta.as_ref().map(|meta| meta.len()).unwrap_or(0);
        if !self.positioned {
            self.positioned = true;
            if len > TAIL_BYTES {
                use std::io::Seek;
                let _ = file.seek(std::io::SeekFrom::Start(len - TAIL_BYTES));
                let mut sample = Vec::new();
                let _ = file.read_to_end(&mut sample);
                self.offset = initial_offset(len, &sample);
                lines.push(format!(
                    "[{}] showing only the last {TAIL_BYTES} bytes of {} ({len} bytes total); earlier lines skipped",
                    self.label,
                    self.path.display()
                ));
            }
            if !self.stale_reported
                && let Some(modified) = meta.and_then(|meta| meta.modified().ok())
            {
                let age = std::time::SystemTime::now()
                    .duration_since(modified)
                    .unwrap_or_default();
                if age > STALE_AFTER {
                    self.stale_reported = true;
                    lines.push(format!(
                        "[{}] {} not updated for {}s; the writer may not be running a dev-logs build",
                        self.label,
                        self.path.display(),
                        age.as_secs()
                    ));
                }
            }
        }
        let resumed = next_offset(self.offset, len);
        if resumed != self.offset {
            self.offset = resumed;
            lines.push(format!(
                "[{}] {} rotated or truncated; resuming from the start",
                self.label,
                self.path.display()
            ));
        }
        if len == self.offset {
            return lines;
        }
        use std::io::Seek;
        let _ = file.seek(std::io::SeekFrom::Start(self.offset));
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            return lines;
        }
        let mut start = 0usize;
        let mut consumed = 0u64;
        for (index, byte) in bytes.iter().enumerate() {
            if *byte == b'\n' {
                let raw = String::from_utf8_lossy(&bytes[start..=index]);
                let raw = raw.trim_end();
                if !raw.is_empty() {
                    lines.push(format_line(self.label, raw, color));
                }
                start = index + 1;
                consumed = (index + 1) as u64;
            }
        }
        self.offset += consumed;
        lines
    }
}

fn field_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Null => "null".to_string(),
        other => other.to_string(),
    }
}

fn severity_color(level: &str) -> &'static str {
    match level {
        "ERROR" => "\x1b[91m",
        "WARN" => "\x1b[33m",
        "INFO" => "\x1b[36m",
        "DEBUG" => "\x1b[90m",
        _ => "",
    }
}

fn format_line(label: &str, raw: &str, color: bool) -> String {
    let trimmed = raw.trim();
    let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
        return format!("[{label}] {trimmed}");
    };
    let ts = value
        .get("ts")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| {
            value
                .get("ts_ms")
                .map(field_text)
                .unwrap_or_else(|| "?".to_string())
        });
    let level = value
        .get("level")
        .and_then(Value::as_str)
        .unwrap_or("?")
        .to_uppercase();
    let event = value.get("event").and_then(Value::as_str).unwrap_or("?");
    let message = value.get("message").and_then(Value::as_str).unwrap_or("");
    let mut context: Vec<String> = Vec::new();
    if let Some(op) = value.get("op").filter(|v| !v.is_null()) {
        context.push(format!("op={}", field_text(op)));
    }
    if let Some(duration) = value.get("dur_ms").filter(|v| !v.is_null()) {
        context.push(format!("dur={}ms", field_text(duration)));
    }
    if let Some(outcome) = value.get("outcome").filter(|v| !v.is_null()) {
        context.push(format!("outcome={}", field_text(outcome)));
    }
    if let Some(code) = value.get("code").filter(|v| !v.is_null()) {
        context.push(format!("code={}", field_text(code)));
    }
    if let Some(fields) = value.get("fields").and_then(Value::as_object) {
        for (key, field) in fields {
            context.push(format!("{key}={}", field_text(field)));
        }
    }
    let mut line = format!("[{label}] {ts} {level:<5} {event}");
    if !message.is_empty() {
        line.push(' ');
        line.push_str(message);
    }
    if !context.is_empty() {
        line.push_str(" | ");
        line.push_str(&context.join(" "));
    }
    if color && !severity_color(&level).is_empty() {
        return format!("{}{line}\x1b[0m", severity_color(&level));
    }
    line
}

fn app_log_path() -> PathBuf {
    if let Ok(path) = std::env::var("WINBATTERY_APP_LOG")
        && !path.is_empty()
    {
        return PathBuf::from(path);
    }
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("WinBattery").join("app-dev.log")
}

fn service_log_path() -> PathBuf {
    if let Ok(path) = std::env::var("WINBATTERY_SERVICE_LOG")
        && !path.is_empty()
    {
        return PathBuf::from(path);
    }
    let base = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
    base.join("WinBattery").join("service-dev.log")
}

fn enable_virtual_terminal() -> bool {
    use windows::Win32::System::Console::{
        CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle,
        STD_OUTPUT_HANDLE, SetConsoleMode,
    };
    unsafe {
        let Ok(handle) = GetStdHandle(STD_OUTPUT_HANDLE) else {
            return false;
        };
        let mut mode = CONSOLE_MODE(0);
        if GetConsoleMode(handle, &mut mode).is_err() {
            return false;
        }
        SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING).is_ok()
    }
}

fn claim_viewer() -> Option<HANDLE> {
    match unsafe { CreateMutexW(None, true, w!("Local\\WinBattery.DevLog")) } {
        Ok(handle) => {
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                let _ = unsafe { CloseHandle(handle) };
                None
            } else {
                Some(handle)
            }
        }
        Err(_) => None,
    }
}

fn main() {
    unsafe {
        use windows::Win32::System::Console::SetConsoleTitleW;
        let _ = SetConsoleTitleW(w!("logger"));
    }
    if std::env::args().any(|arg| arg == "--help" || arg == "-h") {
        println!("WinBattery development log viewer");
        println!("Usage: winbattery-devlog [--help]");
        println!("Tails WINBATTERY_APP_LOG and WINBATTERY_SERVICE_LOG, or the default");
        println!("%LOCALAPPDATA%\\WinBattery\\app-dev.log and");
        println!("%ProgramData%\\WinBattery\\service-dev.log. Closing this window");
        println!("exits only the viewer; the app and service keep running.");
        return;
    }
    let Some(_claim) = claim_viewer() else {
        println!("WinBattery dev log viewer is already running in another window.");
        return;
    };
    let mut tails = vec![
        Tail::new("APP", app_log_path()),
        Tail::new("SVC", service_log_path()),
    ];
    println!("WinBattery development log viewer");
    for tail in &tails {
        println!("  {} -> {}", tail.label, tail.path.display());
    }
    println!("Closing this window or pressing Ctrl+C exits only this viewer.");
    println!("---");
    let color = enable_virtual_terminal();
    use std::io::Write;
    loop {
        for tail in &mut tails {
            for line in tail.poll(color) {
                println!("{line}");
            }
        }
        let _ = std::io::stdout().flush();
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(test)]
#[path = "../tests/winbattery-devlog.rs"]
mod tests;
