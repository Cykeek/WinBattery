use std::collections::{HashMap, HashSet};

use winbattery_core::appusage::{AppUsage, attribute};
use winbattery_core::charge::ChargeState;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::ProcessStatus::EnumProcesses;
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

const WINDOW_MS: u64 = 24 * 60 * 60 * 1000;

const MAX_PIDS: usize = 8192;

const UNITS_PER_MS: u64 = 10_000;

#[derive(Debug)]
pub struct AppUsageTracker {
    cpu_ms: HashMap<String, u64>,

    paths: HashMap<String, String>,

    last_pid_cpu_ms: HashMap<u32, u64>,

    drain_mwh: f64,

    last_percent: Option<u8>,
    window_start_ms: u64,
}

impl AppUsageTracker {
    pub fn new(now_ms: u64) -> Self {
        Self {
            cpu_ms: HashMap::new(),
            paths: HashMap::new(),
            last_pid_cpu_ms: HashMap::new(),
            drain_mwh: 0.0,
            last_percent: None,
            window_start_ms: now_ms,
        }
    }

    pub fn sample(&mut self, now_ms: u64, state: Option<&ChargeState>, capacity_mwh: Option<u32>) {
        if now_ms.saturating_sub(self.window_start_ms) >= WINDOW_MS {
            self.cpu_ms.clear();
            self.paths.clear();
            self.drain_mwh = 0.0;
            self.window_start_ms = now_ms;
        }
        self.sample_drain(state, capacity_mwh);
        self.sample_processes();
    }

    fn sample_drain(&mut self, state: Option<&ChargeState>, capacity_mwh: Option<u32>) {
        let Some(state) = state else {
            self.last_percent = None;
            return;
        };
        if !state.percent_known || state.percent > 100 || state.ac_online || !state.discharging {
            self.last_percent = None;
            return;
        }
        let capacity = capacity_mwh
            .or(state.full_charge_mwh)
            .filter(|mwh| *mwh > 0);
        if let Some(prev) = self.last_percent {
            if prev > state.percent {
                if let Some(capacity) = capacity {
                    let dropped = f64::from(prev - state.percent) / 100.0;
                    self.drain_mwh += dropped * f64::from(capacity);
                }
            }
        }
        self.last_percent = Some(state.percent);
    }

    fn sample_processes(&mut self) {
        let mut pids = vec![0u32; MAX_PIDS];
        let mut needed = 0u32;
        let bytes = (pids.len() * std::mem::size_of::<u32>()) as u32;

        if unsafe { EnumProcesses(pids.as_mut_ptr(), bytes, &mut needed) }.is_err() {
            return;
        }
        let count = ((needed as usize) / std::mem::size_of::<u32>()).min(pids.len());
        let mut seen: HashSet<u32> = HashSet::with_capacity(count);
        for &pid in &pids[..count] {
            if pid == 0 || !seen.insert(pid) {
                continue;
            }
            let Some((name, path, total_ms)) = read_process(pid) else {
                continue;
            };
            self.paths.insert(name.clone(), path);
            if let Some(&prev) = self.last_pid_cpu_ms.get(&pid) {
                if total_ms >= prev {
                    *self.cpu_ms.entry(name).or_insert(0) += total_ms - prev;
                }
            }
            self.last_pid_cpu_ms.insert(pid, total_ms);
        }
        self.last_pid_cpu_ms.retain(|pid, _| seen.contains(pid));
    }

    pub fn snapshot(&self, now_ms: u64) -> AppUsage {
        let cpu: Vec<(String, u64)> = self
            .cpu_ms
            .iter()
            .map(|(name, ms)| (name.clone(), *ms))
            .collect();
        attribute(
            cpu,
            &self.paths,
            self.drain_mwh,
            now_ms.saturating_sub(self.window_start_ms),
        )
    }
}

fn read_process(pid: u32) -> Option<(String, String, u64)> {
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let result = read_process_inner(handle);

    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

fn read_process_inner(handle: HANDLE) -> Option<(String, String, u64)> {
    let mut buf = [0u16; 260];
    let mut size = buf.len() as u32;

    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
    }
    .ok()?;
    let path = String::from_utf16_lossy(&buf[..size as usize]);
    let name = std::path::Path::new(&path)
        .file_name()
        .and_then(|file| file.to_str())
        .unwrap_or(&path)
        .to_ascii_lowercase();
    if name.is_empty() {
        return None;
    }
    let mut created = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exited = created;
    let mut kernel = created;
    let mut user = created;

    unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    let total_ms = (filetime_to_u64(kernel) + filetime_to_u64(user)) / UNITS_PER_MS;
    Some((name, path, total_ms))
}

fn filetime_to_u64(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

#[cfg(test)]
#[path = "tests/appusage.rs"]
mod tests;
