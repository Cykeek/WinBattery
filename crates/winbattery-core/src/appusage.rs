//! Per-app usage: measured CPU time, attributed against the machine's
//! measured discharge.
//!
//! Windows' own per-app battery feed (SRUM) is absent on hardened machines
//! and unusable on others, so the service measures what it can: each process's
//! CPU time (kernel + user) is read every tick, and the pack's discharge is
//! measured separately. The two are combined into a per-app estimate.
//!
//! The total is measured; the split is a model. `estimated` is therefore
//! always true and the UI must never present a row as measured energy.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// How many apps the Home card shows.
pub const TOP_APPS: usize = 5;

/// One app's slice of the sampling window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppUsageRow {
    /// Executable base name, e.g. "chrome.exe" — the identity kept for the row.
    pub name: String,
    /// Full path to the executable, so the app can extract its real icon. Empty
    /// when the path could not be read; the card then falls back to a monogram.
    /// Additive: old snapshots without it decode to an empty string.
    #[serde(default)]
    pub exe_path: String,
    /// Measured CPU time (kernel + user) over the window, in milliseconds.
    pub cpu_ms: u64,
    /// This app's fraction of the window's total CPU time, 0.0..=1.0.
    pub share: f32,
    /// Estimated energy: measured window drain weighted by `share`.
    pub energy_mwh: f64,
}

/// What the service can say about per-app usage.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppUsage {
    /// Top apps by CPU time, descending. Empty until the window has CPU time.
    pub rows: Vec<AppUsageRow>,
    /// Discharge the window measured, in mWh. Zero means none was measured:
    /// the rows (if any) then carry CPU time only, never an energy claim.
    pub drain_mwh: f64,
    /// Milliseconds the window spans.
    pub window_ms: u64,
    /// Always true: the rows are an attribution of measured drain, never a
    /// direct measurement of per-app energy.
    pub estimated: bool,
}

impl AppUsage {
    /// True once there is measured drain to attribute, i.e. the energy column
    /// is meaningful. Until then the card shows CPU time, not a fake zero.
    pub fn has_energy(&self) -> bool {
        self.drain_mwh > 0.0
    }
}

/// Attribute measured drain across apps by their measured CPU time.
///
/// Pure: no Windows, so the ranking and the estimate are testable. Keeps the
/// [`TOP_APPS`] largest by CPU time, ties broken by name for a stable order.
/// `paths` maps an exe base name to its full path, carried onto the row so the
/// app can pull the real icon; a missing entry leaves `exe_path` empty.
pub fn attribute(
    cpu_ms: Vec<(String, u64)>,
    paths: &HashMap<String, String>,
    drain_mwh: f64,
    window_ms: u64,
) -> AppUsage {
    let total: u64 = cpu_ms.iter().map(|(_, ms)| *ms).sum();
    if total == 0 {
        return AppUsage {
            rows: Vec::new(),
            drain_mwh,
            window_ms,
            estimated: true,
        };
    }
    let mut ranked = cpu_ms;
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let rows = ranked
        .into_iter()
        .take(TOP_APPS)
        .map(|(name, ms)| {
            let share = ms as f64 / total as f64;
            AppUsageRow {
                exe_path: paths.get(&name).cloned().unwrap_or_default(),
                name,
                cpu_ms: ms,
                share: share as f32,
                energy_mwh: share * drain_mwh,
            }
        })
        .collect();
    AppUsage {
        rows,
        drain_mwh,
        window_ms,
        estimated: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row<'a>(usage: &'a AppUsage, name: &str) -> &'a AppUsageRow {
        usage
            .rows
            .iter()
            .find(|row| row.name == name)
            .expect("row present")
    }

    #[test]
    fn ranks_by_cpu_and_splits_measured_drain() {
        let paths = HashMap::from([("a.exe".to_string(), r"C:\Apps\a\a.exe".to_string())]);
        let usage = attribute(
            vec![
                ("b.exe".into(), 300),
                ("a.exe".into(), 600),
                ("c.exe".into(), 100),
            ],
            &paths,
            1000.0,
            3_600_000,
        );
        assert_eq!(usage.rows[0].name, "a.exe");
        assert_eq!(usage.rows[1].name, "b.exe");
        // The path is carried onto the row so the app can pull the real icon;
        // an app with no known path keeps an empty one (monogram fallback).
        assert_eq!(row(&usage, "a.exe").exe_path, r"C:\Apps\a\a.exe");
        assert!(row(&usage, "b.exe").exe_path.is_empty());
        // a.exe owns 600 of 1000 CPU ms, so 60% of the measured drain.
        assert!((row(&usage, "a.exe").energy_mwh - 600.0).abs() < 1e-6);
        assert!((row(&usage, "b.exe").energy_mwh - 300.0).abs() < 1e-6);
        assert!((row(&usage, "c.exe").energy_mwh - 100.0).abs() < 1e-6);
        assert!((row(&usage, "c.exe").share - 0.1).abs() < 1e-6);
        assert!(usage.estimated && usage.has_energy());
    }

    #[test]
    fn caps_at_top_five() {
        let cpu = (0..9)
            .map(|i| (format!("{i}.exe"), (9 - i) as u64))
            .collect();
        let usage = attribute(cpu, &HashMap::new(), 0.0, 60_000);
        assert_eq!(usage.rows.len(), TOP_APPS);
        assert_eq!(usage.rows[0].name, "0.exe");
    }

    #[test]
    fn no_cpu_time_yields_no_rows_and_no_energy_claim() {
        let usage = attribute(vec![], &HashMap::new(), 0.0, 60_000);
        assert!(usage.rows.is_empty());
        assert!(!usage.has_energy());
        assert!(usage.estimated, "still an attribution, even when empty");
    }

    #[test]
    fn cpu_time_without_drain_is_shown_as_share_only() {
        // On AC nothing discharges, so every attributed energy is zero — the
        // card must fall back to CPU share rather than print a fake 0 Wh.
        let usage = attribute(
            vec![("a.exe".into(), 50), ("b.exe".into(), 50)],
            &HashMap::new(),
            0.0,
            60_000,
        );
        assert!(!usage.has_energy());
        assert_eq!(usage.rows[0].energy_mwh, 0.0);
        assert!((usage.rows[0].share - 0.5).abs() < 1e-6);
    }
}
