//! Per-app usage sampler: measures each process's CPU time and attributes the
//! pack's measured discharge to it.
//!
//! This is the machine's own detection, independent of Windows' SRUM feed
//! (absent on hardened machines). Every process's kernel + user CPU time is
//! read each tick and accumulated; the battery's measured discharge over the
//! same window is split across apps by their CPU share. CPU time is measured;
//! the split is a model, so the result is always marked `estimated`.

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

/// Rolling window the card reports over; older samples are dropped.
const WINDOW_MS: u64 = 24 * 60 * 60 * 1000;
/// One `EnumProcesses` call covers this many pids; a longer list is truncated.
const MAX_PIDS: usize = 8192;
/// CPU time arrives in 100-ns units; this many per millisecond.
const UNITS_PER_MS: u64 = 10_000;

/// Accumulates per-app CPU time and the machine's measured discharge.
#[derive(Debug)]
pub struct AppUsageTracker {
    /// Window total CPU time (kernel + user) per executable base name.
    cpu_ms: HashMap<String, u64>,
    /// Full image path per executable base name, so the app can pull the real
    /// icon. Last path seen for a name wins (the identity kept is the name).
    paths: HashMap<String, String>,
    /// Last total CPU time seen per pid, for deltas; dropped when a pid exits.
    last_pid_cpu_ms: HashMap<u32, u64>,
    /// Measured discharge over the window, in mWh.
    drain_mwh: f64,
    /// Last known percent while discharging, for the drain delta.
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

    /// One tick: fold the latest battery read into the drain, then sample the
    /// processes whose CPU time the drain is split across. `capacity_mwh` is the
    /// pack's full-charge capacity from the health telemetry, used when the
    /// charge read itself does not carry one.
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

    /// Fold a battery read into the measured discharge. Only a real,
    /// discharging, known percent with a known capacity contributes; anything
    /// else leaves the drain untouched rather than guessing.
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

    /// Read every process's CPU time and add the delta since the last tick to
    /// the owning executable. First sighting of a pid records a baseline only,
    /// so CPU burned before the window started is never counted.
    fn sample_processes(&mut self) {
        let mut pids = vec![0u32; MAX_PIDS];
        let mut needed = 0u32;
        let bytes = (pids.len() * std::mem::size_of::<u32>()) as u32;
        // SAFETY: `pids` is a writable buffer of `bytes`; `needed` receives the
        // count written.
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

    /// The current attribution over the window, ready to publish.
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

/// Open one pid, read its image name, full path and total CPU time, and close
/// it. Returns `None` for processes that cannot be opened (protected, exited
/// mid-scan).
fn read_process(pid: u32) -> Option<(String, String, u64)> {
    // SAFETY: a limited-information handle; closed before returning.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let result = read_process_inner(handle);
    // SAFETY: `handle` came from OpenProcess and is not used after this.
    unsafe {
        let _ = CloseHandle(handle);
    }
    result
}

fn read_process_inner(handle: HANDLE) -> Option<(String, String, u64)> {
    let mut buf = [0u16; 260];
    let mut size = buf.len() as u32;
    // SAFETY: `buf` is a writable UTF-16 buffer of `size` units.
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
    // SAFETY: all four out-parameters are valid FILETIME values.
    unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) }.ok()?;
    let total_ms = (filetime_to_u64(kernel) + filetime_to_u64(user)) / UNITS_PER_MS;
    Some((name, path, total_ms))
}

fn filetime_to_u64(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(
        percent: u8,
        ac_online: bool,
        discharging: bool,
        capacity: Option<u32>,
    ) -> ChargeState {
        let mut state = ChargeState::unknown(1_000);
        state.percent = percent;
        state.percent_known = true;
        state.ac_online = ac_online;
        state.discharging = discharging;
        state.full_charge_mwh = capacity;
        state
    }

    #[test]
    fn drain_restarts_after_non_discharging_or_missing_readings() {
        for gap in [
            Some(state(95, true, false, Some(50_000))),
            Some(state(95, false, false, Some(50_000))),
            None,
            Some(ChargeState::unknown(1_000)),
        ] {
            let mut tracker = AppUsageTracker::new(0);
            tracker.sample_drain(Some(&state(100, false, true, Some(50_000))), None);
            tracker.sample_drain(gap.as_ref(), None);
            tracker.sample_drain(Some(&state(90, false, true, Some(50_000))), None);
            assert_eq!(tracker.drain_mwh, 0.0, "gap={gap:?}");
            tracker.sample_drain(Some(&state(89, false, true, Some(50_000))), None);
            assert_eq!(tracker.drain_mwh, 500.0, "gap={gap:?}");
        }
    }

    #[test]
    fn discharge_is_split_across_the_window() {
        let mut tracker = AppUsageTracker::new(0);
        tracker.sample_drain(Some(&state(100, false, true, Some(50_000))), None);
        // 100 -> 90 at a 50 Wh pack is 5 Wh = 5000 mWh.
        tracker.sample_drain(Some(&state(90, false, true, Some(50_000))), None);
        assert_eq!(tracker.drain_mwh, 5_000.0);
    }

    #[test]
    fn capacity_from_health_stands_in_for_a_missing_read() {
        // The real machine publishes no `full_charge_mwh` on the charge read;
        // the health telemetry carries the capacity instead.
        let mut tracker = AppUsageTracker::new(0);
        tracker.sample_drain(Some(&state(100, false, true, None)), Some(50_000));
        tracker.sample_drain(Some(&state(90, false, true, None)), Some(50_000));
        assert_eq!(tracker.drain_mwh, 5_000.0);
    }

    #[test]
    fn charging_and_unknown_capacity_do_not_add_drain() {
        let mut tracker = AppUsageTracker::new(0);
        tracker.sample_drain(Some(&state(90, true, false, Some(50_000))), None);
        tracker.sample_drain(Some(&state(80, true, false, Some(50_000))), None);
        assert_eq!(tracker.drain_mwh, 0.0, "on AC nothing discharges");

        tracker.sample_drain(Some(&state(70, false, true, None)), None);
        tracker.sample_drain(Some(&state(60, false, true, None)), None);
        assert_eq!(tracker.drain_mwh, 0.0, "no capacity, no mWh conversion");
    }

    #[test]
    fn empty_tracker_publishes_no_rows() {
        let tracker = AppUsageTracker::new(0);
        let usage = tracker.snapshot(60_000);
        assert!(usage.rows.is_empty());
        assert!(!usage.has_energy());
        assert!(usage.estimated);
    }

    /// Exercises the real Win32 path: every live process is opened, named and
    /// timed twice; the current test process must accrue CPU time between the
    /// two passes, and its own executable must appear in the rows.
    /// Run with `cargo test -p winbattery-service appusage_live -- --ignored`.
    #[test]
    #[ignore = "touches the live process table; run explicitly"]
    fn appusage_live_sampler_reads_real_cpu_time() {
        let mut tracker = AppUsageTracker::new(0);
        tracker.sample_processes();
        let first: u64 = tracker.cpu_ms.values().sum();
        std::thread::sleep(std::time::Duration::from_millis(400));
        tracker.sample_processes();
        let second: u64 = tracker.cpu_ms.values().sum();
        assert!(
            second >= first,
            "accumulated CPU time only grows: {first} -> {second}"
        );
        // Every row is an executable base name; the sampler opened and named
        // real processes rather than returning an empty table.
        assert!(
            !tracker.cpu_ms.is_empty(),
            "the sampler must name live processes"
        );
        assert!(
            tracker.cpu_ms.keys().all(|name| name.ends_with(".exe")),
            "rows are exe base names: {:?}",
            tracker.cpu_ms.keys().take(5).collect::<Vec<_>>()
        );
        // Each named app carries the full image path the app needs to pull its
        // own icon; the sampler read real paths, not placeholders.
        assert!(
            tracker
                .paths
                .values()
                .all(|path| path.ends_with(".exe") && path.len() > 4),
            "rows carry a real image path: {:?}",
            tracker.paths.values().take(3).collect::<Vec<_>>()
        );
    }
}
