//! Regression coverage for configuration validation and injected clock setup.

use snowflake_me::{Builder, ClockDriftStrategy, DecomposedSnowflake, Error, Snowflake};

fn builder() -> Builder<'static> {
    Snowflake::builder()
        .start_time(0)
        .clock_source(|| 0)
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
}

#[test]
fn invalid_bit_layouts_return_errors_without_overflowing() {
    let invalid_layouts = [
        (255, 54, 5, 5), // The old u8 sum wrapped to 63 in release builds.
        (255, 255, 255, 255),
        (64, 0, 0, 0),
        (0, 64, 0, 0),
        (41, 12, 5, 6),
        (0, 0, 0, 0),
        (30, 0, 17, 16), // Node IDs are represented as u16.
        (30, 0, 16, 17),
    ];

    for (time, sequence, data_center, machine) in invalid_layouts {
        let result = builder()
            .bit_len_time(time)
            .bit_len_sequence(sequence)
            .bit_len_data_center_id(data_center)
            .bit_len_machine_id(machine)
            .finalize();

        assert!(
            matches!(result, Err(Error::InvalidBitLength(t, s, d, m))
                if (t, s, d, m) == (time, sequence, data_center, machine)),
            "invalid layout {time}/{sequence}/{data_center}/{machine} was not rejected"
        );
    }
}

#[test]
fn standalone_decoding_supports_node_fields_wider_than_builder_ids() {
    let raw = i64::MAX as u64;
    assert_eq!(
        DecomposedSnowflake::decompose(raw, 0, 0, 63, 0).data_center_id,
        raw
    );
    assert_eq!(
        DecomposedSnowflake::decompose(raw, 0, 0, 0, 63).machine_id,
        raw
    );
}

#[test]
#[should_panic(expected = "Total bit length must be 63")]
fn standalone_decoding_validates_widths_before_shifting() {
    let _ = DecomposedSnowflake::decompose(0, 255, 54, 5, 5);
}

#[test]
fn sixteen_bit_node_ids_preserve_the_full_u16_range() {
    let sf = builder()
        .bit_len_time(30)
        .bit_len_sequence(1)
        .bit_len_data_center_id(16)
        .bit_len_machine_id(16)
        .machine_id(&|| Ok(u16::MAX))
        .data_center_id(&|| Ok(u16::MAX))
        .clock_source(|| 1)
        .finalize()
        .unwrap();

    let parts = sf.decompose(sf.next_id().unwrap());
    assert_eq!(
        (
            parts.time,
            parts.sequence,
            parts.data_center_id,
            parts.machine_id
        ),
        (1, 0, u64::from(u16::MAX), u64::from(u16::MAX))
    );
}

#[test]
fn maximum_time_width_can_generate_at_the_epoch() {
    let sf = builder()
        .bit_len_time(63)
        .bit_len_sequence(0)
        .bit_len_data_center_id(0)
        .bit_len_machine_id(0)
        .finalize()
        .unwrap();

    let bounds = sf.id_range_at(i64::MAX).unwrap();
    assert_eq!(*bounds.start(), i64::MAX as u64);
    assert_eq!(bounds.start(), bounds.end());
    assert_eq!(sf.next_id().unwrap().as_u64(), 0);
}

#[test]
fn maximum_sequence_width_can_generate_at_the_epoch() {
    let sf = builder()
        .bit_len_time(0)
        .bit_len_sequence(63)
        .bit_len_data_center_id(0)
        .bit_len_machine_id(0)
        .finalize()
        .unwrap();

    let bounds = sf.id_range_at(0).unwrap();
    assert_eq!(*bounds.start(), 0u64);
    assert_eq!(*bounds.end(), i64::MAX as u64);
    assert!(matches!(sf.id_range_at(1), Err(Error::OverTimeLimit)));
    let ids = sf.next_ids(2).unwrap();
    assert_eq!((ids[0].as_u64(), ids[1].as_u64()), (0, 1));
}

#[test]
fn timestamp_bounds_cover_all_nodes_without_reading_or_advancing_the_clock() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let enabled = Arc::new(AtomicBool::new(true));
    let clock = enabled.clone();
    let sf = builder()
        .start_time(-10)
        .clock_source(move || {
            assert!(clock.load(Ordering::Relaxed));
            -9
        })
        .finalize()
        .unwrap();
    enabled.store(false, Ordering::Relaxed);
    let bounds = sf.id_range_at(-9).unwrap();
    assert_eq!(*bounds.start(), sf.compose(1, 0, 0, 0).unwrap());
    assert_eq!(*bounds.end(), sf.compose(1, 31, 31, 4095).unwrap());
    assert!(matches!(
        sf.id_range_at(-11),
        Err(Error::BeforeEpoch {
            timestamp: -11,
            start_time: -10
        })
    ));
    assert!(matches!(
        sf.id_range_at((1 << 41) - 10),
        Err(Error::OverTimeLimit)
    ));
    enabled.store(true, Ordering::Relaxed);
    assert_eq!(sf.next_id().unwrap(), *bounds.start());
}

#[test]
fn zero_width_machine_id_rejects_nonzero_values() {
    let result = builder()
        .bit_len_machine_id(0)
        .bit_len_sequence(17)
        .machine_id(&|| Ok(1))
        .finalize();

    assert!(matches!(result, Err(Error::MachineIdFailed(_))));
}

#[test]
fn zero_width_data_center_id_rejects_nonzero_values() {
    let result = builder()
        .bit_len_data_center_id(0)
        .bit_len_sequence(17)
        .data_center_id(&|| Ok(1))
        .finalize();

    assert!(matches!(result, Err(Error::DataCenterIdFailed(_))));
}

#[test]
fn data_center_resolution_and_validation_fail_independently() {
    let failed = builder()
        .data_center_id(&|| Err("unavailable".into()))
        .check_data_center_id(&|_| panic!("invalid ID must not reach validation"))
        .finalize();
    assert!(matches!(failed, Err(Error::DataCenterIdFailed(_))));
    let rejected = builder()
        .data_center_id(&|| Ok(7))
        .check_data_center_id(&|dc| dc != 7)
        .finalize();
    assert!(matches!(rejected, Err(Error::CheckDataCenterIdFailed)));
}

#[cfg(not(feature = "ip-fallback"))]
#[test]
fn missing_node_ids_do_not_silently_default_to_zero() {
    assert!(matches!(Snowflake::new(), Err(Error::MachineIdFailed(_))));
    let incomplete = Builder::default().machine_id(&|| Ok(1)).finalize();
    assert!(matches!(incomplete, Err(Error::DataCenterIdFailed(_))));
}

#[test]
fn negative_clock_drift_limit_is_rejected_for_every_strategy() {
    for strategy in [
        ClockDriftStrategy::Wait,
        ClockDriftStrategy::Error,
        ClockDriftStrategy::LastTimestamp,
    ] {
        let result = builder()
            .clock_drift_strategy(strategy)
            .max_clock_drift_ms(-1)
            .finalize();

        assert!(matches!(result, Err(Error::InvalidClockDrift(-1))));
    }
}

#[test]
fn zero_clock_drift_limit_is_accepted() {
    assert!(builder().max_clock_drift_ms(0).finalize().is_ok());
}

#[test]
fn start_time_validation_uses_the_custom_clock() {
    // A deterministic clock may use an epoch far beyond the system clock.
    let sf = builder()
        .start_time(i64::MAX)
        .clock_source(|| i64::MAX)
        .finalize()
        .unwrap();

    assert_eq!(sf.next_id().unwrap().as_u64(), 0);
}

#[cfg(feature = "std")]
#[test]
fn start_time_ahead_of_the_custom_clock_is_rejected() {
    let result = builder().start_time(1).clock_source(|| 0).finalize();

    assert!(matches!(result, Err(Error::StartTimeAheadOfCurrentTime(1))));
}
