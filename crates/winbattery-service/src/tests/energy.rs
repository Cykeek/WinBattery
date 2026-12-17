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
            (channel.average_watts - expected_watts).abs() <= expected_watts.abs().max(1.0) * 1e-12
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
