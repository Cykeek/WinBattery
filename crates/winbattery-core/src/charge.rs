use serde::{Deserialize, Serialize};

pub type UnixMillis = u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChargeMode {
    Auto,

    Inhibit,
}

impl ChargeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Inhibit => "inhibit",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiosRuntimeState {
    pub feature: String,
    pub setting: String,
    pub status: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChargeState {
    pub mode: ChargeMode,
    pub percent: u8,

    #[serde(default = "default_true")]
    pub percent_known: bool,
    pub ac_online: bool,
    pub charging: bool,

    #[serde(default)]
    pub discharging: bool,

    pub charge_rate_mw: Option<i32>,
    #[serde(default)]
    pub remaining_seconds: Option<u32>,

    #[serde(default)]
    pub remaining_mwh: Option<u32>,
    #[serde(default)]
    pub full_charge_mwh: Option<u32>,

    #[serde(default)]
    pub windows_code: Option<u16>,
    pub bios: Option<BiosRuntimeState>,
    pub read_at_ms: UnixMillis,
}

fn default_true() -> bool {
    true
}

impl ChargeState {
    pub fn unknown(now_ms: UnixMillis) -> Self {
        Self {
            mode: ChargeMode::Auto,
            percent: 0,
            percent_known: false,
            ac_online: false,
            charging: false,
            discharging: false,
            charge_rate_mw: None,
            remaining_seconds: None,
            remaining_mwh: None,
            full_charge_mwh: None,
            windows_code: None,
            bios: None,
            read_at_ms: now_ms,
        }
    }
}

#[cfg(test)]
#[path = "tests/charge.rs"]
mod tests;
