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
    // SAFETY: PDH filled `count` entries into the aligned buffer; each entry is
    // read before the buffer is dropped.
    for item in unsafe { std::slice::from_raw_parts(items, count as usize) } {
        if !valid_counter_status(item.RawValue.CStatus) {
            continue;
        }
        // SAFETY: PDH returns a valid null-terminated instance name for this
        // item; the pointer remains valid during this loop.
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
mod tests {
    use super::*;

    #[test]
    fn pwh_and_milliseconds_convert_to_mwh_and_watts() {
        assert_eq!(5_000_000_000.0 / PICOWATTHOURS_PER_MWH, 5.0);
        assert_eq!(5_000_000_000.0 * WATTS_PER_PWH_MILLISECOND / 1_000.0, 18.0);
    }

    #[test]
    fn mixed_channel_intervals_preserve_each_duration_in_ipc() {
        let previous = Sample {
            energy_pwh: 100,
            time_ms: 100,
        };
        for interval_ms in [1, 2] {
            let channel = interval_channel(
                "test",
                previous,
                Sample {
                    energy_pwh: 1_000_100,
                    time_ms: 100 + interval_ms,
                },
            )
            .unwrap();
            assert_eq!(
                serde_json::to_value(&channel).unwrap()["interval_ms"],
                serde_json::json!(interval_ms)
            );
            let expected_watts = channel.energy_mwh * 3600.0 / interval_ms as f64;
            assert!((channel.average_watts - expected_watts).abs() < 1e-12);
        }
    }

    #[test]
    fn overlapping_channels_are_named_without_being_added() {
        assert!(channel_coverage("rapl_package0_pkg").contains("overlaps"));
        assert!(channel_coverage("RAPL_Package0_PKG").contains("overlaps"));
        assert!(channel_coverage("rapl_package0_core0_core").contains("overlaps"));
        assert!(channel_coverage("RAPL_Package0_Core0_CORE").contains("overlaps"));
    }

    #[test]
    fn invalid_or_reset_intervals_are_unavailable() {
        let baseline = Sample {
            energy_pwh: 100,
            time_ms: 100,
        };
        assert!(
            interval_channel(
                "x",
                baseline,
                Sample {
                    energy_pwh: 100,
                    time_ms: 110,
                }
            )
            .is_some()
        );
        assert!(
            interval_channel(
                "x",
                baseline,
                Sample {
                    energy_pwh: 90,
                    time_ms: 110,
                }
            )
            .is_none()
        );
        assert!(
            interval_channel(
                "x",
                baseline,
                Sample {
                    energy_pwh: 110,
                    time_ms: 90,
                }
            )
            .is_none()
        );
    }

    #[test]
    fn valid_counter_status_accepts_new_and_current_data_only() {
        assert!(valid_counter_status(PDH_CSTATUS_VALID_DATA));
        assert!(valid_counter_status(PDH_CSTATUS_NEW_DATA));
        assert!(!valid_counter_status(0x8000_0001));
    }

    #[test]
    fn sampler_poll_is_nonblocking_and_dropped_reader_exits_after_release() {
        let (entered_send, entered_receive) = mpsc::sync_channel(1);
        let (release_send, release_receive) = mpsc::sync_channel(1);
        let (exited_send, exited_receive) = mpsc::sync_channel::<()>(1);
        let mut sampler = Sampler::spawn_with(move || {
            Some(move |_| {
                let _reader_alive = &exited_send;
                let _ = entered_send.send(());
                let _ = release_receive.recv();
                None
            })
        })
        .unwrap();
        assert!(sampler.poll(1).is_none());
        entered_receive
            .recv_timeout(Duration::from_secs(1))
            .unwrap();
        let (poll_send, poll_receive) = mpsc::sync_channel(1);
        let poll_thread = std::thread::spawn(move || {
            let result = sampler.poll(2);
            drop(sampler);
            let _ = poll_send.send(result);
        });
        let polled = poll_receive.recv_timeout(Duration::from_secs(1));
        let _ = release_send.send(());
        assert_eq!(polled, Ok(None));
        poll_thread.join().unwrap();
        assert_eq!(
            exited_receive.recv_timeout(Duration::from_secs(1)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }

    #[test]
    fn sampler_unavailable_initialization_returns_none() {
        assert!(Sampler::spawn_with(|| None::<fn(u64) -> Option<EnergyTelemetry>>).is_none());
    }

    #[test]
    fn sampler_caches_success_and_clears_failure_or_disconnect() {
        let (requests, receive) = mpsc::sync_channel(1);
        let (send, results) = mpsc::sync_channel(1);
        let mut sampler = Sampler {
            requests,
            results,
            pending: false,
            latest: None,
        };
        let telemetry = EnergyTelemetry {
            source: "test".into(),
            unit: "mWh / W".into(),
            measured_at_ms: 1,
            channels: vec![EnergyChannel {
                name: "channel".into(),
                coverage: "test".into(),
                interval_ms: 1,
                energy_mwh: 1.0,
                average_watts: 1.0,
            }],
        };
        assert!(sampler.poll(1).is_none());
        assert_eq!(receive.try_recv(), Ok(1));
        send.send(Some(telemetry.clone())).unwrap();
        assert_eq!(sampler.poll(2), Some(telemetry.clone()));
        assert_eq!(receive.try_recv(), Ok(2));
        assert_eq!(sampler.poll(3), Some(telemetry.clone()));
        assert_eq!(receive.try_recv(), Err(TryRecvError::Empty));
        send.send(None).unwrap();
        assert!(sampler.poll(4).is_none());
        assert_eq!(receive.try_recv(), Ok(4));
        send.send(Some(telemetry.clone())).unwrap();
        assert_eq!(sampler.poll(5), Some(telemetry));
        assert_eq!(receive.try_recv(), Ok(5));
        drop(send);
        drop(receive);
        assert!(sampler.poll(6).is_none());
        assert!(!sampler.pending);
    }

    #[test]
    fn missing_energy_or_time_counter_is_unavailable_and_clears_baseline() {
        let missing = r"\WinBattery_Missing_Energy_Provider_20261210(*)\Missing";
        for (energy, time) in [(missing, TIME_PATH), (ENERGY_PATH, missing)] {
            if let Some(mut reader) = Reader::with_paths(energy, time) {
                reader.previous.insert(
                    "test".into(),
                    Sample {
                        energy_pwh: 100,
                        time_ms: 100,
                    },
                );
                assert!(reader.sample(101).is_none());
                assert!(reader.previous.is_empty());
                assert!(reader.sample(102).is_none());
                println!("missing counter: unavailable samples; baseline cleared");
            } else {
                println!("missing counter: initialization unavailable");
            }
        }
    }

    #[test]
    fn failed_pdh_collection_discards_previous_baseline() {
        let mut reader = Reader {
            query: PDH_HQUERY::default(),
            energy: PDH_HCOUNTER::default(),
            time: PDH_HCOUNTER::default(),
            previous: HashMap::from([(
                "test".into(),
                Sample {
                    energy_pwh: 100,
                    time_ms: 100,
                },
            )]),
        };
        assert!(reader.sample(101).is_none());
        assert!(reader.previous.is_empty());
    }

    #[test]
    #[ignore = "reads live Windows Energy Meter counters"]
    fn energy_live_reader_reads_non_total_interval() {
        let mut reader = Reader::new().expect("Energy Meter counters unavailable");
        assert!(reader.sample(winbattery_core::now_ms()).is_none());
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let telemetry = loop {
            if let Some(telemetry) = reader.sample(winbattery_core::now_ms()) {
                break telemetry;
            }
            assert!(std::time::Instant::now() < deadline, "no interval sample");
            std::thread::sleep(Duration::from_millis(100));
        };
        assert!(telemetry.valid());
        assert!(
            telemetry
                .channels
                .iter()
                .all(|channel| channel.name != "_Total")
        );
        for channel in &telemetry.channels {
            let expected_watts = channel.energy_mwh * 3600.0 / channel.interval_ms as f64;
            assert!(
                (channel.average_watts - expected_watts).abs()
                    <= expected_watts.abs().max(1.0) * 1e-12
            );
        }
        println!(
            "source={} channels(name,interval_ms,mWh,W)={:?}",
            telemetry.source,
            telemetry
                .channels
                .iter()
                .map(|channel| (
                    &channel.name,
                    channel.interval_ms,
                    channel.energy_mwh,
                    channel.average_watts
                ))
                .collect::<Vec<_>>()
        );
    }
}
