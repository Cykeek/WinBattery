use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::Duration;

use winbattery_core::energy::{EnergyChannel, EnergyTelemetry};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    PDH_RAW_COUNTER_ITEM_W, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetRawCounterArrayW, PdhOpenQueryW,
};
use windows::core::{PCWSTR, PWSTR};

const ENERGY_PATH: &str = r"\Energy Meter(*)\Energy";
const TIME_PATH: &str = r"\Energy Meter(*)\Time";
const PICOWATTHOURS_PER_MWH: f64 = 1_000_000_000.0;
const WATTS_PER_PWH_MILLISECOND: f64 = 3.6e-6;

#[derive(Clone, Copy)]
struct Sample {
    energy_pwh: i64,
    time_ms: i64,
}

pub struct Reader {
    query: PDH_HQUERY,
    energy: PDH_HCOUNTER,
    time: PDH_HCOUNTER,
    previous: HashMap<String, Sample>,
}

pub struct Sampler {
    requests: SyncSender<u64>,
    results: Receiver<Option<EnergyTelemetry>>,
    pending: bool,
    latest: Option<EnergyTelemetry>,
}

impl Sampler {
    pub fn spawn() -> Option<Self> {
        Self::spawn_with(|| {
            Reader::new().map(|mut reader| move |measured_at_ms| reader.sample(measured_at_ms))
        })
    }

    fn spawn_with<F, R>(initialize: F) -> Option<Self>
    where
        F: FnOnce() -> Option<R> + Send + 'static,
        R: FnMut(u64) -> Option<EnergyTelemetry> + 'static,
    {
        let (requests, receive) = mpsc::sync_channel(1);
        let (send, results) = mpsc::sync_channel(1);
        let (ready_send, ready_receive) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("energy-meter".into())
            .spawn(move || {
                let Some(mut sample) = initialize() else {
                    let _ = ready_send.send(false);
                    return;
                };
                let _ = ready_send.send(true);
                while let Ok(measured_at_ms) = receive.recv() {
                    let _ = send.send(sample(measured_at_ms));
                }
            })
            .ok()?;
        if !ready_receive
            .recv_timeout(Duration::from_secs(1))
            .ok()
            .unwrap_or(false)
        {
            return None;
        }
        Some(Self {
            requests,
            results,
            pending: false,
            latest: None,
        })
    }

    pub fn poll(&mut self, measured_at_ms: u64) -> Option<EnergyTelemetry> {
        if self.pending {
            match self.results.try_recv() {
                Ok(result) => {
                    self.latest = result;
                    self.pending = false;
                }
                Err(TryRecvError::Disconnected) => {
                    self.pending = false;
                    self.latest = None;
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        if !self.pending {
            self.pending = self.requests.try_send(measured_at_ms).is_ok();
        }
        self.latest.clone()
    }
}

impl Reader {
    pub fn new() -> Option<Self> {
        Self::with_paths(ENERGY_PATH, TIME_PATH)
    }

    fn with_paths(energy_path: &str, time_path: &str) -> Option<Self> {
        let mut query = PDH_HQUERY::default();
        let opened = unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) };
        if opened != ERROR_SUCCESS.0 {
            return None;
        }
        let mut energy = PDH_HCOUNTER::default();
        let mut time = PDH_HCOUNTER::default();
        let energy_added = add_counter(query, energy_path, &mut energy);
        let time_added = add_counter(query, time_path, &mut time);
        if energy_added != ERROR_SUCCESS.0 || time_added != ERROR_SUCCESS.0 {
            unsafe { PdhCloseQuery(query) };
            return None;
        }
        Some(Self {
            query,
            energy,
            time,
            previous: HashMap::new(),
        })
    }

    pub fn sample(&mut self, measured_at_ms: u64) -> Option<EnergyTelemetry> {
        if unsafe { PdhCollectQueryData(self.query) } != ERROR_SUCCESS.0 {
            self.previous.clear();
            return None;
        }
        let Some(energy) = raw_values(self.energy) else {
            self.previous.clear();
            return None;
        };
        let Some(time) = raw_values(self.time) else {
            self.previous.clear();
            return None;
        };
        let mut current = HashMap::new();
        let mut channels = Vec::new();
        for (name, energy_pwh) in &energy {
            let Some(time_ms) = time.get(name).copied() else {
                continue;
            };
            let sample = Sample {
                energy_pwh: *energy_pwh,
                time_ms,
            };
            current.insert(name.clone(), sample);
            let Some(previous) = self.previous.get(name).copied() else {
                continue;
            };
            if let Some(channel) = interval_channel(name, previous, sample) {
                channels.push(channel);
            }
        }
        self.previous = current;
        (!channels.is_empty()).then_some(EnergyTelemetry {
            source: "Windows Energy Meter".to_string(),
            unit: "mWh / W".to_string(),
            measured_at_ms,
            channels,
        })
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.query) };
    }
}

fn add_counter(query: PDH_HQUERY, path: &str, counter: &mut PDH_HCOUNTER) -> u32 {
    let path: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { PdhAddEnglishCounterW(query, PCWSTR(path.as_ptr()), 0, counter) }
}

fn raw_values(counter: PDH_HCOUNTER) -> Option<HashMap<String, i64>> {
    let mut bytes = 0u32;
    let mut count = 0u32;
    let status = unsafe { PdhGetRawCounterArrayW(counter, &mut bytes, &mut count, None) };
    if status != PDH_MORE_DATA && status != ERROR_SUCCESS.0 {
        return None;
    }
    if count == 0 {
        return Some(HashMap::new());
    }
    let required = (count as usize).saturating_mul(std::mem::size_of::<PDH_RAW_COUNTER_ITEM_W>());
    let words = (bytes as usize)
        .max(required)
        .div_ceil(std::mem::size_of::<u64>());
    let mut buffer = vec![0u64; words];
    let items = buffer.as_mut_ptr() as *mut PDH_RAW_COUNTER_ITEM_W;
    let status = unsafe { PdhGetRawCounterArrayW(counter, &mut bytes, &mut count, Some(items)) };
    if status != ERROR_SUCCESS.0 {
        return None;
    }
    let mut values = HashMap::with_capacity(count as usize);

    for item in unsafe { std::slice::from_raw_parts(items, count as usize) } {
        if !valid_counter_status(item.RawValue.CStatus) {
            continue;
        }

        let name = unsafe { PWSTR(item.szName.0).to_string().ok()? };
        if !name.eq_ignore_ascii_case("_Total") {
            values.insert(name, item.RawValue.FirstValue);
        }
    }
    Some(values)
}

fn valid_counter_status(status: u32) -> bool {
    matches!(status, PDH_CSTATUS_VALID_DATA | PDH_CSTATUS_NEW_DATA)
}

fn channel_coverage(name: &str) -> &'static str {
    let suffix = name.rsplit('_').next().unwrap_or_default();
    if suffix.eq_ignore_ascii_case("pkg") {
        "CPU package; overlaps CPU core channels"
    } else if suffix.eq_ignore_ascii_case("core") {
        "CPU core; overlaps CPU package channel"
    } else {
        "Windows energy-meter channel; coverage reported by hardware"
    }
}

fn interval_channel(name: &str, previous: Sample, current: Sample) -> Option<EnergyChannel> {
    let delta_pwh = current.energy_pwh.checked_sub(previous.energy_pwh)?;
    let delta_ms = current.time_ms.checked_sub(previous.time_ms)?;
    if delta_ms <= 0 || delta_pwh < 0 {
        return None;
    }
    Some(EnergyChannel {
        coverage: channel_coverage(name).to_string(),
        name: name.to_string(),
        interval_ms: u64::try_from(delta_ms).ok()?,
        energy_mwh: delta_pwh as f64 / PICOWATTHOURS_PER_MWH,
        average_watts: delta_pwh as f64 * WATTS_PER_PWH_MILLISECOND / delta_ms as f64,
    })
}

#[cfg(test)]
#[path = "tests/energy.rs"]
mod tests;
