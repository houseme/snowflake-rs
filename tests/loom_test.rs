#![allow(missing_docs)]
#![cfg(loom)]

use loom::sync::Arc;
use loom::sync::atomic::{AtomicUsize, Ordering};
use snowflake_me::{Error, Snowflake, SnowflakeId};

fn generator(clock: impl Fn() -> i64 + Send + Sync + 'static) -> Snowflake {
    Snowflake::builder()
        .start_time(0)
        .clock_source(clock)
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .bit_len_time(59)
        .bit_len_sequence(2)
        .bit_len_machine_id(1)
        .bit_len_data_center_id(1)
        .finalize()
        .unwrap()
}

fn assert_unique(mut ids: Vec<SnowflakeId>, expected: usize) {
    assert_eq!(ids.len(), expected);
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), expected, "overlapping sequence reservations");
}

#[test]
fn concurrent_single_ids_share_atomic_state() {
    loom::model(|| {
        let sf = generator(|| 1);
        let cloned = sf.clone();
        let first = loom::thread::spawn(move || cloned.next_id().unwrap());
        let second = loom::thread::spawn(move || sf.next_id().unwrap());
        assert_unique(vec![first.join().unwrap(), second.join().unwrap()], 2);
    });
}

#[test]
fn two_singles_racing_for_the_final_sequence_have_one_winner() {
    loom::model(|| {
        let sf = Snowflake::builder()
            .start_time(i64::MAX)
            .clock_source(|| i64::MAX)
            .machine_id(&|| Ok(1))
            .data_center_id(&|| Ok(2))
            .bit_len_time(52)
            .bit_len_sequence(1)
            .finalize()
            .unwrap();
        let first = sf.next_id().unwrap();
        let clone = sf.clone();
        let other = loom::thread::spawn(move || clone.next_id());
        let result = sf.next_id();
        let last = match (result, other.join().unwrap()) {
            (Ok(id), Err(Error::OverTimeLimit)) | (Err(Error::OverTimeLimit), Ok(id)) => id,
            outcomes => panic!("expected one final reservation, got {outcomes:?}"),
        };
        assert_eq!(last.as_u64(), first.as_u64() + 1);
        assert!(matches!(sf.next_id(), Err(Error::OverTimeLimit)));
    });
}

#[test]
fn concurrent_batches_reserve_disjoint_ranges() {
    loom::model(|| {
        let sf = generator(|| 1);
        let cloned = sf.clone();
        let first = loom::thread::spawn(move || cloned.next_ids(2).unwrap());
        let second = loom::thread::spawn(move || sf.next_ids(2).unwrap());
        let mut ids = first.join().unwrap();
        ids.extend(second.join().unwrap());
        assert_unique(ids, 4);
    });
}

#[test]
fn mixed_single_and_batch_fill_sequence_capacity() {
    loom::model(|| {
        let sf = generator(|| 1);
        let cloned = sf.clone();
        let first = loom::thread::spawn(move || cloned.next_id().unwrap());
        let second = loom::thread::spawn(move || sf.next_ids(3).unwrap());
        let mut ids = second.join().unwrap();
        ids.push(first.join().unwrap());
        assert_unique(ids, 4);
    });
}

#[test]
fn competing_batches_preserve_the_last_partial_range() {
    loom::model(|| {
        let sf = Snowflake::builder()
            .start_time(i64::MAX)
            .clock_source(|| i64::MAX)
            .machine_id(&|| Ok(0))
            .data_center_id(&|| Ok(0))
            .bit_len_time(51)
            .bit_len_sequence(2)
            .finalize()
            .unwrap();
        assert_eq!(sf.next_id().unwrap().as_u64(), 0);
        let reserve = |generator: Snowflake| {
            let mut ids = Vec::new();
            match generator.next_ids_into(2, &mut ids) {
                Ok(()) => assert_eq!(ids.len(), 2),
                Err(Error::OverTimeLimit) => assert_eq!(ids.len(), 1),
                Err(e) => panic!("unexpected reservation error: {e}"),
            }
            ids
        };
        let cloned = sf.clone();
        let first = loom::thread::spawn(move || reserve(cloned));
        let mut ids = reserve(sf);
        ids.extend(first.join().unwrap());
        ids.sort_unstable();
        assert_eq!(ids, [1u64, 2, 3]);
    });
}

#[test]
fn batches_cross_clock_boundaries_without_reusing_sequences() {
    loom::model(|| {
        // Advancing by reads keeps every schedule finite without a wall clock.
        // Instrument the clock too, so stale reads and competing reservations
        // are interleaved by Loom together with the generator's actual state.
        let reads = Arc::new(AtomicUsize::new(0));
        let sf = generator(move || 1 + (reads.fetch_add(1, Ordering::Relaxed) / 4) as i64);
        let cloned = sf.clone();
        let first = loom::thread::spawn(move || cloned.next_ids(3).unwrap());
        let second = loom::thread::spawn(move || sf.next_ids(3).unwrap());
        let mut ids = first.join().unwrap();
        assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
        let second_ids = second.join().unwrap();
        assert!(second_ids.windows(2).all(|pair| pair[0] < pair[1]));
        ids.extend(second_ids);
        assert_unique(ids, 6);
    });
}

#[test]
fn concurrent_polls_race_for_the_last_sequence() {
    loom::model(|| {
        let sf = generator(|| 1);
        let mut ids = sf.next_ids(3).unwrap();
        let other = sf.clone();
        let poll = loom::thread::spawn(move || other.try_next_id().unwrap());
        ids.extend(sf.try_next_id().unwrap());
        ids.extend(poll.join().unwrap());
        assert_unique(ids, 4);
        assert_eq!(sf.try_next_id().unwrap(), None);
    });
}

#[test]
fn polling_batches_split_a_tick_without_overlap() {
    loom::model(|| {
        let sf = generator(|| 1);
        let other = sf.clone();
        let worker = loom::thread::spawn(move || other.try_reserve_ids(3).unwrap());
        let local = sf.try_reserve_ids(3).unwrap();
        let mut ids: Vec<_> = local.chain(worker.join().unwrap()).collect();
        ids.sort_unstable();
        assert!(
            ids.into_iter()
                .eq((0..4).map(|seq| sf.compose(1, 1, 1, seq).unwrap()))
        );
        assert_eq!(sf.try_next_id().unwrap(), None);
    });
}
