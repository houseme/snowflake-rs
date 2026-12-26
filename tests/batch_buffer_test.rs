#![allow(missing_docs)]
#![cfg(not(loom))]

use snowflake_me::{ClockDriftStrategy, Error, Snowflake, SnowflakeId};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn batch_buffer_reuses_capacity_and_appends_without_clearing() {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .clock_source(|| 100)
        .finalize()
        .unwrap();
    let mut ids = Vec::with_capacity(20);
    let original_pointer = ids.as_ptr();
    ids.push(SnowflakeId::new(42));
    sf.next_ids_into(10, &mut ids).unwrap();
    assert_eq!(ids[0].as_u64(), 42);
    assert_eq!(ids.len(), 11);
    assert_eq!(ids.as_ptr(), original_pointer);
    assert!(ids[1..].windows(2).all(|pair| pair[0] < pair[1]));
    let previous_last = *ids.last().unwrap();
    ids.clear();
    sf.next_ids_into(10, &mut ids).unwrap();
    assert_eq!(ids.as_ptr(), original_pointer);
    assert!(ids[0] > previous_last);
}

#[test]
fn partial_batch_remains_in_buffer_and_is_never_reissued() {
    let reads = Arc::new(AtomicUsize::new(0));
    let clock_reads = reads.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .clock_source(move || match clock_reads.fetch_add(1, Ordering::SeqCst) {
            0 => 100,
            _ => 99,
        })
        .clock_drift_strategy(ClockDriftStrategy::Error)
        .bit_len_time(52)
        .bit_len_sequence(1)
        .finalize()
        .unwrap();
    reads.store(0, Ordering::SeqCst);
    let mut output = vec![SnowflakeId::new(42)];
    assert!(matches!(
        sf.next_ids_into(3, &mut output),
        Err(Error::ClockDrift { .. })
    ));
    assert_eq!(output.len(), 3);
    assert_eq!(output[0].as_u64(), 42);
    assert_eq!(sf.decompose(output[1]).sequence, 0);
    assert_eq!(sf.decompose(output[2]).sequence, 1);
    reads.store(0, Ordering::SeqCst);
    assert!(matches!(sf.next_id(), Err(Error::ClockDrift { .. })));
    assert_eq!(output.len(), 3);
}

#[test]
fn empty_batch_does_not_read_clock_or_change_output() {
    let enabled = Arc::new(AtomicUsize::new(0));
    let read_enabled = enabled.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .clock_source(move || {
            assert_eq!(
                read_enabled.load(Ordering::SeqCst),
                0,
                "empty batch must not read time"
            );
            100
        })
        .finalize()
        .unwrap();
    enabled.store(1, Ordering::SeqCst);
    let mut ids = vec![SnowflakeId::new(42)];
    assert_eq!(sf.try_reserve_ids(0).unwrap().next(), None);
    sf.next_ids_into(0, &mut ids).unwrap();
    assert_eq!(ids, vec![SnowflakeId::new(42)]);
}

#[test]
fn clones_share_reservations_across_single_and_buffer_calls() {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(0))
        .data_center_id(&|| Ok(0))
        .start_time(0)
        .clock_source(|| 100)
        .finalize()
        .unwrap();
    let clone = sf.clone();
    let first = sf.next_id().unwrap();
    let mut batch = Vec::new();
    clone.next_ids_into(10, &mut batch).unwrap();
    let last = sf.next_id().unwrap();
    let sequences: Vec<_> = std::iter::once(first)
        .chain(batch)
        .chain(std::iter::once(last))
        .map(|id| sf.decompose(id).sequence)
        .collect();
    assert_eq!(sequences, (0..12).collect::<Vec<_>>());
}

#[test]
fn final_batch_includes_the_largest_signed_id_and_preserves_the_prefix() {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(31))
        .data_center_id(&|| Ok(31))
        .start_time(0)
        .clock_source(|| (1 << 41) - 1)
        .finalize()
        .unwrap();
    let mut ids = vec![SnowflakeId::new(42)];
    assert!(matches!(
        sf.next_ids_into(4_097, &mut ids),
        Err(Error::OverTimeLimit)
    ));
    assert_eq!(ids[0], 42u64);
    assert_eq!(ids.len(), 4_097);
    assert!(
        ids[1..]
            .windows(2)
            .all(|w| w[0].as_u64() + 1 == w[1].as_u64())
    );
    assert_eq!(ids[4_096].int64(), i64::MAX);
    assert!(matches!(sf.next_id(), Err(Error::OverTimeLimit)));
}

#[test]
fn a_competing_tick_requires_a_fresh_clock_read_before_retrying() {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicI64;

    // Run one competing reservation inside the clock callback, after the
    // outer state load but before its CAS. No scheduler timing is needed.
    let competitor = Arc::new(Mutex::new(None::<Snowflake>));
    let pending = competitor.clone();
    let now = Arc::new(AtomicI64::new(100));
    let clock = now.clone();
    let sf = Snowflake::builder()
        .start_time(0)
        .clock_source(move || {
            let sampled = clock.load(Ordering::Relaxed);
            let other = pending.lock().unwrap().take();
            if let Some(other) = other {
                clock.store(sampled + 1, Ordering::Relaxed);
                let id = other.next_id().unwrap();
                assert_eq!(other.decompose(id).time, (sampled + 1) as u64);
                clock.store(99, Ordering::Relaxed);
            }
            sampled
        })
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(2))
        .clock_drift_strategy(ClockDriftStrategy::Error)
        .finalize()
        .unwrap();
    sf.next_id().unwrap();
    *competitor.lock().unwrap() = Some(sf.clone());
    let mut ids = Vec::new();
    assert!(matches!(
        sf.next_ids_into(2, &mut ids),
        Err(Error::ClockDrift {
            last_time: 101,
            current_time: 99
        })
    ));
    assert!(ids.is_empty());
    now.store(101, Ordering::Relaxed);
    assert_eq!(sf.next_id().unwrap(), sf.compose(101, 2, 1, 1).unwrap());
    *competitor.lock().unwrap() = Some(sf.clone());
    assert!(matches!(
        sf.next_id(),
        Err(Error::ClockDrift {
            last_time: 102,
            current_time: 99
        })
    ));
    now.store(102, Ordering::Relaxed);
    assert_eq!(sf.next_ids(1).unwrap(), [sf.compose(102, 2, 1, 1).unwrap()]);
}

#[test]
fn reservations_are_eager_and_never_cross_a_tick() {
    use std::sync::atomic::AtomicI64;
    let now = Arc::new(AtomicI64::new(100));
    let clock = now.clone();
    let sf = Snowflake::builder()
        .start_time(0)
        .clock_source(move || clock.load(Ordering::Relaxed))
        .machine_id(&|| Ok(7))
        .data_center_id(&|| Ok(3))
        .bit_len_time(50)
        .bit_len_sequence(3)
        .max_clock_drift_ms(1)
        .finalize()
        .unwrap();
    {
        let mut reserved = sf.clone().try_reserve_ids(3).unwrap();
        assert_eq!(sf.decompose(sf.next_id().unwrap()).sequence, 3);
        assert_eq!(reserved.next(), Some(sf.compose(100, 3, 7, 0).unwrap()));
    }
    now.store(99, Ordering::Relaxed);
    assert_eq!(sf.try_reserve_ids(1).unwrap().next(), None);
    now.store(98, Ordering::Relaxed);
    assert!(matches!(
        sf.try_reserve_ids(1),
        Err(Error::ClockDriftExceeded { .. })
    ));
    now.store(100, Ordering::Relaxed);
    let rest = sf.try_reserve_ids(usize::MAX).unwrap();
    assert_eq!(sf.try_reserve_ids(1).unwrap().next(), None);
    now.store(101, Ordering::Relaxed);
    assert_eq!(sf.next_id().unwrap(), sf.compose(101, 3, 7, 0).unwrap());
    assert!(rest.eq((4..8).map(|seq| sf.compose(100, 3, 7, seq).unwrap())));
}

#[test]
fn reservation_reaches_the_signed_limit_without_allocating_a_batch() {
    let sf = Snowflake::builder()
        .start_time(0)
        .clock_source(|| (1 << 41) - 1)
        .machine_id(&|| Ok(31))
        .data_center_id(&|| Ok(31))
        .finalize()
        .unwrap();
    assert_eq!(
        sf.try_reserve_ids(usize::MAX)
            .unwrap()
            .last()
            .unwrap()
            .int64(),
        i64::MAX
    );
    assert!(matches!(sf.try_reserve_ids(1), Err(Error::OverTimeLimit)));
}
