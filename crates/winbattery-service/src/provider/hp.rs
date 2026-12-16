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
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TryRecvError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use winbattery_core::bios::{BiosInventory, BiosSetting};
use winbattery_core::charge::{BiosRuntimeState, ChargeMode, ChargeState};
use winbattery_core::classify::charge_features;
use winbattery_core::devlog::Level;
use winbattery_core::health::HealthTelemetry;
use winbattery_core::provider::{BiosWriteError, Capabilities, ChargeControl, ProviderError};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

use crate::wmi::{WmiConnection, WmiError, WmiObject};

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

use winbattery_core::bios::INVENTORY_TTL_MS;
const HEALTH_BUDGET: Duration = Duration::from_millis(200);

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
    remaining_seconds: Option<u32>,
    windows_code: Option<u16>,
}

#[derive(Clone)]
struct HealthReading {
    instance_name: String,
    active: Option<bool>,
    value: Option<u32>,
    capabilities: Option<u32>,
}

impl HealthReading {
    fn from_wmi(row: &WmiObject, field: &str) -> Self {
        Self {
            instance_name: row.get_string("InstanceName").unwrap_or_default(),
            active: row.get_bool("Active").ok(),
            value: row.get_u32(field).ok(),
            capabilities: row.get_u32("Capabilities").ok(),
        }
    }
}

fn active_health_reading(rows: &[HealthReading]) -> Option<&HealthReading> {
    if rows.iter().any(|row| row.active.is_none()) {
        return None;
    }
    let mut active = rows.iter().filter(|row| row.active == Some(true));
    let row = active.next()?;
    (active.next().is_none() && !row.instance_name.trim().is_empty()).then_some(row)
}

fn absolute_battery_instance(rows: &[HealthReading]) -> Option<String> {
    let row = active_health_reading(rows)?;
    (row.capabilities? & 0x4000_0000 == 0).then(|| row.instance_name.clone())
}

fn battery_rate_mw(
    charging: bool,
    discharging: bool,
    charge: Option<u32>,
    discharge: Option<u32>,
) -> Option<i32> {
    // WMI carries SInt32 through get_u32 as raw bits. Checked conversion
    // rejects negative/unknown sentinels instead of wrapping them into watts.
    let rate = |raw: Option<u32>| i32::try_from(raw?).ok();
    match (charging, discharging) {
        (true, false) => rate(charge),
        (false, true) => rate(discharge).map(|value| -value),
        (false, false) if rate(charge) == Some(0) && rate(discharge) == Some(0) => Some(0),
        _ => None,
    }
}

fn health_from_readings(
    design: &[HealthReading],
    full: Option<&[HealthReading]>,
    cycles: Option<&[HealthReading]>,
    read_at_ms: u64,
) -> Option<HealthTelemetry> {
    let design = active_health_reading(design)?;
    let matching_value = |rows: Option<&[HealthReading]>| {
        let row = active_health_reading(rows?)?;
        row.instance_name
            .eq_ignore_ascii_case(&design.instance_name)
            .then_some(row.value)
            .flatten()
            .filter(|value| (1..u32::MAX).contains(value))
    };
    let mwh = design
        .capabilities
        .is_some_and(|capabilities| capabilities & 0x4000_0000 == 0);
    let health = HealthTelemetry {
        designed_capacity_mwh: mwh
            .then_some(design.value)
            .flatten()
            .filter(|value| (1..u32::MAX).contains(value)),
        full_charge_capacity_mwh: mwh.then(|| matching_value(full)).flatten(),
        cycles: matching_value(cycles),
        read_at_ms,
    };
    (health.designed_capacity_mwh.is_some()
        || health.full_charge_capacity_mwh.is_some()
        || health.cycles.is_some())
    .then_some(health)
}

struct HealthRequest {
    deadline: Instant,
    reply: SyncSender<Option<HealthTelemetry>>,
}

struct HealthReader {
    requests: SyncSender<HealthRequest>,
    pending: Option<Receiver<Option<HealthTelemetry>>>,
}

impl HealthReader {
    fn spawn(mut read: impl FnMut(Instant) -> Option<HealthTelemetry> + Send + 'static) -> Self {
        let (requests, receive) = mpsc::sync_channel::<HealthRequest>(1);
        let _ = std::thread::Builder::new()
            .name("battery-health".into())
            .spawn(move || {
                while let Ok(request) = receive.recv() {
                    let health = if Instant::now() < request.deadline {
                        read(request.deadline).filter(|_| Instant::now() < request.deadline)
                    } else {
                        None
                    };
                    let _ = request.reply.try_send(health);
                }
            });
        Self {
            requests,
            pending: None,
        }
    }

    fn read_until(&mut self, deadline: Instant) -> Option<HealthTelemetry> {
        if let Some(pending) = &self.pending {
            match pending.try_recv() {
                Err(TryRecvError::Empty) => return None,
                Ok(_) | Err(TryRecvError::Disconnected) => self.pending = None,
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        let (reply, receive) = mpsc::sync_channel(1);
        self.requests
            .try_send(HealthRequest { deadline, reply })
            .ok()?;
        match receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(health) => health.filter(|_| Instant::now() < deadline),
            Err(RecvTimeoutError::Timeout) => {
                self.pending = Some(receive);
                None
            }
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }
}

fn health_failure_level(error: &WmiError, deadline: Instant, discard_late: bool) -> Level {
    if discard_late && matches!(error, WmiError::Limit) && Instant::now() >= deadline {
        Level::Debug
    } else {
        Level::Warn
    }
}

fn read_health_until(deadline: Instant) -> Option<HealthTelemetry> {
    let read_at_ms = now_ms();
    let wmi = match WmiConnection::connect(HP_NAMESPACE) {
        Ok(wmi) => wmi,
        Err(error) => {
            crate::log::warn(
                "sensor.health_connect_failed",
                format!("health WMI connect failed: {error}"),
            );
            return None;
        }
    };
    let design = match wmi.query_until(
        "SELECT DesignedCapacity, Capabilities, InstanceName, Active FROM BatteryStaticData",
        deadline,
    ) {
        Ok(rows) => rows,
        Err(error) => {
            crate::log::detailed(
                health_failure_level(&error, deadline, false),
                "sensor.health_design_query_failed",
                format!("designed-capacity query failed: {error}"),
                None,
                None,
                None,
                serde_json::Value::Null,
            );
            return None;
        }
    };
    let design: Vec<_> = design
        .iter()
        .map(|row| HealthReading::from_wmi(row, "DesignedCapacity"))
        .collect();
    if active_health_reading(&design).is_none() {
        crate::log::detailed(
            Level::Warn,
            "sensor.health_no_active_reading",
            "no active designed-capacity reading",
            None,
            None,
            Some("error"),
            serde_json::json!({"design_rows": design.len()}),
        );
        return None;
    }
    let full = match wmi.query_until(
        "SELECT FullChargedCapacity, InstanceName, Active FROM BatteryFullChargedCapacity",
        deadline,
    ) {
        Ok(rows) => Some(rows),
        Err(error) => {
            crate::log::detailed(
                health_failure_level(&error, deadline, true),
                "sensor.health_full_query_failed",
                format!("full-charge capacity query failed: {error}"),
                None,
                None,
                None,
                serde_json::Value::Null,
            );
            None
        }
    };
    let full: Option<Vec<_>> = full.map(|rows| {
        rows.iter()
            .map(|row| HealthReading::from_wmi(row, "FullChargedCapacity"))
            .collect()
    });
    let cycles = match wmi.query_until(
        "SELECT CycleCount, InstanceName, Active FROM BatteryCycleCount",
        deadline,
    ) {
        Ok(rows) => Some(rows),
        Err(error) => {
            crate::log::detailed(
                health_failure_level(&error, deadline, true),
                "sensor.health_cycles_query_failed",
                format!("cycle-count query failed: {error}"),
                None,
                None,
                None,
                serde_json::Value::Null,
            );
            None
        }
    };
    let cycles: Option<Vec<_>> = cycles.map(|rows| {
        rows.iter()
            .map(|row| HealthReading::from_wmi(row, "CycleCount"))
            .collect()
    });
    health_from_readings(&design, full.as_deref(), cycles.as_deref(), read_at_ms)
}

pub struct HpProvider {
    wmi: WmiConnection,
    bios_wmi: Option<WmiConnection>,
    cimv2: WmiConnection,
    int_instance_path: String,
    cached_inventory: Option<(BiosInventory, u64)>,
    bios_password: Option<winbattery_core::ipc::BiosPassword>,
    health_reader: HealthReader,
    power_instance: Option<String>,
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
        verify_profile(&manufacturer, &model, &board, &version)?;
        let wmi = WmiConnection::connect(HP_NAMESPACE)
            .map_err(|e| ProviderError::Unavailable(format!("root\\wmi: {e}")))?;
        let bios_wmi = match WmiConnection::connect(HP_BIOS_NAMESPACE) {
            Ok(connection) => Some(connection),
            Err(error) => {
                crate::log::warn(
                    "provider.bios_namespace_unavailable",
                    format!("HP BIOS namespace unavailable: {error}"),
                );
                None
            }
        };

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

        let power_instance = wmi
            .query("SELECT InstanceName, Active, Capabilities FROM BatteryStaticData")
            .ok()
            .and_then(|rows| {
                let readings: Vec<_> = rows
                    .iter()
                    .map(|row| HealthReading::from_wmi(row, "DesignedCapacity"))
                    .collect();
                absolute_battery_instance(&readings)
            });
        if power_instance.is_none() {
            crate::log::warn(
                "sensor.battery_power_units_unknown",
                "Unique absolute-unit battery metadata unavailable; watts remain unknown",
            );
        }
        crate::log::info(
            "provider.detected",
            "HP charge-control provider matched a verified profile",
        );
        Ok(Self {
            wmi,
            bios_wmi,
            cimv2,
            int_instance_path,
            cached_inventory: None,
            bios_password: None,
            health_reader: HealthReader::spawn(read_health_until),
            power_instance,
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

        match self.wmi.query(
            "SELECT InstanceName, Active, PowerOnline, Charging, Discharging, ChargeRate, DischargeRate, RemainingCapacity FROM BatteryStatus",
        ) {
            Ok(rows) => {
                if let Some(row) = rows.first() {
                    if let Ok(wmi_ac) = row.get_bool("PowerOnline") {
                        ac_online = wmi_ac;
                    } else {
                        crate::log::warn(
                            "sensor.battery_status_field_missing",
                            "BatteryStatus.PowerOnline missing or wrong type; keeping GetSystemPowerStatus value",
                        );
                    }
                    charging = row.get_bool("Charging").unwrap_or(false);
                    discharging = row.get_bool("Discharging").unwrap_or(false);
                    if rows.len() == 1
                        && row.get_bool("Active").ok() == Some(true)
                        && self.power_instance.as_ref().is_some_and(|instance| {
                            row.get_string("InstanceName")
                                .is_ok_and(|name| name.eq_ignore_ascii_case(instance))
                        })
                        && let (Ok(charging), Ok(discharging)) =
                            (row.get_bool("Charging"), row.get_bool("Discharging"))
                    {
                        charge_rate_mw = battery_rate_mw(
                            charging,
                            discharging,
                            row.get_u32("ChargeRate").ok(),
                            row.get_u32("DischargeRate").ok(),
                        );
                    }
                    remaining_mwh = row.get_u32("RemainingCapacity").ok();
                } else {
                    crate::log::warn(
                        "sensor.battery_status_empty",
                        "BatteryStatus query returned no rows; keeping GetSystemPowerStatus values",
                    );
                }
            }
            Err(error) => {
                crate::log::warn(
                    "sensor.battery_status_query_failed",
                    format!("BatteryStatus query failed: {error}; keeping GetSystemPowerStatus values"),
                );
            }
        }

        // The second reporter: Windows' own battery status code, kept beside the
        // firmware bit so a disagreement is visible instead of averaged away.
        let mut windows_code = None;
        let mut full_charge_mwh = None;
        match self
            .cimv2
            .query("SELECT BatteryStatus, FullChargeCapacity FROM Win32_Battery")
        {
            Ok(rows) => {
                if let Some(row) = rows.first() {
                    windows_code = row.get_u32("BatteryStatus").ok().map(|code| code as u16);
                    full_charge_mwh = row
                        .get_u32("FullChargeCapacity")
                        .ok()
                        .filter(|capacity| *capacity > 1_000);
                } else {
                    crate::log::warn(
                        "sensor.windows_battery_empty",
                        "Win32_Battery query returned no rows",
                    );
                }
            }
            Err(error) => {
                crate::log::warn(
                    "sensor.windows_battery_query_failed",
                    format!("Win32_Battery query failed: {error}"),
                );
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
            remaining_seconds: remaining_seconds(&status).filter(|_| !ac_online && !charging),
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

        use winbattery_core::bios::BiosAuthentication as Auth;
        let (mut authentication, edit_block_reason) = bios_authentication(bios_wmi);
        if authentication != Auth::Required {
            self.bios_password = None;
        } else if self.bios_password.is_some() {
            authentication = Auth::Authenticated;
        }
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
            authentication,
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

        let capabilities = Capabilities {
            provider: "hp-hpqbiosint4".to_string(),
            supports_inhibit: true,
            supports_auto: true,
            requires_ac: false,
            quirks,
        };
        crate::log::detailed(
            Level::Info,
            "provider.probe",
            "charge-control provider probe completed",
            None,
            None,
            Some("ok"),
            serde_json::json!({
                "provider": capabilities.provider,
                "supports_auto": capabilities.supports_auto,
                "supports_inhibit": capabilities.supports_inhibit,
                "requires_ac": capabilities.requires_ac,
                "quirks_count": capabilities.quirks.len(),
            }),
        );
        Ok(capabilities)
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
            remaining_seconds: power.remaining_seconds,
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

    fn read_health(&mut self) -> Option<HealthTelemetry> {
        self.health_reader
            .read_until(Instant::now() + HEALTH_BUDGET)
    }

    fn read_inventory(&mut self) -> Result<BiosInventory, ProviderError> {
        let result = self.inventory(true);
        if result.is_err() {
            self.bios_password = None;
            self.cached_inventory = None;
        }
        result
    }

    fn authenticate_bios(
        &mut self,
        password: winbattery_core::ipc::BiosPassword,
    ) -> Result<(), BiosWriteError> {
        let refused = || {
            BiosWriteError::NotSubmitted(ProviderError::Write(
                "No eligible BIOS authentication target".into(),
            ))
        };
        if !password.valid() {
            return Err(refused());
        }
        let before = self
            .read_inventory()
            .map_err(BiosWriteError::NotSubmitted)?;
        let setting = before.authentication_target().ok_or_else(refused)?;
        self.submit_bios_setting(&setting.name, &setting.current, Some(password.expose()))?;
        let after = self.read_inventory().ok();
        if !after.is_some_and(|after| after.authentication_target() == Some(setting)) {
            return Err(BiosWriteError::Submitted(ProviderError::Write(
                "BIOS authentication read-back not confirmed".into(),
            )));
        }
        self.bios_password = Some(password);
        Ok(())
    }

    fn write_bios_setting(
        &mut self,
        id: &str,
        expected_current: &str,
        value: &str,
    ) -> Result<(), BiosWriteError> {
        let inventory = self
            .read_inventory()
            .map_err(BiosWriteError::NotSubmitted)?;
        let setting = inventory
            .resolve_edit(id, expected_current, value)
            .map_err(|error| BiosWriteError::NotSubmitted(ProviderError::Write(error)))?;
        let password = self.bios_password.take();
        let result =
            self.submit_bios_setting(&setting.name, value, password.as_ref().map(|p| p.expose()));
        if result.is_ok() {
            self.bios_password = password;
        }
        result
    }
}

impl HpProvider {
    fn submit_bios_setting(
        &mut self,
        name: &str,
        value: &str,
        password: Option<&str>,
    ) -> Result<(), BiosWriteError> {
        let bios = self.bios_wmi.as_ref().ok_or_else(|| {
            BiosWriteError::NotSubmitted(ProviderError::Unavailable(
                "BIOS interface unavailable".into(),
            ))
        })?;
        let interface = bios
            .get_object("HP_BIOSSettingInterface")
            .map_err(|e| BiosWriteError::NotSubmitted(ProviderError::Unavailable(e.to_string())))?;
        let (signature, _) = interface
            .get_method("SetBIOSSetting")
            .map_err(|e| BiosWriteError::NotSubmitted(ProviderError::Protocol(e.to_string())))?;
        let parameters = signature
            .spawn_instance()
            .map_err(|e| BiosWriteError::NotSubmitted(ProviderError::Protocol(e.to_string())))?;
        parameters
            .put_string("Name", name)
            .map_err(|e| BiosWriteError::NotSubmitted(ProviderError::Protocol(e.to_string())))?;
        parameters
            .put_string("Value", value)
            .map_err(|e| BiosWriteError::NotSubmitted(ProviderError::Protocol(e.to_string())))?;
        if let Some(password) = password {
            parameters
                .put_string(
                    "Password",
                    &zeroize::Zeroizing::new(format!("<utf-16/>{password}")),
                )
                .map_err(|_| {
                    BiosWriteError::NotSubmitted(ProviderError::Protocol(
                        "BIOS credential parameter unavailable".into(),
                    ))
                })?;
        }
        let rows = bios
            .query("SELECT __PATH FROM HP_BIOSSettingInterface")
            .map_err(|e| BiosWriteError::NotSubmitted(ProviderError::Unavailable(e.to_string())))?;
        if rows.len() != 1 {
            return Err(BiosWriteError::NotSubmitted(ProviderError::Protocol(
                "BIOS interface instance is missing or ambiguous".into(),
            )));
        }
        let path = rows[0]
            .get_string("__PATH")
            .map_err(|e| BiosWriteError::NotSubmitted(ProviderError::Protocol(e.to_string())))?;
        self.cached_inventory = None;
        let result = bios
            .exec_method(&path, "SetBIOSSetting", &parameters)
            .map_err(|_| {
                BiosWriteError::Submitted(ProviderError::Write("SetBIOSSetting call failed".into()))
            })?;
        let code = result
            .get_u32("Return")
            .map_err(|e| BiosWriteError::Submitted(ProviderError::Write(e.to_string())))?;
        set_bios_setting_result(code)
    }
}

/// HP's documented SetBIOSSetting return codes. Unsupported (1), invalid
/// parameter (5), and access denied (6, which HP also returns for a rejected
/// password) are definite refusals that never change the setting. Unspecified
/// (2), timeout (3), failed (4), and undocumented codes stay uncertain.
fn set_bios_setting_result(code: u32) -> Result<(), BiosWriteError> {
    match code {
        0 => Ok(()),
        1 | 5 | 6 => Err(BiosWriteError::NotSubmitted(ProviderError::Write(format!(
            "SetBIOSSetting rejected the request with code {code}; no retry performed"
        )))),
        _ => Err(BiosWriteError::Submitted(ProviderError::Write(format!(
            "SetBIOSSetting returned {code}; no retry performed"
        )))),
    }
}

fn profile_matches(manufacturer: &str, model: &str, board: &str, bios: &str) -> bool {
    manufacturer.trim().eq_ignore_ascii_case("HP")
        && model.trim().eq_ignore_ascii_case("HP Laptop 15-fc0xxx")
        && board.trim().eq_ignore_ascii_case("8B2F")
        && bios.trim().eq_ignore_ascii_case("F.25")
}

fn verify_profile(
    manufacturer: &str,
    model: &str,
    board: &str,
    bios: &str,
) -> Result<(), ProviderError> {
    if [manufacturer, model, board, bios]
        .iter()
        .any(|value| value.trim().is_empty())
    {
        return Err(ProviderError::Unavailable(
            "Hardware identity is incomplete; support could not be checked".into(),
        ));
    }
    if profile_matches(manufacturer, model, board, bios) {
        Ok(())
    } else {
        Err(ProviderError::Unsupported(
            "No verified charge-control profile for this hardware and BIOS".into(),
        ))
    }
}

fn bios_authentication(
    bios: &WmiConnection,
) -> (winbattery_core::bios::BiosAuthentication, Option<String>) {
    use winbattery_core::bios::BiosAuthentication as Auth;
    let check = || -> Result<Auth, String> {
        let class = bios
            .get_object("HP_BIOSSettingInterface")
            .map_err(|e| e.to_string())?;
        class
            .get_method("SetBIOSSetting")
            .map_err(|e| e.to_string())?;
        let passwords = bios
            .query("SELECT Name, IsSet FROM HP_BIOSPassword")
            .map_err(|e| e.to_string())?;
        Ok(authentication_state(passwords.iter().map(|row| {
            (row.get_string("Name").ok(), row.get_bool("IsSet").ok())
        })))
    };
    match check() {
        Ok(state) => (state, None),
        Err(error) => (Auth::Unknown, Some(error)),
    }
}

fn authentication_state(
    states: impl Iterator<Item = (Option<String>, Option<bool>)>,
) -> winbattery_core::bios::BiosAuthentication {
    use winbattery_core::bios::BiosAuthentication as Auth;
    let mut setup = None;
    for (name, set) in states {
        let (Some(name), Some(set)) = (name, set) else {
            return Auth::Unknown;
        };
        if name.trim().eq_ignore_ascii_case("Setup Password") {
            if setup.replace(set).is_some() {
                return Auth::Unknown;
            }
        } else if name.trim().is_empty() || set {
            return Auth::Unknown;
        }
    }
    match setup {
        Some(true) => Auth::Required,
        Some(false) => Auth::NotRequired,
        None => Auth::Unknown,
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

fn remaining_seconds(status: &SYSTEM_POWER_STATUS) -> Option<u32> {
    (status.ACLineStatus == 0
        && status.BatteryFlag & !7 == 0
        && status.BatteryLifePercent <= 100
        && status.BatteryLifeTime != u32::MAX)
        .then_some(status.BatteryLifeTime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_bios_setting_return_codes_separate_rejections_from_uncertainty() {
        assert!(set_bios_setting_result(0).is_ok());
        for code in [1, 5, 6] {
            assert!(
                matches!(
                    set_bios_setting_result(code),
                    Err(BiosWriteError::NotSubmitted(_))
                ),
                "code {code}"
            );
        }
        for code in [2, 3, 4, 7, u32::MAX] {
            assert!(
                matches!(
                    set_bios_setting_result(code),
                    Err(BiosWriteError::Submitted(_))
                ),
                "code {code}"
            );
        }
    }

    #[test]
    fn battery_watts_require_valid_units_identity_and_direction() {
        let mut pack = HealthReading {
            instance_name: "test-pack".into(),
            active: Some(true),
            value: None,
            capabilities: Some(0x8000_0000),
        };
        assert_eq!(
            absolute_battery_instance(&[pack.clone()]),
            Some("test-pack".into())
        );
        pack.capabilities = Some(0x4000_0000);
        assert_eq!(absolute_battery_instance(&[pack.clone()]), None);
        pack.capabilities = None;
        assert_eq!(absolute_battery_instance(&[pack.clone()]), None);
        pack.capabilities = Some(0);
        assert_eq!(
            absolute_battery_instance(&[pack.clone(), pack.clone()]),
            None
        );
        pack.active = Some(false);
        assert_eq!(absolute_battery_instance(&[pack]), None);
        assert_eq!(
            battery_rate_mw(true, false, Some(25_600), Some(0)),
            Some(25_600)
        );
        assert_eq!(
            battery_rate_mw(false, true, Some(0), Some(18_200)),
            Some(-18_200)
        );
        assert_eq!(battery_rate_mw(false, false, Some(0), Some(0)), Some(0));
        assert_eq!(battery_rate_mw(true, false, Some(0), Some(0)), Some(0));
        for invalid in [None, Some(u32::MAX), Some(0x8000_0000)] {
            assert_eq!(battery_rate_mw(true, false, invalid, Some(0)), None);
            assert_eq!(battery_rate_mw(false, true, Some(0), invalid), None);
        }
        assert_eq!(battery_rate_mw(true, true, Some(1000), Some(1000)), None);
        assert_eq!(battery_rate_mw(false, false, None, None), None);
        assert_eq!(battery_rate_mw(false, false, Some(1000), Some(0)), None);
        eprintln!(
            "final-home watts: measured charging/discharge/idle; invalid units/rates/identity unknown"
        );
    }

    #[test]
    fn runtime_estimate_requires_known_discharging_battery_and_finite_os_seconds() {
        let mut status = SYSTEM_POWER_STATUS {
            ACLineStatus: 0,
            BatteryFlag: 1,
            BatteryLifePercent: 50,
            BatteryLifeTime: 3_600,
            ..Default::default()
        };
        assert_eq!(remaining_seconds(&status), Some(3_600));
        status.BatteryLifeTime = 0;
        assert_eq!(remaining_seconds(&status), Some(0));
        status.BatteryLifeTime = u32::MAX;
        assert_eq!(remaining_seconds(&status), None);
        status.BatteryLifeTime = 3_600;
        for ac in [1, 255] {
            status.ACLineStatus = ac;
            assert_eq!(remaining_seconds(&status), None);
        }
        status.ACLineStatus = 0;
        for flag in [8, 16, 32, 64, 128, 255] {
            status.BatteryFlag = flag;
            assert_eq!(remaining_seconds(&status), None);
        }
        status.BatteryFlag = 1;
        status.BatteryLifePercent = 255;
        assert_eq!(remaining_seconds(&status), None);
        eprintln!("runtime-stats-20261205-r1 runtime success=3600s unknown/MAX/AC/invalid=None");
    }

    #[test]
    fn delayed_health_provider_never_blocks_control_or_queues_another_request() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };
        use std::time::{Duration, Instant};

        let (started_send, started_receive) = mpsc::sync_channel(1);
        let (release_send, release_receive) = mpsc::sync_channel(1);
        let (finished_send, finished_receive) = mpsc::sync_channel(1);
        let calls = Arc::new(AtomicUsize::new(0));
        let reads = Arc::clone(&calls);
        let mut reader = HealthReader::spawn(move |_| {
            reads.fetch_add(1, Ordering::SeqCst);
            let _ = started_send.send(());
            let _ = release_receive.recv();
            let _ = finished_send.send(());
            Some(HealthTelemetry {
                designed_capacity_mwh: Some(40_000),
                full_charge_capacity_mwh: Some(32_000),
                cycles: Some(181),
                read_at_ms: now_ms(),
            })
        });
        let started = Instant::now();
        assert!(reader.read_until(started + HEALTH_BUDGET).is_none());
        assert!(started.elapsed() < Duration::from_secs(1));
        started_receive
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        assert!(
            reader
                .read_until(Instant::now() + Duration::from_secs(1))
                .is_none()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(reader.pending.as_ref().unwrap().try_recv().is_err());
        release_send.send(()).unwrap();
        finished_receive
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        assert_eq!(
            reader
                .pending
                .take()
                .unwrap()
                .recv_timeout(Duration::from_secs(1))
                .unwrap(),
            None
        );
    }

    #[test]
    fn exhausted_health_request_never_calls_optional_provider() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        use std::time::{Duration, Instant};

        let calls = Arc::new(AtomicUsize::new(0));
        let reads = Arc::clone(&calls);
        let mut reader = HealthReader::spawn(move |_| {
            reads.fetch_add(1, Ordering::SeqCst);
            None
        });
        assert!(
            reader
                .read_until(Instant::now() - Duration::from_secs(1))
                .is_none()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(reader.pending.is_none());
    }

    #[test]
    fn isolated_health_reader_preserves_partial_evidence_and_reports_failure_as_unknown() {
        let mut reads = 0;
        let mut reader = HealthReader::spawn(move |_| {
            reads += 1;
            (reads == 1).then_some(HealthTelemetry {
                designed_capacity_mwh: None,
                full_charge_capacity_mwh: None,
                cycles: Some(181),
                read_at_ms: 1_000,
            })
        });
        let health = reader
            .read_until(Instant::now() + Duration::from_secs(1))
            .unwrap();
        assert_eq!(health.percent(), None);
        assert_eq!(health.cycles, Some(181));
        assert_eq!(health.read_at_ms, 1_000);
        assert!(
            reader
                .read_until(Instant::now() + Duration::from_secs(1))
                .is_none()
        );
        assert!(reader.pending.is_none());
    }

    fn reply(phase: u8) -> HpReply {
        HpReply {
            return_code: 0,
            sign: PASS.to_vec(),
            data: vec![phase, 0xFF, 0x00, 0x00],
        }
    }

    fn pack(name: &str, value: Option<u32>) -> HealthReading {
        HealthReading {
            instance_name: name.into(),
            active: Some(true),
            value,
            capabilities: Some(0x8000_0000),
        }
    }

    #[test]
    fn late_health_query_failures_are_debug_only_when_discarding() {
        let past = Instant::now() - Duration::from_millis(1);
        let future = Instant::now() + Duration::from_secs(5);
        assert_eq!(
            health_failure_level(&WmiError::Limit, past, true),
            Level::Debug
        );
        assert_eq!(
            health_failure_level(&WmiError::Limit, past, false),
            Level::Warn
        );
        assert_eq!(
            health_failure_level(&WmiError::Limit, future, true),
            Level::Warn
        );
        assert_eq!(
            health_failure_level(&WmiError::Empty, past, true),
            Level::Warn
        );
        eprintln!("devlog late health query Limit+discard=Debug other failures=Warn");
    }

    #[test]
    fn health_requires_one_active_matching_pack_and_known_units() {
        let mut design = pack("test-pack", Some(40_000));
        let full = pack("TEST-PACK", Some(44_000));
        let cycle = pack("test-pack", Some(181));
        let read = |design: &HealthReading| {
            health_from_readings(
                std::slice::from_ref(design),
                Some(std::slice::from_ref(&full)),
                Some(std::slice::from_ref(&cycle)),
                1_000,
            )
        };
        let health = read(&design).unwrap();
        assert_eq!(health.percent(), Some(110.0));
        assert_eq!(health.cycles, Some(181));
        for capabilities in [None, Some(0xC000_0000)] {
            design.capabilities = capabilities;
            let health = read(&design).unwrap();
            assert_eq!(health.percent(), None);
            assert_eq!(health.designed_capacity_mwh, None);
            assert_eq!(health.full_charge_capacity_mwh, None);
            assert_eq!(health.cycles, Some(181));
        }
    }

    #[test]
    fn health_ambiguity_mismatch_and_unknown_identity_never_merge_packs() {
        let design = pack("test-pack", Some(40_000));
        let full = pack("test-pack", Some(32_000));
        let cycle = pack("test-pack", Some(181));
        for invalid in [
            vec![],
            vec![pack("", Some(40_000))],
            vec![pack("other-pack", Some(40_000)), design.clone()],
            vec![HealthReading {
                active: None,
                ..design.clone()
            }],
            vec![HealthReading {
                active: Some(false),
                ..design.clone()
            }],
        ] {
            assert!(
                health_from_readings(
                    &invalid,
                    Some(std::slice::from_ref(&full)),
                    Some(std::slice::from_ref(&cycle)),
                    1_000
                )
                .is_none()
            );
        }
        let health = health_from_readings(
            std::slice::from_ref(&design),
            Some(&[pack("other-pack", Some(32_000))]),
            Some(std::slice::from_ref(&cycle)),
            1_000,
        )
        .unwrap();
        assert_eq!(health.percent(), None);
        assert_eq!(health.cycles, Some(181));
        let health = health_from_readings(
            &[design],
            Some(&[full.clone(), full]),
            Some(&[pack("other-pack", Some(181))]),
            1_000,
        )
        .unwrap();
        assert_eq!(health.full_charge_capacity_mwh, None);
        assert_eq!(health.cycles, None);
    }

    #[test]
    fn health_partial_reads_keep_cycles_independent_and_zero_unknown() {
        let design = pack("test-pack", Some(40_000));
        let health = health_from_readings(
            std::slice::from_ref(&design),
            None,
            Some(&[pack("test-pack", Some(181))]),
            1_000,
        )
        .unwrap();
        assert_eq!(health.percent(), None);
        assert_eq!(health.cycles, Some(181));
        for cycles in [None, Some(0), Some(u32::MAX)] {
            let health = health_from_readings(
                std::slice::from_ref(&design),
                Some(&[pack("test-pack", Some(32_000))]),
                Some(&[pack("test-pack", cycles)]),
                1_000,
            )
            .unwrap();
            assert_eq!(health.percent(), Some(80.0));
            assert_eq!(health.cycles, None);
        }
        let health = health_from_readings(
            &[design],
            Some(&[pack("test-pack", Some(32_000))]),
            None,
            1_000,
        )
        .unwrap();
        assert_eq!(health.percent(), Some(80.0));
        assert_eq!(health.cycles, None);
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
    fn unsupported_requires_complete_identity_not_missing_metadata() {
        assert!(verify_profile("HP", "HP Laptop 15-fc0xxx", "8B2F", "F.25").is_ok());
        assert!(matches!(
            verify_profile("Other", "Other", "board", "version"),
            Err(ProviderError::Unsupported(_))
        ));
        for (manufacturer, model, board, bios) in [
            ("", "Other", "board", "version"),
            ("Other", " ", "board", "version"),
            ("Other", "Other", "", "version"),
            ("Other", "Other", "board", ""),
        ] {
            assert!(matches!(
                verify_profile(manufacturer, model, board, bios),
                Err(ProviderError::Unavailable(_))
            ));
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
    }

    #[test]
    fn only_unambiguous_setup_password_metadata_establishes_authentication() {
        use winbattery_core::bios::BiosAuthentication as Auth;
        let setup = |set| (Some("Setup Password".into()), set);
        let other = |set| (Some("Power-On Password".into()), Some(set));
        assert_eq!(
            authentication_state([setup(Some(false))].into_iter()),
            Auth::NotRequired
        );
        assert_eq!(
            authentication_state([other(false), setup(Some(true))].into_iter()),
            Auth::Required
        );
        for rows in [
            vec![],
            vec![setup(None)],
            vec![other(false)],
            vec![setup(Some(false)), other(true)],
            vec![setup(Some(true)); 2],
        ] {
            assert_eq!(authentication_state(rows.into_iter()), Auth::Unknown);
        }
    }
}
