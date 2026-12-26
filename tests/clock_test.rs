#![allow(missing_docs)]
#![cfg(not(loom))]

use snowflake_me::{ClockDriftStrategy, DecomposedSnowflake, Error, Snowflake};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

fn generator(clock: Arc<AtomicI64>, strategy: ClockDriftStrategy) -> Snowflake {
    Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(1_000)
        .clock_source(move || clock.load(Ordering::SeqCst))
        .clock_drift_strategy(strategy)
        .finalize()
        .unwrap()
}

#[test]
fn last_timestamp_survives_rollback_past_epoch_for_single_and_batch() {
    let clock = Arc::new(AtomicI64::new(1_010));
    let sf = generator(clock.clone(), ClockDriftStrategy::LastTimestamp);
    let first = sf.next_id().unwrap();
    clock.store(999, Ordering::SeqCst);
    let second = sf.next_id().unwrap();
    let batch = sf.next_ids(2).unwrap();
    assert_eq!(sf.decompose(second).time, 10);
    assert_eq!(sf.decompose(batch[1]).sequence, 3);
    assert!(first < second && second < batch[0] && batch[0] < batch[1]);
}

#[test]
fn single_reservation_preserves_a_one_read_rollback() {
    let clock = Arc::new(AtomicI64::new(1_010));
    let read = clock.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(2))
        .start_time(1_000)
        .clock_source(move || read.swap(1_010, Ordering::Relaxed))
        .clock_drift_strategy(ClockDriftStrategy::Error)
        .finalize()
        .unwrap();
    let first = sf.next_id().unwrap();
    clock.store(1_009, Ordering::Relaxed);
    assert!(matches!(
        sf.next_id(),
        Err(Error::ClockDrift {
            last_time: 10,
            current_time: 9
        })
    ));
    assert_eq!(sf.next_id().unwrap().as_u64(), first.as_u64() + 1);
}

#[cfg(feature = "std")]
#[test]
fn a_single_cannot_carry_into_node_bits_when_the_tick_is_full() {
    let clock = Arc::new(AtomicI64::new(1_000));
    let read = clock.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(31))
        .data_center_id(&|| Ok(31))
        .bit_len_time(52)
        .bit_len_sequence(1)
        .start_time(1_000)
        .clock_source(move || read.load(Ordering::Relaxed))
        .wait_timeout(std::time::Duration::ZERO)
        .finalize()
        .unwrap();
    for tick in 0..2 {
        clock.store(1_000 + tick, Ordering::Relaxed);
        for sequence in 0..2 {
            assert_eq!(
                sf.next_id().unwrap(),
                sf.compose(tick as u64, 31, 31, sequence).unwrap()
            );
        }
        assert!(matches!(sf.next_id(), Err(Error::WaitTimeout)));
    }
}

#[test]
fn error_strategy_reports_signed_timestamp_before_epoch() {
    let clock = Arc::new(AtomicI64::new(1_010));
    let sf = generator(clock.clone(), ClockDriftStrategy::Error);
    sf.next_id().unwrap();
    clock.store(i64::MIN, Ordering::SeqCst);
    assert!(matches!(
        sf.next_id(),
        Err(Error::BeforeEpoch {
            timestamp: i64::MIN,
            start_time: 1_000
        })
    ));
}

#[test]
fn last_timestamp_before_first_id_cannot_reuse_an_uninitialized_timestamp() {
    let clock = Arc::new(AtomicI64::new(1_000));
    let sf = generator(clock.clone(), ClockDriftStrategy::LastTimestamp);
    clock.store(999, Ordering::SeqCst);
    assert!(matches!(sf.next_id(), Err(Error::BeforeEpoch { .. })));
}

#[test]
fn signed_extreme_elapsed_time_returns_limit_error_without_overflow() {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(i64::MIN)
        .clock_source(|| i64::MAX)
        .finalize()
        .unwrap();
    assert!(matches!(sf.next_id(), Err(Error::OverTimeLimit)));
    assert!(matches!(sf.next_ids(2), Err(Error::OverTimeLimit)));
}

#[test]
fn zero_sequence_layout_can_issue_first_id_at_exact_epoch() {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .clock_source(|| 0)
        .bit_len_time(53)
        .bit_len_sequence(0)
        .finalize()
        .unwrap();
    assert_eq!(sf.next_id().unwrap().as_u64(), 0);
}

fn exhausted_then_rollback(strategy: ClockDriftStrategy, batch: bool) -> Error {
    let stage = Arc::new(AtomicUsize::new(0));
    let observed = stage.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .bit_len_time(52)
        .bit_len_sequence(1)
        .clock_source(move || match observed.load(Ordering::SeqCst) {
            0 => 100,
            _ => match observed.fetch_add(1, Ordering::SeqCst) {
                1 => 100,
                2..=10 => 0,
                _ => panic!("clock rollback was not detected inside the wait loop"),
            },
        })
        .clock_drift_strategy(strategy)
        .max_clock_drift_ms(10)
        .finalize()
        .unwrap();
    sf.next_ids(2).unwrap();
    stage.store(1, Ordering::SeqCst);
    if batch {
        sf.next_ids(2).unwrap_err()
    } else {
        sf.next_id().unwrap_err()
    }
}

#[test]
fn sequence_wait_rechecks_drift_limit_for_single_and_batch() {
    for batch in [false, true] {
        assert!(matches!(
            exhausted_then_rollback(ClockDriftStrategy::Wait, batch),
            Error::ClockDriftExceeded {
                drift_ms: 100,
                max_ms: 10
            }
        ));
    }
}

#[test]
fn sequence_wait_rechecks_error_strategy_for_single_and_batch() {
    for batch in [false, true] {
        assert!(matches!(
            exhausted_then_rollback(ClockDriftStrategy::Error, batch),
            Error::ClockDrift {
                last_time: 100,
                current_time: 0
            }
        ));
    }
}

#[test]
fn wait_strategy_measures_rollback_past_epoch_without_unsigned_wrap() {
    let clock = Arc::new(AtomicI64::new(1_010));
    let read_clock = clock.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(1_000)
        .clock_source(move || read_clock.load(Ordering::SeqCst))
        .max_clock_drift_ms(10)
        .finalize()
        .unwrap();
    sf.next_id().unwrap();
    clock.store(999, Ordering::SeqCst);
    assert!(matches!(
        sf.next_id(),
        Err(Error::ClockDriftExceeded {
            drift_ms: 11,
            max_ms: 10
        })
    ));
}

#[test]
fn wait_strategy_reuses_remaining_sequences_when_clock_catches_up() {
    let stage = Arc::new(AtomicUsize::new(0));
    let read_stage = stage.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .clock_source(move || {
            if read_stage.load(Ordering::SeqCst) == 1 {
                read_stage.store(2, Ordering::SeqCst);
                99
            } else {
                100
            }
        })
        .finalize()
        .unwrap();
    sf.next_id().unwrap();
    stage.store(1, Ordering::SeqCst);
    assert_eq!(sf.decompose(sf.next_id().unwrap()).sequence, 1);
}

#[test]
fn exhausted_final_timestamp_returns_time_limit_without_waiting() {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .clock_source(|| i64::MAX)
        .bit_len_time(63)
        .bit_len_sequence(0)
        .bit_len_data_center_id(0)
        .bit_len_machine_id(0)
        .finalize()
        .unwrap();
    sf.next_id().unwrap();
    assert!(matches!(sf.next_id(), Err(Error::OverTimeLimit)));
}

#[test]
fn last_representable_clock_reading_exhausts_even_with_time_bits_left() {
    for strategy in [
        ClockDriftStrategy::Wait,
        ClockDriftStrategy::Error,
        ClockDriftStrategy::LastTimestamp,
    ] {
        let reads = Arc::new(AtomicUsize::new(0));
        let clock_reads = reads.clone();
        let sf = Snowflake::builder()
            .machine_id(&|| Ok(1))
            .data_center_id(&|| Ok(2))
            .start_time(i64::MAX - 1)
            .clock_source(move || {
                assert!(
                    clock_reads.fetch_add(1, Ordering::Relaxed) < 10,
                    "unbounded wait"
                );
                i64::MAX
            })
            .clock_drift_strategy(strategy)
            .bit_len_time(52)
            .bit_len_sequence(1)
            .finalize()
            .unwrap();
        let mut ids = vec![sf.next_id().unwrap()];
        assert!(matches!(
            sf.next_ids_into(2, &mut ids),
            Err(Error::OverTimeLimit)
        ));
        assert_eq!(
            ids,
            [
                sf.compose(1, 2, 1, 0).unwrap(),
                sf.compose(1, 2, 1, 1).unwrap()
            ]
        );
        let before = reads.load(Ordering::Relaxed);
        assert!(matches!(sf.try_next_id(), Err(Error::OverTimeLimit)));
        assert!(matches!(sf.clone().next_id(), Err(Error::OverTimeLimit)));
        assert_eq!(reads.load(Ordering::Relaxed), before);
        // The wire layout itself can still represent larger elapsed values.
        assert!(sf.compose(2, 2, 1, 0).is_ok());
    }
}

#[test]
fn wide_elapsed_times_saturate_only_when_conversion_overflows() {
    let parts = |time| DecomposedSnowflake::decompose(time, 63, 0, 0, 0);
    let max_whole_ms = i64::MAX as u64 / 1_000_000;
    assert_eq!(
        parts(max_whole_ms).nanos_time(),
        max_whole_ms as i64 * 1_000_000
    );
    assert_eq!(parts(max_whole_ms + 1).nanos_time(), i64::MAX);
    assert_eq!(parts(i64::MAX as u64).nanos_time(), i64::MAX);
    assert_eq!(parts(i64::MAX as u64).absolute_millis(i64::MIN), -1);
    assert_eq!(parts(1).absolute_millis(i64::MAX), i64::MAX);
    assert_eq!(parts(1 << 63).absolute_millis(i64::MIN), 0);
    assert_eq!(parts(u64::MAX).absolute_millis(0), i64::MAX);
}

#[cfg(feature = "std")]
#[test]
fn timeout_bounds_stalled_clocks_for_every_strategy() {
    for strategy in [
        ClockDriftStrategy::Wait,
        ClockDriftStrategy::Error,
        ClockDriftStrategy::LastTimestamp,
    ] {
        let sf = Snowflake::builder()
            .machine_id(&|| Ok(0))
            .data_center_id(&|| Ok(0))
            .start_time(0)
            .clock_source(|| 100)
            .bit_len_time(53)
            .bit_len_sequence(0)
            .clock_drift_strategy(strategy)
            .wait_timeout(std::time::Duration::ZERO)
            .finalize()
            .unwrap();
        sf.next_id().unwrap();
        assert!(matches!(sf.next_id(), Err(Error::WaitTimeout)));
        assert!(matches!(sf.next_ids(2), Err(Error::WaitTimeout)));
    }
}

#[test]
fn exhausted_final_timestamp_cannot_wait_forever_after_rollback() {
    for strategy in [
        ClockDriftStrategy::Wait,
        ClockDriftStrategy::Error,
        ClockDriftStrategy::LastTimestamp,
    ] {
        let clock = Arc::new(AtomicI64::new(i64::MAX));
        let read_clock = clock.clone();
        let sf = Snowflake::builder()
            .machine_id(&|| Ok(0))
            .data_center_id(&|| Ok(0))
            .start_time(0)
            .clock_source(move || read_clock.load(Ordering::SeqCst))
            .clock_drift_strategy(strategy)
            .bit_len_time(63)
            .bit_len_sequence(0)
            .bit_len_data_center_id(0)
            .bit_len_machine_id(0)
            .finalize()
            .unwrap();
        sf.next_id().unwrap();
        clock.store(-1, Ordering::SeqCst);
        assert!(matches!(sf.next_id(), Err(Error::OverTimeLimit)));
    }
}

#[cfg(feature = "std")]
#[test]
fn positive_wait_timeout_expires_while_the_clock_stays_stalled() {
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    let waiting_since = Arc::new(OnceLock::<Instant>::new());
    let clock_waiting_since = waiting_since.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .clock_source(move || {
            // Release an incorrectly unbounded wait, so a regression produces
            // a failed assertion instead of hanging the test binary.
            if clock_waiting_since
                .get()
                .is_some_and(|started| started.elapsed() >= Duration::from_secs(1))
            {
                101
            } else {
                100
            }
        })
        .bit_len_time(53)
        .bit_len_sequence(0)
        .wait_timeout(Duration::from_millis(5))
        .finalize()
        .unwrap();
    sf.next_id().unwrap();
    waiting_since.set(Instant::now()).unwrap();
    assert!(matches!(sf.next_id(), Err(Error::WaitTimeout)));
}

#[cfg(feature = "std")]
#[test]
fn late_rollback_recovery_does_not_consume_the_next_sequence() {
    use std::time::Duration;

    let stage = Arc::new(AtomicUsize::new(0));
    let clock = stage.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .clock_source(move || match clock.load(Ordering::Relaxed) {
            1 => {
                clock.store(2, Ordering::Relaxed);
                99
            }
            2 => {
                clock.store(3, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(10));
                100
            }
            _ => 100,
        })
        .wait_timeout(Duration::from_millis(5))
        .finalize()
        .unwrap();
    let first = sf.next_id().unwrap();
    stage.store(1, Ordering::Relaxed);
    assert!(matches!(sf.next_id(), Err(Error::WaitTimeout)));
    assert_eq!(sf.next_id().unwrap(), first.as_u64() + 1);
}

#[cfg(feature = "std")]
#[test]
fn batch_wait_timeout_budget_is_shared_after_a_chunk_completes() {
    use std::time::Duration;

    let stage = Arc::new(AtomicUsize::new(0));
    let clock_stage = stage.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .clock_source(move || match clock_stage.load(Ordering::Relaxed) {
            0 => 100,
            1 => {
                clock_stage.store(2, Ordering::Relaxed);
                100 // Exhaustion starts the wait budget.
            }
            2 => {
                clock_stage.store(3, Ordering::Relaxed);
                101 // One chunk succeeds, the budget remains active.
            }
            3 => {
                std::thread::sleep(Duration::from_millis(75));
                102
            }
            _ => 102,
        })
        .bit_len_time(53)
        .bit_len_sequence(0)
        .wait_timeout(Duration::from_millis(50))
        .finalize()
        .unwrap();
    sf.next_id().unwrap();
    stage.store(1, Ordering::Relaxed);
    let mut output = Vec::new();
    assert!(matches!(
        sf.next_ids_into(2, &mut output),
        Err(Error::WaitTimeout)
    ));
    // A slow callback must not publish timestamp 102 after the deadline.
    // Scheduling can exhaust the budget even before the first chunk.
    assert!(output.len() <= 1);
    if let Some(id) = output.first() {
        assert_eq!(sf.decompose(*id).time, 101);
    }
    stage.store(4, Ordering::Relaxed);
    assert_eq!(sf.decompose(sf.try_next_id().unwrap().unwrap()).time, 102);
}

#[test]
fn polling_does_not_wait_or_consume_ids_on_rollback_or_exhaustion() {
    let now = Arc::new(AtomicI64::new(1_010));
    let clock = now.clone();
    let reads = AtomicUsize::new(0);
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(3))
        .data_center_id(&|| Ok(2))
        .start_time(1_000)
        .bit_len_time(52)
        .bit_len_sequence(1)
        .max_clock_drift_ms(2)
        .clock_source(move || {
            assert!(
                reads.fetch_add(1, Ordering::Relaxed) < 32,
                "poll waited for the clock"
            );
            clock.load(Ordering::Relaxed)
        })
        .finalize()
        .unwrap();
    assert_eq!(
        sf.try_next_id().unwrap(),
        Some(sf.compose(10, 2, 3, 0).unwrap())
    );
    now.store(1_008, Ordering::Relaxed);
    assert_eq!(sf.clone().try_next_id().unwrap(), None);
    now.store(1_007, Ordering::Relaxed);
    assert!(matches!(
        sf.try_next_id(),
        Err(Error::ClockDriftExceeded {
            drift_ms: 3,
            max_ms: 2
        })
    ));
    now.store(1_010, Ordering::Relaxed);
    assert_eq!(sf.next_id().unwrap(), sf.compose(10, 2, 3, 1).unwrap());
    assert_eq!(sf.try_next_id().unwrap(), None);
    now.store(1_011, Ordering::Relaxed);
    assert_eq!(
        sf.try_next_id().unwrap(),
        Some(sf.compose(11, 2, 3, 0).unwrap())
    );
}

#[test]
fn polling_respects_error_and_last_timestamp_strategies() {
    let now = Arc::new(AtomicI64::new(1_010));
    let strict = generator(now.clone(), ClockDriftStrategy::Error);
    let reuse = generator(now.clone(), ClockDriftStrategy::LastTimestamp);
    strict.next_id().unwrap();
    let first = reuse.next_id().unwrap();
    now.store(1_009, Ordering::Relaxed);
    assert!(matches!(
        strict.try_next_id(),
        Err(Error::ClockDrift {
            last_time: 10,
            current_time: 9
        })
    ));
    assert_eq!(reuse.try_next_id().unwrap().unwrap(), first.as_u64() + 1);
    now.store(999, Ordering::Relaxed);
    assert!(matches!(
        strict.try_next_id(),
        Err(Error::BeforeEpoch { .. })
    ));
}
