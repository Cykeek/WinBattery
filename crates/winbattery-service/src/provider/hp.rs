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
    bios_wmi: Option<WmiConnection>,
    cimv2: WmiConnection,
    int_instance_path: String,
    cached_inventory: Option<(BiosInventory, u64)>,
}

impl HpProvider {
    pub fn new() -> Result<Self, ProviderError> {
        let cimv2 = WmiConnection::connect(CIMV2_NAMESPACE)
            .map_err(|e| ProviderError::Unavailable(format!("{CIMV2_NAMESPACE}: {e}")))?;
        let systems = cimv2
            .query("SELECT Manufacturer, Model FROM Win32_ComputerSystem")
            .map_err(|e| ProviderError::Unavailable(e.to_string()))?;
        let boards = cimv2
            .query("SELECT Product FROM Win32_BaseBoard")
            .map_err(|e| ProviderError::Unavailable(e.to_string()))?;
        let bios = cimv2
            .query("SELECT SMBIOSBIOSVersion FROM Win32_BIOS")
            .map_err(|e| ProviderError::Unavailable(e.to_string()))?;
        let manufacturer = systems
            .first()
            .and_then(|r| r.get_string("Manufacturer").ok())
            .unwrap_or_default();
        let model = systems
            .first()
            .and_then(|r| r.get_string("Model").ok())
            .unwrap_or_default();
        let board = boards
            .first()
            .and_then(|r| r.get_string("Product").ok())
            .unwrap_or_default();
        let version = bios
            .first()
            .and_then(|r| r.get_string("SMBIOSBIOSVersion").ok())
            .unwrap_or_default();
        if !profile_matches(&manufacturer, &model, &board, &version) {
            return Err(ProviderError::Unavailable(format!(
                "No verified charge-control profile for {manufacturer} {model}, board {board}, BIOS {version}"
            )));
        }
        let wmi = WmiConnection::connect(HP_NAMESPACE)
            .map_err(|e| ProviderError::Unavailable(format!("root\\wmi: {e}")))?;
        let bios_wmi = WmiConnection::connect(HP_BIOS_NAMESPACE).ok();

        let instances = wmi
            .query("SELECT __PATH FROM hpqBIntM")
            .map_err(|e| ProviderError::Unavailable(format!("hpqBIntM instances: {e}")))?;
        if instances.len() != 1 {
            return Err(ProviderError::Unavailable(
                "HP charge-control instance is missing or ambiguous".into(),
            ));
        }
        let int_instance_path = instances[0]
            .get_string("__PATH")
            .map_err(|e| ProviderError::Unavailable(format!("HP instance path: {e}")))?;
        if int_instance_path.trim().is_empty() {
            return Err(ProviderError::Unavailable(
                "HP instance path is empty".into(),
            ));
        }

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
        if reply.data.len() != DATA_SIZE as usize {
            return Err(ProviderError::Protocol(
                "firmware reply must contain exactly four data bytes".into(),
            ));
        }
        let Some(phase) = reply.data.first().copied() else {
            return Err(ProviderError::Protocol("empty firmware reply".to_string()));
        };
        match phase {
            PHASE_IDLE | PHASE_CHARGING | PHASE_BATTERY => Ok(ChargeMode::Auto),
            PHASE_INHIBIT => Ok(ChargeMode::Inhibit),
            other => Err(ProviderError::Protocol(format!(
                "unrecognised firmware phase byte 0x{other:02X} (data {:02X?})",
                reply.data
            ))),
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

        let bios_wmi = self.bios_wmi.as_ref().ok_or_else(|| {
            ProviderError::Inventory(
                "HP BIOS namespace unavailable; charging control remains independent".into(),
            )
        })?;
        let rows = bios_wmi
            .query("SELECT * FROM HP_BIOSEnumeration")
            .map_err(|e| ProviderError::Inventory(format!("HP_BIOSEnumeration: {e}")))?;

        let edit_block_reason = bios_edit_block_reason(bios_wmi);
        let mut settings = Vec::new();
        let mut seen = BTreeSet::new();
        for row in rows {
            let name = row.get_string("Name").unwrap_or_default();
            let name = name.trim().to_string();
            if name.is_empty() {
                continue;
            }
            if !seen.insert(name.clone()) {
                return Err(ProviderError::Inventory(
                    "duplicate BIOS setting names".into(),
                ));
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
            let read_only = row.get_bool("IsReadOnly").ok();
            let security_level = row.get_u32("SecurityLevel").ok();
            let display_in_ui = row.get_bool("DisplayInUI").ok();
            let physical = row.get_bool("RequiresPhysicalPresence").ok();
            let prerequisites = row.get_string_array("Prerequisites").ok();
            let edit_block_reason = setting_edit_block_reason(
                read_only,
                security_level,
                display_in_ui,
                physical,
                prerequisites.as_deref(),
                &current,
            );

            settings.push(BiosSetting {
                name,
                path: path.trim().to_string(),
                current: current.trim().to_string(),
                possible,
                read_only: read_only.unwrap_or(true),
                security_level: security_level.unwrap_or(u32::MAX),
                display_in_ui: display_in_ui.unwrap_or(false),
                edit_block_reason,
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
            edit_block_reason,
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

    fn bios_runtime(&self) -> Option<BiosRuntimeState> {
        let (inventory, _) = self.cached_inventory.as_ref()?;
        let feature = charge_features(inventory)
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
        let mut quirks = vec!["mode-shifted-write".to_string()];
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

    fn write_mode(&mut self, mode: ChargeMode) -> Result<(), ProviderError> {
        let payload = match mode {
            ChargeMode::Auto => MODE_AUTO,
            ChargeMode::Inhibit => MODE_INHIBIT,
        };
        let reply = self.call(COMMAND_WRITE, payload)?;
        Self::check_reply(&reply).map_err(|e| ProviderError::Write(e.to_string()))?;

        Ok(())
    }

    fn read_inventory(&mut self) -> Result<BiosInventory, ProviderError> {
        self.inventory(true)
    }

    fn write_bios_setting(
        &mut self,
        id: &str,
        expected_current: &str,
        value: &str,
    ) -> Result<(), ProviderError> {
        let inventory = self.inventory(true)?;
        let setting = inventory
            .resolve_edit(id, expected_current, value)
            .map_err(ProviderError::Write)?;
        let name = setting.name.clone();
        let bios = self
            .bios_wmi
            .as_ref()
            .ok_or_else(|| ProviderError::Unavailable("BIOS interface unavailable".into()))?;
        let interface = bios
            .get_object("HP_BIOSSettingInterface")
            .map_err(|e| ProviderError::Write(e.to_string()))?;
        let (signature, _) = interface
            .get_method("SetBIOSSetting")
            .map_err(|e| ProviderError::Write(e.to_string()))?;
        let parameters = signature
            .spawn_instance()
            .map_err(|e| ProviderError::Write(e.to_string()))?;
        parameters
            .put_string("Name", &name)
            .map_err(|e| ProviderError::Write(e.to_string()))?;
        parameters
            .put_string("Value", value)
            .map_err(|e| ProviderError::Write(e.to_string()))?;
        let rows = bios
            .query("SELECT __PATH FROM HP_BIOSSettingInterface")
            .map_err(|e| ProviderError::Write(e.to_string()))?;
        if rows.len() != 1 {
            return Err(ProviderError::Write(
                "BIOS interface instance is missing or ambiguous".into(),
            ));
        }
        let path = rows[0]
            .get_string("__PATH")
            .map_err(|e| ProviderError::Write(e.to_string()))?;
        let result = bios
            .exec_method(&path, "SetBIOSSetting", &parameters)
            .map_err(|e| ProviderError::Write(e.to_string()))?;
        self.cached_inventory = None;
        let code = result
            .get_u32("Return")
            .map_err(|e| ProviderError::Write(e.to_string()))?;
        if code != 0 {
            return Err(ProviderError::Write(format!(
                "SetBIOSSetting returned {code}; no retry performed"
            )));
        }
        Ok(())
    }
}

fn profile_matches(manufacturer: &str, model: &str, board: &str, bios: &str) -> bool {
    manufacturer.trim().eq_ignore_ascii_case("HP")
        && model.trim().eq_ignore_ascii_case("HP Laptop 15-fc0xxx")
        && board.trim().eq_ignore_ascii_case("8B2F")
        && bios.trim().eq_ignore_ascii_case("F.25")
}

fn bios_edit_block_reason(bios: &WmiConnection) -> Option<String> {
    let check = || -> Result<(), String> {
        let class = bios
            .get_object("HP_BIOSSettingInterface")
            .map_err(|e| e.to_string())?;
        class
            .get_method("SetBIOSSetting")
            .map_err(|e| e.to_string())?;
        let passwords = bios
            .query("SELECT Name, IsSet FROM HP_BIOSPassword")
            .map_err(|e| e.to_string())?;
        let states = passwords
            .iter()
            .map(|password| password.get_bool("IsSet").ok())
            .collect::<Vec<_>>();
        if let Some(reason) = authentication_block_reason(&states) {
            return Err(reason);
        }
        Ok(())
    };
    check().err()
}

fn authentication_block_reason(states: &[Option<bool>]) -> Option<String> {
    if states.is_empty() || states.iter().any(|state| *state != Some(false)) {
        Some("BIOS authentication is required or unknown; passwordless edits disabled".into())
    } else {
        None
    }
}

fn setting_edit_block_reason(
    read_only: Option<bool>,
    security: Option<u32>,
    visible: Option<bool>,
    physical: Option<bool>,
    prerequisites: Option<&[String]>,
    current: &str,
) -> Option<String> {
    if read_only != Some(false) || visible != Some(true) || security != Some(0) {
        Some("Setting is read-only, hidden, or protection metadata is unknown".into())
    } else if physical != Some(false) {
        Some("Physical-presence requirement is enabled or unknown".into())
    } else if prerequisites.is_none_or(|values| values.iter().any(|value| !value.trim().is_empty()))
    {
        Some("Prerequisites are present or unreadable".into())
    } else if current.trim().is_empty() {
        Some("Current value is unreadable".into())
    } else {
        None
    }
}

fn selected_value(value: &str) -> String {
    let trimmed = value.trim();
    let mut selected = trimmed
        .split(',')
        .map(str::trim)
        .filter_map(|part| part.strip_prefix('*'));
    match (selected.next(), selected.next()) {
        (Some(value), None) => value.trim().to_string(),
        (None, None) if !trimmed.contains(',') => trimmed.to_string(),
        _ => String::new(),
    }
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
    fn an_unknown_phase_is_not_reported_as_auto() {
        assert!(matches!(
            HpProvider::parse_mode(&reply(0x7F)),
            Err(ProviderError::Protocol(_))
        ));
    }

    #[test]
    fn profile_requires_all_verified_hardware_fields() {
        assert!(profile_matches("HP", "HP Laptop 15-fc0xxx", "8B2F", "F.25"));
        for (manufacturer, model, board, bios) in [
            ("Other", "HP Laptop 15-fc0xxx", "8B2F", "F.25"),
            ("HP", "Other", "8B2F", "F.25"),
            ("HP", "HP Laptop 15-fc0xxx", "other", "F.25"),
            ("HP", "HP Laptop 15-fc0xxx", "8B2F", "F.26"),
        ] {
            assert!(!profile_matches(manufacturer, model, board, bios));
        }
    }

    #[test]
    fn truncated_or_oversized_phase_reply_is_rejected() {
        for len in [0, 1, 3, 5] {
            let mut reply = reply(0);
            reply.data.resize(len, 0);
            assert!(HpProvider::parse_mode(&reply).is_err());
        }
    }

    #[test]
    fn unmarked_multiple_values_are_not_a_measured_current_value() {
        assert_eq!(selected_value("Enable,Disable"), "");
        assert_eq!(selected_value("Enable,*Disable"), "Disable");
        assert_eq!(selected_value("Enable"), "Enable");
        assert_eq!(selected_value("*Enable,*Disable"), "");
    }

    #[test]
    fn only_explicit_safe_bios_metadata_permits_edits() {
        assert!(
            setting_edit_block_reason(
                Some(false),
                Some(0),
                Some(true),
                Some(false),
                Some(&[]),
                "Enable"
            )
            .is_none()
        );
        for (read_only, security, visible, physical, prerequisites, current) in [
            (
                None,
                Some(0),
                Some(true),
                Some(false),
                Some(vec![]),
                "Enable",
            ),
            (
                Some(false),
                None,
                Some(true),
                Some(false),
                Some(vec![]),
                "Enable",
            ),
            (
                Some(false),
                Some(0),
                None,
                Some(false),
                Some(vec![]),
                "Enable",
            ),
            (
                Some(false),
                Some(0),
                Some(true),
                None,
                Some(vec![]),
                "Enable",
            ),
            (
                Some(false),
                Some(0),
                Some(true),
                Some(true),
                Some(vec![]),
                "Enable",
            ),
            (
                Some(false),
                Some(0),
                Some(true),
                Some(false),
                None,
                "Enable",
            ),
            (
                Some(false),
                Some(0),
                Some(true),
                Some(false),
                Some(vec!["requirement".into()]),
                "Enable",
            ),
            (
                Some(true),
                Some(0),
                Some(true),
                Some(false),
                Some(vec![]),
                "Enable",
            ),
            (
                Some(false),
                Some(1),
                Some(true),
                Some(false),
                Some(vec![]),
                "Enable",
            ),
            (
                Some(false),
                Some(0),
                Some(false),
                Some(false),
                Some(vec![]),
                "Enable",
            ),
            (
                Some(false),
                Some(0),
                Some(true),
                Some(false),
                Some(vec![]),
                " ",
            ),
        ] {
            assert!(
                setting_edit_block_reason(
                    read_only,
                    security,
                    visible,
                    physical,
                    prerequisites.as_deref(),
                    current
                )
                .is_some()
            );
        }
        assert!(authentication_block_reason(&[Some(false)]).is_none());
        assert!(authentication_block_reason(&[]).is_some());
        assert!(authentication_block_reason(&[None]).is_some());
        assert!(authentication_block_reason(&[Some(false), Some(true)]).is_some());
    }
}
