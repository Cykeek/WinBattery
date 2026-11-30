//! HP firmware provider.
//!
//! Protocol was verified on an HP Laptop 15-fc0xxx (board 8B2F, BIOS F.25):
//!   - `root\wmi:hpqBIntM` exposes `hpqBIOSInt4`.
//!   - `InData` is an embedded `hpqBDataIn` instance.
//!   - `Command` 1 reads, 2 writes; `CommandType` 0x2B; `Size` 4.
//!   - `hpqBData` is a little-endian u32 with the mode in bits 15:8:
//!     0x0000 = auto, 0x0500 = inhibit charging.
//!   - `OutData` is a `hpqBDataOut4` with `rwReturnCode`, `Sign` and `Data`.
//!
//! Sending a raw 4-byte 0/1/5 without the mode shift is a silent no-op. The
//! provider always verifies with a read-back.

use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

use winbattery_core::bios::{BiosInventory, BiosSetting};
use winbattery_core::charge::{BiosRuntimeState, ChargeMode, ChargeState};
use winbattery_core::classify::charge_features;
use winbattery_core::provider::{Capabilities, ChargeControl, ProviderError};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use crate::wmi::WmiConnection;

const HP_NAMESPACE: &str = r"root\wmi";
const HP_BIOS_NAMESPACE: &str = r"root\HP\InstrumentedBIOS";
const CIMV2_NAMESPACE: &str = r"root\cimv2";

const COMMAND_READ: u32 = 1;
const COMMAND_WRITE: u32 = 2;
const COMMAND_TYPE: u32 = 0x2B;
const DATA_SIZE: u32 = 4;
const SIGN: &[u8] = b"SECU";
const PASS: &[u8] = b"PASS";

// The reply's first data byte is the charge state, not only the switch: on
// this machine 0x00 is idle, 0x01 charging on the adapter, 0x02 on battery,
// and 0x04 after an inhibit write is accepted (the read-back that earns a
// `write_ok`). Only 0x04 means inhibited; the rest permit charging.
const PHASE_IDLE: u8 = 0x00;
const PHASE_CHARGING: u8 = 0x01;
const PHASE_BATTERY: u8 = 0x02;
const PHASE_INHIBIT: u8 = 0x04;

/// Last phase byte that was not recognised, so the warning is written once per
/// value instead of every five second tick.
static UNKNOWN_PHASE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0xFF);

const MODE_AUTO: u32 = 0x0000;
const MODE_INHIBIT: u32 = 0x0500;

const INVENTORY_TTL_MS: u64 = 5 * 60 * 1000;

#[derive(Debug)]
struct HpReply {
    return_code: u32,
    sign: Vec<u8>,
    data: Vec<u8>,
}

#[derive(Debug)]
struct PowerTelemetry {
    percent: u8,
    percent_known: bool,
    ac_online: bool,
    charging: bool,
    discharging: bool,
    charge_rate_mw: Option<i32>,
    remaining_mwh: Option<u32>,
    full_charge_mwh: Option<u32>,
    windows_code: Option<u16>,
}

pub struct HpProvider {
    wmi: WmiConnection,
    bios_wmi: WmiConnection,
    cimv2: WmiConnection,
    int_instance_path: String,
    cached_inventory: Option<(BiosInventory, u64)>,
}

impl HpProvider {
    pub fn new() -> Result<Self, ProviderError> {
        let wmi = WmiConnection::connect(HP_NAMESPACE)
            .map_err(|e| ProviderError::Unavailable(format!("root\\wmi: {e}")))?;
        let bios_wmi = WmiConnection::connect(HP_BIOS_NAMESPACE)
            .map_err(|e| ProviderError::Unavailable(format!("{HP_BIOS_NAMESPACE}: {e}")))?;
        let cimv2 = WmiConnection::connect(CIMV2_NAMESPACE)
            .map_err(|e| ProviderError::Unavailable(format!("{CIMV2_NAMESPACE}: {e}")))?;

        let int_instance_path = wmi
            .query("SELECT __PATH FROM hpqBIntM")
            .ok()
            .and_then(|rows| rows.first().and_then(|row| row.get_string("__PATH").ok()))
            .filter(|path| !path.trim().is_empty())
            .unwrap_or_else(|| "hpqBIntM".to_string());

        Ok(Self {
            wmi,
            bios_wmi,
            cimv2,
            int_instance_path,
            cached_inventory: None,
        })
    }

    fn call(&self, command: u32, payload: u32) -> Result<HpReply, ProviderError> {
        let data_class = self
            .wmi
            .get_object("hpqBDataIn")
            .map_err(|e| ProviderError::Read(format!("hpqBDataIn: {e}")))?;
        let data = data_class
            .spawn_instance()
            .map_err(|e| ProviderError::Read(format!("hpqBDataIn instance: {e}")))?;
        data.put_u32("Command", command)
            .map_err(|e| ProviderError::Read(format!("Command: {e}")))?;
        data.put_u32("CommandType", COMMAND_TYPE)
            .map_err(|e| ProviderError::Read(format!("CommandType: {e}")))?;
        data.put_u32("Size", DATA_SIZE)
            .map_err(|e| ProviderError::Read(format!("Size: {e}")))?;
        data.put_u8_array("Sign", SIGN)
            .map_err(|e| ProviderError::Read(format!("Sign: {e}")))?;
        data.put_u8_array("hpqBData", &payload.to_le_bytes())
            .map_err(|e| ProviderError::Read(format!("hpqBData: {e}")))?;

        let method_class = self
            .wmi
            .get_object("hpqBIntM")
            .map_err(|e| ProviderError::Read(format!("hpqBIntM: {e}")))?;
        let (in_signature, _) = method_class
            .get_method("hpqBIOSInt4")
            .map_err(|e| ProviderError::Read(format!("hpqBIOSInt4: {e}")))?;
        let in_params = in_signature
            .spawn_instance()
            .map_err(|e| ProviderError::Read(format!("method instance: {e}")))?;
        in_params
            .put_object("InData", &data)
            .map_err(|e| ProviderError::Read(format!("InData: {e}")))?;

        let out_params = self
            .wmi
            .exec_method(&self.int_instance_path, "hpqBIOSInt4", &in_params)
            .map_err(|e| ProviderError::Read(format!("exec: {e}")))?;
        let out = out_params
            .get_object("OutData")
            .map_err(|e| ProviderError::Read(format!("OutData: {e}")))?;

        let return_code = out
            .get_u32("rwReturnCode")
            .map_err(|e| ProviderError::Read(format!("rwReturnCode: {e}")))?;
        let sign = out
            .get_u8_array("Sign")
            .map_err(|e| ProviderError::Read(format!("Sign: {e}")))?;
        let data = out
            .get_u8_array("Data")
            .map_err(|e| ProviderError::Read(format!("Data: {e}")))?;

        Ok(HpReply {
            return_code,
            sign,
            data,
        })
    }

    fn check_reply(reply: &HpReply) -> Result<(), ProviderError> {
        if reply.return_code != 0 {
            return Err(ProviderError::Protocol(format!(
                "firmware return code {}",
                reply.return_code
            )));
        }
        if reply.sign != PASS {
            return Err(ProviderError::Protocol(format!(
                "firmware signature {:02X?}",
                reply.sign
            )));
        }
        Ok(())
    }

    fn parse_mode(reply: &HpReply) -> Result<ChargeMode, ProviderError> {
        Self::check_reply(reply)?;
        let Some(phase) = reply.data.first().copied() else {
            return Err(ProviderError::Protocol("empty firmware reply".to_string()));
        };
        match phase {
            PHASE_IDLE | PHASE_CHARGING | PHASE_BATTERY => Ok(ChargeMode::Auto),
            PHASE_INHIBIT => Ok(ChargeMode::Inhibit),
            // A byte outside the observed set is not a firmware-control signal.
            // Report it as Auto so enforcement keeps working instead of failing
            // every tick closed on a value we merely do not recognise, and warn
            // once per value rather than on every read.
            other => {
                let last = UNKNOWN_PHASE.swap(other, std::sync::atomic::Ordering::Relaxed);
                if last != other {
                    crate::log::line(format!(
                        "unrecognised firmware phase byte 0x{other:02X} (data {:02X?}); treating as auto",
                        reply.data
                    ));
                }
                Ok(ChargeMode::Auto)
            }
        }
    }

    fn read_power(&self) -> Result<PowerTelemetry, ProviderError> {
        let mut status = SYSTEM_POWER_STATUS::default();
        unsafe {
            GetSystemPowerStatus(&mut status)
                .map_err(|e| ProviderError::Read(format!("GetSystemPowerStatus: {e}")))?;
        }

        // BatteryLifePercent is 255 when the platform has no reading; treating
        // that as 0 would look like an empty battery and could trigger a
        // resume-to-full decision.
        let percent_known = status.BatteryLifePercent <= 100;
        let percent = if percent_known {
            status.BatteryLifePercent
        } else {
            0
        };
        let mut ac_online = status.ACLineStatus == 1;
        let mut charging = false;
        let mut discharging = false;
        let mut charge_rate_mw = None;
        let mut remaining_mwh = None;

        if let Ok(rows) = self.wmi.query(
            "SELECT PowerOnline, Charging, Discharging, ChargeRate, RemainingCapacity FROM BatteryStatus",
        ) {
            if let Some(row) = rows.first() {
                if let Ok(wmi_ac) = row.get_bool("PowerOnline") {
                    ac_online = wmi_ac;
                }
                charging = row.get_bool("Charging").unwrap_or(false);
                discharging = row.get_bool("Discharging").unwrap_or(false);
                charge_rate_mw = row.get_u32("ChargeRate").ok().map(|v| v as i32);
                remaining_mwh = row.get_u32("RemainingCapacity").ok();
            }
        }

        // The second reporter: Windows' own battery status code, kept beside the
        // firmware bit so a disagreement is visible instead of averaged away.
        let mut windows_code = None;
        let mut full_charge_mwh = None;
        if let Ok(rows) = self
            .cimv2
            .query("SELECT BatteryStatus, FullChargeCapacity FROM Win32_Battery")
        {
            if let Some(row) = rows.first() {
                windows_code = row.get_u32("BatteryStatus").ok().map(|code| code as u16);
                full_charge_mwh = row
                    .get_u32("FullChargeCapacity")
                    .ok()
                    .filter(|capacity| *capacity > 1_000);
            }
        }

        Ok(PowerTelemetry {
            percent,
            percent_known,
            ac_online,
            charging,
            discharging,
            charge_rate_mw,
            remaining_mwh,
            full_charge_mwh,
            windows_code,
        })
    }

    fn inventory(&mut self, force: bool) -> Result<BiosInventory, ProviderError> {
        let now = now_ms();
        if !force {
            if let Some((inventory, fetched_at)) = &self.cached_inventory {
                if now.saturating_sub(*fetched_at) < INVENTORY_TTL_MS {
                    return Ok(inventory.clone());
                }
            }
        }

        let rows = self
            .bios_wmi
            .query("SELECT * FROM HP_BIOSEnumeration")
            .map_err(|e| ProviderError::Inventory(format!("HP_BIOSEnumeration: {e}")))?;

        let mut settings = Vec::new();
        let mut seen = BTreeSet::new();
        for row in rows {
            let name = row.get_string("Name").unwrap_or_default();
            let name = name.trim().to_string();
            if name.is_empty() || !seen.insert(name.clone()) {
                continue;
            }
            let path = row.get_string("Path").unwrap_or_default();
            let mut current = row.get_string("CurrentValue").unwrap_or_default();
            if current.trim().is_empty() {
                current = selected_value(&row.get_string("Value").unwrap_or_default());
            }
            let possible = row
                .get_string_array("PossibleValues")
                .unwrap_or_default()
                .into_iter()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .collect();
            let read_only = row.get_bool("IsReadOnly").unwrap_or(false);
            let security_level = row.get_u32("SecurityLevel").unwrap_or(0);
            let display_in_ui = row.get_bool("DisplayInUI").unwrap_or(true);

            settings.push(BiosSetting {
                name,
                path: path.trim().to_string(),
                current: current.trim().to_string(),
                possible,
                read_only,
                security_level,
                display_in_ui,
            });
        }

        let (model, sku) = self.machine_identity()?;
        let bios_version = self.bios_version()?;
        let board = self.board_product()?;

        let inventory = BiosInventory {
            model,
            sku,
            board,
            bios_version,
            settings,
            captured_at_ms: now,
        };
        self.cached_inventory = Some((inventory.clone(), now));
        Ok(inventory)
    }

    fn machine_identity(&self) -> Result<(String, String), ProviderError> {
        let rows = self
            .cimv2
            .query("SELECT Model, SystemSKUNumber FROM Win32_ComputerSystem")
            .map_err(|e| ProviderError::Inventory(format!("Win32_ComputerSystem: {e}")))?;
        let row = rows
            .first()
            .ok_or_else(|| ProviderError::Inventory("no Win32_ComputerSystem row".to_string()))?;
        Ok((
            row.get_string("Model").unwrap_or_default(),
            row.get_string("SystemSKUNumber").unwrap_or_default(),
        ))
    }

    fn bios_version(&self) -> Result<String, ProviderError> {
        let rows = self
            .cimv2
            .query("SELECT SMBIOSBIOSVersion FROM Win32_BIOS")
            .map_err(|e| ProviderError::Inventory(format!("Win32_BIOS: {e}")))?;
        Ok(rows
            .first()
            .and_then(|row| row.get_string("SMBIOSBIOSVersion").ok())
            .unwrap_or_default())
    }

    fn board_product(&self) -> Result<String, ProviderError> {
        let rows = self
            .cimv2
            .query("SELECT Product FROM Win32_BaseBoard")
            .map_err(|e| ProviderError::Inventory(format!("Win32_BaseBoard: {e}")))?;
        Ok(rows
            .first()
            .and_then(|row| row.get_string("Product").ok())
            .unwrap_or_default())
    }

    fn bios_runtime(&mut self) -> Option<BiosRuntimeState> {
        let inventory = self.inventory(false).ok()?;
        let feature = charge_features(&inventory)
            .into_iter()
            .find(|feature| feature.enabled)?;
        Some(BiosRuntimeState {
            feature: feature.name,
            setting: feature.current,
            status: feature.status,
        })
    }
}

impl ChargeControl for HpProvider {
    fn probe(&mut self) -> Result<Capabilities, ProviderError> {
        let method_class = self
            .wmi
            .get_object("hpqBIntM")
            .map_err(|e| ProviderError::Unavailable(format!("hpqBIntM: {e}")))?;
        method_class
            .get_method("hpqBIOSInt4")
            .map_err(|e| ProviderError::Unavailable(format!("hpqBIOSInt4: {e}")))?;

        let state = self.read()?;
        let inventory = self.inventory(true)?;
        let features = charge_features(&inventory);
        let mut quirks = vec!["mode-shifted-write".to_string()];
        if features
            .iter()
            .any(|f| f.name.eq_ignore_ascii_case("adaptive battery extender"))
        {
            quirks.push("adaptive-battery-extender".to_string());
        }
        if state.mode == ChargeMode::Auto {
            quirks.push("initial-auto".to_string());
        }

        Ok(Capabilities {
            provider: "hp-hpqbiosint4".to_string(),
            supports_inhibit: true,
            supports_auto: true,
            requires_ac: false,
            quirks,
        })
    }

    fn read(&mut self) -> Result<ChargeState, ProviderError> {
        let power = self.read_power()?;
        let reply = self.call(COMMAND_READ, MODE_AUTO)?;
        let mode = Self::parse_mode(&reply)?;
        let bios = self.bios_runtime();

        Ok(ChargeState {
            mode,
            percent: power.percent,
            percent_known: power.percent_known,
            ac_online: power.ac_online,
            charging: power.charging,
            discharging: power.discharging,
            charge_rate_mw: power.charge_rate_mw,
            remaining_mwh: power.remaining_mwh,
            full_charge_mwh: power.full_charge_mwh,
            windows_code: power.windows_code,
            bios,
            read_at_ms: now_ms(),
        })
    }

    fn write_mode(&mut self, mode: ChargeMode) -> Result<ChargeMode, ProviderError> {
        let payload = match mode {
            ChargeMode::Auto => MODE_AUTO,
            ChargeMode::Inhibit => MODE_INHIBIT,
        };
        let reply = self.call(COMMAND_WRITE, payload)?;
        Self::check_reply(&reply).map_err(|e| ProviderError::Write(e.to_string()))?;

        // Return what the firmware actually reports. A mismatch is data for the
        // conflict tracker; converting it into an error here would hide it and
        // leave the "two mismatches ⇒ degraded" path permanently unreachable.
        Ok(self.read()?.mode)
    }

    fn read_inventory(&mut self) -> Result<BiosInventory, ProviderError> {
        self.inventory(true)
    }
}

fn selected_value(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .split(',')
        .map(str::trim)
        .find(|part| part.starts_with('*'))
        .map(|part| part.trim_start_matches('*').trim().to_string())
        .unwrap_or_else(|| {
            trimmed
                .split(',')
                .next()
                .unwrap_or(trimmed)
                .trim()
                .to_string()
        })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(phase: u8) -> HpReply {
        HpReply {
            return_code: 0,
            sign: PASS.to_vec(),
            data: vec![phase, 0xFF, 0x00, 0x00],
        }
    }

    #[test]
    fn only_phase_four_reads_as_inhibited() {
        for phase in [PHASE_IDLE, PHASE_CHARGING, PHASE_BATTERY] {
            assert_eq!(
                HpProvider::parse_mode(&reply(phase)).unwrap(),
                ChargeMode::Auto,
                "phase 0x{phase:02X} permits charging"
            );
        }
        assert_eq!(
            HpProvider::parse_mode(&reply(PHASE_INHIBIT)).unwrap(),
            ChargeMode::Inhibit
        );
    }

    #[test]
    fn an_unknown_phase_still_permits_charging() {
        assert_eq!(
            HpProvider::parse_mode(&reply(0x7F)).unwrap(),
            ChargeMode::Auto
        );
    }
}
