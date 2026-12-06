use serde::{Deserialize, Serialize};

pub type UnixMillis = u64;

/// The binary switch exposed by HP firmware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChargeMode {
    /// Firmware controls charging.
    Auto,
    /// Firmware is asked to stop charging.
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

/// A BIOS charge feature that is currently present on the machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BiosRuntimeState {
    pub feature: String,
    pub setting: String,
    pub status: Option<String>,
}

/// A snapshot of the battery and the firmware switch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChargeState {
    pub mode: ChargeMode,
    pub percent: u8,
    /// False when the platform reported no usable battery percentage.
    /// `percent` is then not a measurement and no decision may rely on it.
    #[serde(default = "default_true")]
    pub percent_known: bool,
    pub ac_online: bool,
    pub charging: bool,
    /// The firmware's discharge bit. Distinct from `!charging`: a pack can be
    /// neither charging nor discharging while a limit holds it.
    #[serde(default)]
    pub discharging: bool,
    pub charge_rate_mw: Option<i32>,
    #[serde(default)]
    pub remaining_seconds: Option<u32>,
    #[serde(default)]
    pub battery_temperature_celsius: Option<f32>,
    #[serde(default)]
    pub battery_temperature_read_at_ms: Option<u64>,
    /// Remaining capacity in the unit the battery class reports, and its full
    /// capacity when the class exposes one. The integer percent is too coarse
    /// to measure a slow charge; these are what the trend uses.
    #[serde(default)]
    pub remaining_mwh: Option<u32>,
    #[serde(default)]
    pub full_charge_mwh: Option<u32>,
    /// Windows' own `Win32_Battery.BatteryStatus` code, kept beside the
    /// firmware bit so a disagreement is recorded rather than smoothed.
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
            battery_temperature_celsius: None,
            battery_temperature_read_at_ms: None,
            remaining_mwh: None,
            full_charge_mwh: None,
            windows_code: None,
            bios: None,
            read_at_ms: now_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_battery_has_no_temperature_or_sensor_timestamp() {
        let state = ChargeState::unknown(20_000);
        assert_eq!(state.battery_temperature_celsius, None);
        assert_eq!(state.battery_temperature_read_at_ms, None);
        assert_eq!(state.read_at_ms, 20_000);
    }
}
