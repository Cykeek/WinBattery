use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::time::{Duration, Instant};

use winbattery_core::devlog::Level;

pub(super) type ReadFailure = (&'static str, i64);

const MAX_SAMPLE_AGE: Duration = Duration::from_secs(10);
const QUERY_BUDGET: Duration = Duration::from_secs(1);
const TEMPERATURE_UNSUPPORTED_DETAIL: i64 = -2147024895;
const UNSUPPORTED_RECHECK: Duration = Duration::from_secs(3600);

fn temperature_celsius(raw: u32) -> Option<f32> {
    let celsius = raw as f64 / 10.0 - 273.15;
    (raw != 0 && raw != u32::MAX && (-40.0..=125.0).contains(&celsius)).then_some(celsius as f32)
}

fn system_pack_index(capabilities: impl Iterator<Item = u32>) -> Option<usize> {
    let mut packs = capabilities
        .enumerate()
        .filter_map(|(index, value)| (value & 0xA000_0000 == 0x8000_0000).then_some(index));
    let index = packs.next()?;
    packs.next().is_none().then_some(index)
}

struct Sample {
    requested_at: Instant,
    value: Option<f32>,
    failure: Option<ReadFailure>,
}

fn classify_raw_failure(raw: u32) -> ReadFailure {
    if raw == 0 {
        ("temperature_raw_zero", 0)
    } else if raw == u32::MAX {
        ("temperature_raw_unknown", raw as i64)
    } else {
        ("temperature_raw_implausible", raw as i64)
    }
}

struct FailureGate {
    last: Option<ReadFailure>,
}

impl FailureGate {
    fn new() -> Self {
        Self { last: None }
    }

    fn failure(&mut self, failure: ReadFailure) -> bool {
        let changed = self.last != Some(failure);
        self.last = Some(failure);
        changed
    }

    fn success(&mut self) {
        self.last = None;
    }
}

fn unsupported_temperature(failure: ReadFailure) -> bool {
    failure.0 == "temperature_query_failed" && failure.1 == TEMPERATURE_UNSUPPORTED_DETAIL
}

fn log_sample(sample: &Sample, elapsed: Duration) {
    let duration_ms = elapsed.as_millis() as u64;
    match (sample.value, sample.failure) {
        (Some(value), _) => crate::log::detailed(
            Level::Info,
            "sensor.temperature_read",
            "battery temperature read",
            None,
            Some(duration_ms),
            Some("ok"),
            serde_json::json!({"temperature_celsius": value}),
        ),
        (None, Some((reason, detail))) => crate::log::detailed(
            Level::Warn,
            "sensor.temperature_read_failed",
            "battery temperature read failed",
            Some(reason.to_string()),
            Some(duration_ms),
            Some("error"),
            serde_json::json!({"reason": reason, "detail": detail}),
        ),
        (None, None) => crate::log::detailed(
            Level::Warn,
            "sensor.temperature_read_failed",
            "battery temperature read failed",
            Some("unknown".to_string()),
            Some(duration_ms),
            Some("error"),
            serde_json::json!({"reason": "unknown"}),
        ),
    }
}

impl Sample {
    fn completed(
        requested_at: Instant,
        result: Result<f32, ReadFailure>,
        completed_at: Instant,
    ) -> Self {
        let failure = match (completed_at.checked_duration_since(requested_at), result) {
            (Some(age), Ok(value)) if age < QUERY_BUDGET => {
                return Self {
                    requested_at,
                    value: Some(value),
                    failure: None,
                };
            }
            (Some(age), Ok(_)) => Some((
                "late_completion",
                i64::try_from(age.as_millis()).unwrap_or(i64::MAX),
            )),
            (Some(_), Err(failure)) => Some(failure),
            (None, _) => Some(("request_in_future", 0)),
        };
        Self {
            requested_at,
            value: None,
            failure,
        }
    }

    fn current(self, now: Instant, now_ms: u64) -> Option<(f32, u64)> {
        let age = now.checked_duration_since(self.requested_at)?;
        if age > MAX_SAMPLE_AGE {
            return None;
        }
        let age_ms = u64::try_from(age.as_nanos().div_ceil(1_000_000)).ok()?;
        let read_at_ms = now_ms.checked_sub(age_ms).filter(|time| *time > 0)?;
        self.value.map(|value| (value, read_at_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temperature_is_measured_tenths_kelvin_with_invalid_and_implausible_values_omitted() {
        assert!((temperature_celsius(2_981).unwrap() - 24.95).abs() < 0.001);
        assert!(temperature_celsius(2_332).is_some());
        assert!(temperature_celsius(3_981).is_some());
        for raw in [0, u32::MAX, 1, 2_000, 2_331, 3_982, 4_000] {
            assert_eq!(temperature_celsius(raw), None);
        }
        eprintln!("runtime-stats-20261205-r1 temperature success=24.95C invalid/implausible=None");
    }

    #[test]
    fn temperature_requires_one_system_pack_and_excludes_ups() {
        let read = |caps: &[u32]| system_pack_index(caps.iter().copied());
        assert_eq!(read(&[0, 0xA000_0000, 0x8000_0000]), Some(2));
        assert_eq!(read(&[]), None);
        assert_eq!(read(&[0, 0xA000_0000]), None);
        assert_eq!(read(&[0x8000_0000, 0x8000_0000]), None);
        eprintln!("runtime-stats-20261205-r1 temperature non-system/UPS/ambiguous=None");
    }

    #[test]
    fn stale_future_and_unsupported_temperature_samples_are_omitted() {
        let now = Instant::now();
        let sample = |requested_at, value| Sample {
            requested_at,
            value,
            failure: None,
        };
        assert_eq!(
            sample(now, Some(25.0)).current(now, 20_000),
            Some((25.0, 20_000))
        );
        assert_eq!(
            sample(now, Some(25.0)).current(now + MAX_SAMPLE_AGE + Duration::from_nanos(1), 30_001),
            None
        );
        assert_eq!(
            sample(now + Duration::from_secs(1), Some(25.0)).current(now, 20_000),
            None
        );
        assert_eq!(sample(now, None).current(now, 20_000), None);
        eprintln!("runtime-stats-20261205-r1 temperature unsupported/stale/future=None");
    }

    #[test]
    fn late_temperature_completion_is_rejected_even_before_sample_age_expires() {
        let now = Instant::now();
        let deadline = now + QUERY_BUDGET;
        assert_eq!(
            Sample::completed(now, Ok(25.0), now).current(now, 20_000),
            Some((25.0, 20_000))
        );
        let late = Sample::completed(now, Ok(25.0), deadline);
        assert_eq!(late.failure, Some(("late_completion", 1_000)));
        assert_eq!(late.current(deadline, 21_000), None);
        let failed = Sample::completed(now, Err(("device_list_failed", 5)), now);
        assert_eq!(failed.failure, Some(("device_list_failed", 5)));
        assert_eq!(failed.current(now, 20_000), None);
        eprintln!("runtime-stats-20261205-r1 temperature completion at deadline=None");
    }

    #[test]
    fn ioctl_output_requires_exact_bytes_and_a_successful_query() {
        assert_eq!(exact_output(Ok(()), 4, 123u32), Some(123));
        for bytes in [0, 1, 3, 5, u32::MAX] {
            assert_eq!(exact_output(Ok(()), bytes, 123u32), None);
        }
        assert_eq!(exact_output(Err(()), 4, 123u32), None);
        eprintln!(
            "runtime-stats-20261205-r1 ioctl success=exact bytes unsupported/truncated/oversized=None"
        );
    }

    #[test]
    fn pending_temperature_never_waits_or_queues_another_read() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
            mpsc,
        };

        let (started_send, started_receive) = mpsc::sync_channel(1);
        let (release_send, release_receive) = mpsc::sync_channel(1);
        let calls = Arc::new(AtomicUsize::new(0));
        let reads = Arc::clone(&calls);
        let mut reader = TemperatureReader::spawn(move |_| {
            reads.fetch_add(1, Ordering::SeqCst);
            started_send.send(()).unwrap();
            release_receive.recv().unwrap();
            Ok(25.0)
        });
        let before = Instant::now();
        assert_eq!(reader.poll(), None);
        started_receive
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        for _ in 0..1_000 {
            assert_eq!(reader.poll(), None);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(before.elapsed() < Duration::from_secs(2));
        drop(reader);
        release_send.send(()).unwrap();
        eprintln!(
            "runtime-stats-20261205-r1 temperature blocked-read polls=1000 calls=1 no wait/queue/drop join"
        );
    }

    #[test]
    fn completed_temperature_poll_rejects_stale_and_unsupported_replies() {
        let now = Instant::now();
        for (requested_at, value, expected) in [
            (now, Some(25.0), Some(25.0)),
            (now, None, None),
            (
                now - MAX_SAMPLE_AGE - Duration::from_secs(1),
                Some(25.0),
                None,
            ),
        ] {
            let (requests, request_receive) = mpsc::sync_channel(1);
            let (reply, replies) = mpsc::sync_channel(1);
            let mut reader = TemperatureReader {
                requests,
                replies,
                pending: true,
            };
            reply
                .send(Sample {
                    requested_at,
                    value,
                    failure: None,
                })
                .unwrap();
            let temperature = reader.poll();
            assert_eq!(temperature.map(|(value, _)| value), expected);
            if let Some((_, read_at_ms)) = temperature {
                assert!(read_at_ms > 0 && read_at_ms <= super::super::now_ms());
            }
            assert!(reader.pending);
            assert!(request_receive.try_recv().is_ok());
            assert!(request_receive.try_recv().is_err());
        }
        eprintln!(
            "runtime-stats-20261205-r1 temperature poll success=25C unsupported/stale=None one next request"
        );
    }

    #[test]
    fn exhausted_temperature_request_never_calls_provider() {
        let reader = TemperatureReader::spawn(|_| panic!("expired request called provider"));
        reader
            .requests
            .try_send(Instant::now() - QUERY_BUDGET - Duration::from_secs(1))
            .unwrap();
        assert_eq!(
            reader
                .replies
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .value,
            None
        );
        eprintln!("runtime-stats-20261205-r1 temperature expired request=None provider calls=0");
    }

    #[test]
    fn detached_native_reader_keeps_single_process_slot_until_exit() {
        let slot = ReaderSlot::acquire().unwrap();
        assert!(ReaderSlot::acquire().is_none());
        drop(slot);
        assert!(ReaderSlot::acquire().is_some());
    }

    #[test]
    fn temperature_timestamp_preserves_request_age_instead_of_fresh_state_time() {
        let now = Instant::now();
        let request = now - Duration::from_secs(9) - Duration::from_nanos(1);
        let sample = Sample {
            requested_at: request,
            value: Some(25.0),
            failure: None,
        };
        assert_eq!(sample.current(now, 20_000), Some((25.0, 10_999)));
        assert_eq!(
            Sample {
                requested_at: now - MAX_SAMPLE_AGE,
                value: Some(25.0),
                failure: None,
            }
            .current(now, 20_000),
            Some((25.0, 10_000))
        );
        eprintln!(
            "runtime-stats-20261206-temperature-age-r2 request-age=9000.000001ms timestamp=10999 poll=20000"
        );
    }

    #[test]
    fn temperature_timestamp_rejects_future_and_unrepresentable_request_times() {
        let now = Instant::now();
        for (requested_at, now_ms) in [
            (now + Duration::from_secs(1), 20_000),
            (now - Duration::from_secs(9), 8_999),
            (now - Duration::from_secs(9), 9_000),
        ] {
            assert_eq!(
                Sample {
                    requested_at,
                    value: Some(25.0),
                    failure: None,
                }
                .current(now, now_ms),
                None
            );
        }
        eprintln!("runtime-stats-20261206-temperature-age-r2 future/underflow/zero timestamp=None");
    }

    #[test]
    fn raw_temperature_failures_are_classified_by_value() {
        assert_eq!(classify_raw_failure(0), ("temperature_raw_zero", 0));
        assert_eq!(
            classify_raw_failure(u32::MAX),
            ("temperature_raw_unknown", u32::MAX as i64)
        );
        assert_eq!(
            classify_raw_failure(2_000),
            ("temperature_raw_implausible", 2_000)
        );
        eprintln!("devlog temperature raw failures classified zero/unknown/implausible");
    }

    #[test]
    fn unsupported_temperature_is_not_queried_on_every_poll() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let mut reader = TemperatureReader::spawn(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(("temperature_query_failed", -2147024895))
        });
        for _ in 0..3 {
            reader.poll();
            std::thread::sleep(Duration::from_millis(25));
        }
        reader.poll();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        eprintln!("devlog unsupported temperature polled 4x provider calls=1");
    }

    #[test]
    fn temperature_failure_gate_logs_only_state_changes() {
        let unsupported = ("temperature_query_failed", -2147024895);
        assert!(unsupported_temperature(unsupported));
        assert!(!unsupported_temperature(("tag_query_failed", -2147024895)));
        assert!(!unsupported_temperature(("temperature_query_failed", 5)));
        let mut gate = FailureGate::new();
        assert!(gate.failure(unsupported));
        assert!(!gate.failure(unsupported));
        assert!(gate.failure(("deadline_exceeded", 0)));
        gate.success();
        assert!(gate.failure(unsupported));
        eprintln!(
            "devlog temperature failure gate first/change/recovery logged repeats suppressed"
        );
    }
}

struct ReaderSlot;

static READER_ACTIVE: AtomicBool = AtomicBool::new(false);

impl ReaderSlot {
    fn acquire() -> Option<Self> {
        READER_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for ReaderSlot {
    fn drop(&mut self) {
        READER_ACTIVE.store(false, Ordering::Release);
    }
}

fn exact_output<T>(result: Result<(), ()>, bytes: u32, output: T) -> Option<T> {
    (result.is_ok() && bytes as usize == size_of::<T>()).then_some(output)
}

pub(super) struct TemperatureReader {
    requests: SyncSender<Instant>,
    replies: Receiver<Sample>,
    pending: bool,
}

impl TemperatureReader {
    pub(super) fn new() -> Option<Self> {
        let slot = ReaderSlot::acquire()?;
        Some(Self::spawn(move |deadline| {
            let _slot = &slot;
            native::read_until(deadline)
        }))
    }

    fn spawn(mut read: impl FnMut(Instant) -> Result<f32, ReadFailure> + Send + 'static) -> Self {
        let (requests, receive) = mpsc::sync_channel::<Instant>(1);
        let (reply, replies) = mpsc::sync_channel(1);
        let _ = std::thread::Builder::new()
            .name("battery-temperature".into())
            .spawn(move || {
                let mut gate = FailureGate::new();
                let mut unsupported: Option<(ReadFailure, Instant)> = None;
                while let Ok(requested_at) = receive.recv() {
                    let started = Instant::now();
                    let sample = match unsupported {
                        Some((failure, since)) if since.elapsed() < UNSUPPORTED_RECHECK => Sample {
                            requested_at,
                            value: None,
                            failure: Some(failure),
                        },
                        _ => {
                            unsupported = None;
                            let deadline = requested_at + QUERY_BUDGET;
                            let result = if started < deadline {
                                read(deadline)
                            } else {
                                Err(("request_expired_before_start", 0))
                            };
                            if let Err(failure) = result
                                && unsupported_temperature(failure)
                            {
                                unsupported = Some((failure, Instant::now()));
                            }
                            Sample::completed(requested_at, result, Instant::now())
                        }
                    };
                    if sample.value.is_some() {
                        gate.success();
                        log_sample(&sample, started.elapsed());
                    } else if gate.failure(sample.failure.unwrap_or(("unknown", 0))) {
                        log_sample(&sample, started.elapsed());
                    }
                    if reply.try_send(sample).is_err() {
                        break;
                    }
                }
            });
        Self {
            requests,
            replies,
            pending: false,
        }
    }

    pub(super) fn poll(&mut self) -> Option<(f32, u64)> {
        let value = if self.pending {
            match self.replies.try_recv() {
                Ok(sample) => {
                    self.pending = false;
                    let now_ms = super::now_ms();
                    sample.current(Instant::now(), now_ms)
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return None,
            }
        } else {
            None
        };
        if self.requests.try_send(Instant::now()).is_ok() {
            self.pending = true;
        }
        value
    }
}

mod native {
    use super::{
        ReadFailure, classify_raw_failure, exact_output, system_pack_index, temperature_celsius,
    };
    use std::time::Instant;
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO, SP_DEVICE_INTERFACE_DATA,
        SP_DEVICE_INTERFACE_DETAIL_DATA_W, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW,
    };
    use windows::Win32::Foundation::{
        ERROR_INSUFFICIENT_BUFFER, ERROR_NO_MORE_ITEMS, GENERIC_READ, HANDLE,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Power::{
        BATTERY_INFORMATION, BATTERY_QUERY_INFORMATION, BatteryInformation, BatteryTemperature,
        IOCTL_BATTERY_QUERY_INFORMATION, IOCTL_BATTERY_QUERY_TAG,
    };
    use windows::core::{GUID, Owned, PCWSTR};

    const GUID_DEVICE_BATTERY: GUID = GUID::from_u128(0x72631e54_78a4_11d0_bcf7_00aa00b7b32a);
    const MAX_INTERFACES: u32 = 100;
    const MAX_DETAIL_BYTES: u32 = 65_536;

    struct Pack {
        handle: Owned<HANDLE>,
        tag: u32,
        capabilities: u32,
    }

    pub(super) fn read_until(deadline: Instant) -> Result<f32, ReadFailure> {
        // SAFETY: Pinned windows 0.62.2 signature; valid GUID, null optional pointers; result uniquely owned.
        let devices = unsafe {
            Owned::new(
                SetupDiGetClassDevsW(
                    Some(&GUID_DEVICE_BATTERY),
                    PCWSTR::null(),
                    None,
                    DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
                )
                .map_err(|error| ("device_list_failed", error.code().0 as i64))?,
            )
        };
        let mut packs = Vec::new();
        for index in 0..MAX_INTERFACES {
            if Instant::now() >= deadline {
                return Err(("deadline_exceeded", 0));
            }
            let mut interface = SP_DEVICE_INTERFACE_DATA {
                cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            // SAFETY: Valid owned device list; correctly sized writable interface; stable GUID pointer.
            let enumerated = unsafe {
                SetupDiEnumDeviceInterfaces(
                    *devices,
                    None,
                    &GUID_DEVICE_BATTERY,
                    index,
                    &mut interface,
                )
            };
            if let Err(error) = enumerated {
                if error.code() != ERROR_NO_MORE_ITEMS.to_hresult() {
                    return Err(("enumerate_failed", error.code().0 as i64));
                }
                let selected = system_pack_index(packs.iter().map(|pack: &Pack| pack.capabilities))
                    .ok_or_else(|| {
                        let system_packs = packs
                            .iter()
                            .filter(|pack| pack.capabilities & 0xA000_0000 == 0x8000_0000)
                            .count();
                        if system_packs == 0 {
                            ("no_system_battery_pack", packs.len() as i64)
                        } else {
                            ("ambiguous_system_packs", system_packs as i64)
                        }
                    })?;
                let pack = &packs[selected];
                if Instant::now() >= deadline {
                    return Err(("deadline_exceeded", 0));
                }
                let query = BATTERY_QUERY_INFORMATION {
                    BatteryTag: pack.tag,
                    InformationLevel: BatteryTemperature,
                    AtRate: 0,
                };
                let raw = query_u32(
                    *pack.handle,
                    IOCTL_BATTERY_QUERY_INFORMATION,
                    &query,
                    "temperature_query_failed",
                    "temperature_query_short_output",
                )?;
                if Instant::now() >= deadline {
                    return Err(("deadline_exceeded", 0));
                }
                return temperature_celsius(raw).ok_or_else(|| classify_raw_failure(raw));
            }
            let handle = open_interface(*devices, &interface)?;
            if Instant::now() >= deadline {
                return Err(("deadline_exceeded", 0));
            }
            let tag = query_u32(
                *handle,
                IOCTL_BATTERY_QUERY_TAG,
                &0u32,
                "tag_query_failed",
                "tag_query_short_output",
            )?;
            if tag == 0 {
                return Err(("invalid_battery_tag", 0));
            }
            if Instant::now() >= deadline {
                return Err(("deadline_exceeded", 0));
            }
            let query = BATTERY_QUERY_INFORMATION {
                BatteryTag: tag,
                InformationLevel: BatteryInformation,
                AtRate: 0,
            };
            let mut info = BATTERY_INFORMATION::default();
            let mut bytes = 0;
            // SAFETY: Live synchronous read-only handle; initialized correctly sized input/output buffers.
            let result = unsafe {
                DeviceIoControl(
                    *handle,
                    IOCTL_BATTERY_QUERY_INFORMATION,
                    Some((&query as *const BATTERY_QUERY_INFORMATION).cast()),
                    size_of_val(&query) as u32,
                    Some((&mut info as *mut BATTERY_INFORMATION).cast()),
                    size_of_val(&info) as u32,
                    Some(&mut bytes),
                    None,
                )
            };
            let info = match result {
                Err(error) => return Err(("info_query_failed", error.code().0 as i64)),
                Ok(()) if bytes as usize == size_of::<BATTERY_INFORMATION>() => info,
                Ok(()) => return Err(("info_query_short_output", bytes as i64)),
            };
            packs.push(Pack {
                handle,
                tag,
                capabilities: info.Capabilities,
            });
        }
        Err(("interface_limit_exceeded", MAX_INTERFACES as i64))
    }

    fn open_interface(
        devices: HDEVINFO,
        interface: &SP_DEVICE_INTERFACE_DATA,
    ) -> Result<Owned<HANDLE>, ReadFailure> {
        let mut required = 0;
        // SAFETY: Live list/interface; null detail buffer requests size in writable required variable.
        let outcome = unsafe {
            SetupDiGetDeviceInterfaceDetailW(devices, interface, None, 0, Some(&mut required), None)
        };
        let error = match outcome {
            Ok(()) => return Err(("interface_detail_unexpected_ok", 0)),
            Err(error) => error,
        };
        if error.code() != ERROR_INSUFFICIENT_BUFFER.to_hresult() {
            return Err(("interface_detail_size_failed", error.code().0 as i64));
        }
        if !(size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32..=MAX_DETAIL_BYTES)
            .contains(&required)
        {
            return Err(("interface_detail_size_invalid", required as i64));
        }
        let mut storage = vec![0u32; (required as usize).div_ceil(size_of::<u32>())];
        let detail = storage
            .as_mut_ptr()
            .cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        let capacity = required;
        // SAFETY: u32 storage has detail's alignment; allocation covers capacity; cbSize matches pinned layout.
        unsafe {
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            SetupDiGetDeviceInterfaceDetailW(
                devices,
                interface,
                Some(detail),
                capacity,
                Some(&mut required),
                None,
            )
            .map_err(|error| ("interface_detail_failed", error.code().0 as i64))?;
        }
        if required > capacity || required < 6 || required % 2 != 0 {
            return Err(("interface_detail_invalid_size", required as i64));
        }
        // SAFETY: Successful fill initialized the validated byte range; DevicePath starts after the DWORD header.
        let path = unsafe {
            std::slice::from_raw_parts(
                storage.as_ptr().cast::<u16>().add(2),
                (required as usize - 4) / 2,
            )
        };
        if path.first() == Some(&0) || !path.contains(&0) {
            return Err(("interface_path_invalid", 0));
        }
        // SAFETY: Validated NUL-terminated path remains live; read-only synchronous handle is uniquely owned.
        unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                GENERIC_READ.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                None,
            )
            .map(|handle| Owned::new(handle))
            .map_err(|error| ("interface_open_failed", error.code().0 as i64))
        }
    }

    fn query_u32<T>(
        handle: HANDLE,
        code: u32,
        input: &T,
        io_reason: &'static str,
        short_reason: &'static str,
    ) -> Result<u32, ReadFailure> {
        let mut output = 0u32;
        let mut bytes = 0;
        // SAFETY: Live synchronous read-only handle; fully initialized input, writable ULONG and byte-count buffers.
        let result = unsafe {
            DeviceIoControl(
                handle,
                code,
                Some((input as *const T).cast()),
                size_of_val(input) as u32,
                Some((&mut output as *mut u32).cast()),
                size_of_val(&output) as u32,
                Some(&mut bytes),
                None,
            )
        };
        let short_output = result.is_ok();
        let detail = match &result {
            Err(error) => error.code().0 as i64,
            Ok(()) => bytes as i64,
        };
        exact_output(result.map_err(|_| ()), bytes, output).ok_or(if short_output {
            (short_reason, detail)
        } else {
            (io_reason, detail)
        })
    }
}
