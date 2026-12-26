#![allow(missing_docs)]

use proptest::prelude::*;
use snowflake_me::{ClockDriftStrategy, DecomposedSnowflake, Error, Snowflake};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

proptest! {
    #[test]
    fn mixed_batches_match_the_wire_layout(
        dc_bits in 0u8..=16,
        machine_bits in 0u8..=16,
        split in 0u8..=63,
        raw in any::<u64>(),
        dc in any::<u16>(),
        machine in any::<u16>(),
        requested in 1usize..=128,
    ) {
        let available = 63 - dc_bits - machine_bits;
        let seq_bits = split % (available + 1);
        let time_bits = available - seq_bits;
        let dc = dc & ((1u64 << dc_bits) - 1) as u16;
        let machine = machine & ((1u64 << machine_bits) - 1) as u16;
        let time = raw & ((1u64 << time_bits) - 1);
        let sf = Snowflake::builder()
            .start_time(0)
            .clock_source(move || time as i64)
            .data_center_id(&|| Ok(dc))
            .machine_id(&|| Ok(machine))
            .bit_len_time(time_bits)
            .bit_len_sequence(seq_bits)
            .bit_len_data_center_id(dc_bits)
            .bit_len_machine_id(machine_bits)
            .finalize()
            .unwrap();
        // Arbitrary wire values exercise every field, including the highest bit
        // in each mask. Use the low 63 bits since the sign bit is reserved.
        let wire = raw & (i64::MAX as u64);
        let parts = sf.decompose(wire.into());
        let direct = DecomposedSnowflake::decompose(wire, time_bits, seq_bits, dc_bits, machine_bits);
        prop_assert_eq!(
            (parts.time, parts.data_center_id, parts.machine_id, parts.sequence),
            (direct.time, direct.data_center_id, direct.machine_id, direct.sequence)
        );
        prop_assert_eq!(
            sf.compose(parts.time, parts.data_center_id, parts.machine_id, parts.sequence).unwrap(),
            wire
        );
        prop_assert!(sf.compose(1 << time_bits, 0, 0, 0).is_err());
        prop_assert!(sf.compose(0, 1 << dc_bits, 0, 0).is_err());
        prop_assert!(sf.compose(0, 0, 1 << machine_bits, 0).is_err());
        prop_assert!(sf.compose(0, 0, 0, 1 << seq_bits).is_err());

        // Stay within one tick, even if the sequence has zero bits.
        let count = (requested as u64).min(1u64 << seq_bits) as usize;
        let mut ids = vec![sf.next_id().unwrap()];
        let middle = (count - 1) / 2;
        ids.extend(sf.clone().next_ids(middle).unwrap());
        sf.next_ids_into(count - middle - 1, &mut ids).unwrap();
        prop_assert_eq!(ids.len(), count);
        let prefix = (time << (dc_bits + machine_bits + seq_bits))
            | (u64::from(dc) << (machine_bits + seq_bits))
            | (u64::from(machine) << seq_bits);
        let bounds = sf.id_range_at(time as i64).unwrap();
        prop_assert_eq!(sf.decompose(*bounds.start()).time, time);
        prop_assert_eq!(sf.decompose(*bounds.end()).time, time);
        for (seq, id) in ids.into_iter().enumerate() {
            prop_assert!(bounds.contains(&id));
            prop_assert_eq!(id.as_u64(), prefix | seq as u64);
            let parts = sf.decompose(id);
            prop_assert_eq!(
                (parts.time, parts.data_center_id, parts.machine_id, parts.sequence),
                (time, u64::from(dc), u64::from(machine), seq as u64)
            );
        }
    }

    #[test]
    fn polling_matches_a_clock_and_sequence_model(
        seq_bits in 0u8..=5,
        ticks in prop::collection::vec(-2i64..=15, 1..100),
    ) {
        for strategy in [ClockDriftStrategy::Wait, ClockDriftStrategy::LastTimestamp, ClockDriftStrategy::Error] {
            let now = Arc::new(AtomicI64::new(0));
            let clock = now.clone();
            let sf = Snowflake::builder()
                .start_time(0)
                .clock_source(move || clock.load(Ordering::Relaxed))
                .machine_id(&|| Ok(7))
                .data_center_id(&|| Ok(3))
                .bit_len_time(53 - seq_bits)
                .bit_len_sequence(seq_bits)
                .clock_drift_strategy(strategy)
                .finalize().unwrap();
            let mut last = None;
            let mut sequence = 0;
            for &tick in &ticks {
                now.store(tick, Ordering::Relaxed);
                let result = sf.try_next_id();
                if tick < last.unwrap_or(0) {
                    match strategy {
                        ClockDriftStrategy::Wait => {
                            prop_assert_eq!(result.unwrap(), None);
                            continue;
                        }
                        _ if tick < 0 && (last.is_none() || strategy == ClockDriftStrategy::Error) => {
                            prop_assert!(matches!(result, Err(Error::BeforeEpoch { .. })), "before epoch");
                            continue;
                        }
                        ClockDriftStrategy::Error => {
                            prop_assert!(matches!(result, Err(Error::ClockDrift { .. })), "rollback");
                            continue;
                        }
                        ClockDriftStrategy::LastTimestamp => {}
                    }
                } else if Some(tick) != last {
                    last = Some(tick);
                    sequence = 0;
                }
                let expected = if sequence == 1 << seq_bits {
                    None
                } else {
                    let id = sf.compose(last.unwrap() as u64, 3, 7, sequence).unwrap();
                    sequence += 1;
                    Some(id)
                };
                prop_assert_eq!(result.unwrap(), expected);
            }
        }
    }

    #[test]
    fn decompose_roundtrip(id in 0u64..(1u64 << 63)) {
        let decomposed = DecomposedSnowflake::decompose(id, 41, 12, 5, 5);
        let reconstructed = (decomposed.time << 22)
            | (decomposed.data_center_id << 17)
            | (decomposed.machine_id << 12)
            | decomposed.sequence;
        prop_assert_eq!(id, reconstructed);
    }
}

#[cfg(feature = "std")]
mod std_tests {
    use super::*;
    use snowflake_me::SnowflakeId;
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};
    use std::thread;

    proptest! {
        #[test]
        fn id_is_monotonic_single_thread(ids in 1..10000usize) {
            let sf = Snowflake::builder()
                .machine_id(&|| Ok(1))
                .data_center_id(&|| Ok(1))
                .finalize()
                .unwrap();
            let mut last = SnowflakeId::new(0);
            for _ in 0..ids {
                let id = sf.next_id().unwrap();
                prop_assert!(id > last);
                last = id;
            }
        }

        #[test]
        fn id_uniqueness_under_contention(
            num_threads in 2..8usize,
            ids_per_thread in 50..500usize,
        ) {
            let sf = Arc::new(
                Snowflake::builder()
                    .machine_id(&|| Ok(1))
                    .data_center_id(&|| Ok(1))
                    .finalize()
                    .unwrap(),
            );
            let ids = Arc::new(Mutex::new(HashSet::new()));
            let mut handles = vec![];

            for _ in 0..num_threads {
                let sf = Arc::clone(&sf);
                let ids = Arc::clone(&ids);
                handles.push(thread::spawn(move || {
                    let mut local = Vec::with_capacity(ids_per_thread);
                    for _ in 0..ids_per_thread {
                        local.push(sf.next_id().unwrap());
                    }
                    let mut lock = ids.lock().unwrap();
                    for id in local {
                        assert!(lock.insert(id), "duplicate id: {id}");
                    }
                }));
            }

            for h in handles {
                h.join().unwrap();
            }
            let final_count = ids.lock().unwrap().len();
            prop_assert_eq!(final_count, num_threads * ids_per_thread);
        }

        #[test]
        fn next_ids_uniqueness_under_contention(
            num_threads in 2..8usize,
            batch_size in 50..500usize,
        ) {
            let sf = Arc::new(
                Snowflake::builder()
                    .machine_id(&|| Ok(1))
                    .data_center_id(&|| Ok(1))
                    .finalize()
                    .unwrap(),
            );
            let ids = Arc::new(Mutex::new(HashSet::new()));
            let mut handles = vec![];

            for _ in 0..num_threads {
                let sf = Arc::clone(&sf);
                let ids = Arc::clone(&ids);
                handles.push(thread::spawn(move || {
                    let batch = sf.next_ids(batch_size).unwrap();
                    let mut lock = ids.lock().unwrap();
                    for id in batch {
                        assert!(lock.insert(id), "duplicate id: {id}");
                    }
                }));
            }

            for h in handles {
                h.join().unwrap();
            }
            let final_count = ids.lock().unwrap().len();
            prop_assert_eq!(final_count, num_threads * batch_size);
        }
    }
}
