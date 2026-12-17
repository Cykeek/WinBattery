use std::collections::HashMap;

use serde::{Deserialize, Serialize};

pub const TOP_APPS: usize = 5;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppUsageRow {
    pub name: String,

    #[serde(default)]
    pub exe_path: String,

    pub cpu_ms: u64,

    pub share: f32,

    pub energy_mwh: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppUsage {
    pub rows: Vec<AppUsageRow>,

    pub drain_mwh: f64,

    pub window_ms: u64,

    pub estimated: bool,
}

impl AppUsage {
    pub fn has_energy(&self) -> bool {
        self.drain_mwh > 0.0
    }
}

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
#[path = "tests/appusage.rs"]
mod tests;
