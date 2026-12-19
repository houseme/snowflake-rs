// Copyright 2022 houseme
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// http://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or http://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

use alloc::string::ToString;
#[cfg(feature = "std")]
use alloc::{boxed::Box, vec::Vec};
use std::format;
#[cfg(feature = "std")]
use std::{println, vec};

#[cfg(feature = "std")]
use crate::ClockDriftStrategy;
use crate::snowflake::Snowflake;
use crate::{SnowflakeId, error::*};
use std::sync::{Arc, atomic::Ordering};
#[cfg(feature = "std")]
use std::thread;
#[cfg(feature = "std")]
use std::{collections::HashSet, sync::Mutex};
#[cfg(feature = "std")]
use thiserror::Error;

#[cfg(feature = "std")]
#[test]
fn test_next_id() -> Result<(), BoxDynError> {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()?;
    assert!(sf.next_id().is_ok());
    Ok(())
}

#[test]
fn clock_ticks_reset_sequence_and_preserve_node_bits() -> Result<(), BoxDynError> {
    use std::sync::atomic::AtomicI64;

    let now = Arc::new(AtomicI64::new(1_000));
    let clock = now.clone();
    let sf = Snowflake::builder()
        .start_time(1_000)
        .clock_source(move || clock.load(Ordering::Relaxed))
        .machine_id(&|| Ok(15))
        .data_center_id(&|| Ok(5))
        .finalize()?;

    let mut last_id = SnowflakeId::new(0);
    for elapsed in 0..1_000 {
        now.store(1_000 + elapsed, Ordering::Relaxed);
        for sequence in 0..3 {
            let id = sf.next_id()?;
            assert!(id > last_id);
            last_id = id;
            let parts = sf.decompose(id);
            assert_eq!(parts.time, elapsed as u64);
            assert_eq!(parts.absolute_millis(1_000), 1_000 + elapsed);
            assert_eq!(parts.sequence, sequence);
            assert_eq!((parts.machine_id, parts.data_center_id), (15, 5));
        }
    }
    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_threads_uniqueness() -> Result<(), BoxDynError> {
    let sf = Arc::new(
        Snowflake::builder()
            .machine_id(&|| Ok(1))
            .data_center_id(&|| Ok(2))
            .finalize()?,
    );
    let ids = Arc::new(Mutex::new(HashSet::new()));
    let mut children = Vec::new();
    let num_threads = 10;
    let ids_per_thread = 10_000;

    for _ in 0..num_threads {
        let thread_sf = Arc::clone(&sf);
        let thread_ids = Arc::clone(&ids);
        children.push(thread::spawn(move || {
            let mut local_ids = Vec::with_capacity(ids_per_thread);
            for _ in 0..ids_per_thread {
                local_ids.push(thread_sf.next_id().unwrap());
            }
            let mut ids_lock = thread_ids.lock().unwrap();
            for id in local_ids {
                assert!(ids_lock.insert(id), "Duplicate ID detected: {id}");
            }
        }));
    }

    for child in children {
        child.join().expect("Child thread panicked");
    }

    let final_count = ids.lock().unwrap().len();
    assert_eq!(final_count, num_threads * ids_per_thread);
    println!(
        "Successfully verified {} unique IDs across {} threads.",
        final_count, num_threads
    );

    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_generate_10_ids() -> Result<(), BoxDynError> {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(30))
        .data_center_id(&|| Ok(1))
        .finalize()?;
    let mut ids = HashSet::new();
    for _ in 0..10 {
        let id = sf.next_id()?;
        assert!(ids.insert(id), "duplicated id: {id}");
    }
    Ok(())
}

#[cfg(feature = "std")]
#[derive(Error, Debug)]
pub enum TestError {
    #[error("some error")]
    SomeError,
}

#[cfg(feature = "std")]
#[test]
fn test_builder_errors() {
    assert!(matches!(
        Snowflake::builder()
            .start_time(1_001)
            .clock_source(|| 1_000)
            .finalize(),
        Err(Error::StartTimeAheadOfCurrentTime(_))
    ));

    assert!(matches!(
        Snowflake::builder()
            .machine_id(&|| Err(Box::new(TestError::SomeError)))
            .finalize(),
        Err(Error::MachineIdFailed(_))
    ));

    assert!(matches!(
        Snowflake::builder()
            .machine_id(&|| Ok(1))
            .check_machine_id(&|_| false)
            .finalize(),
        Err(Error::CheckMachineIdFailed)
    ));
}

#[test]
fn generator_and_error_are_send_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Error>();
    assert_send_sync::<Snowflake>();
}

#[cfg(feature = "std")]
#[test]
fn test_over_time_limit() -> Result<(), BoxDynError> {
    let bit_len_time = 30;
    let sf = Snowflake::builder()
        .bit_len_time(bit_len_time)
        .bit_len_sequence(10)
        .bit_len_data_center_id(10)
        .bit_len_machine_id(13)
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()?;

    // Manually set the state to be over the time limit
    let time_max = 1u64 << bit_len_time;
    let time_shift = sf.0.bit_len_sequence;
    let state_over_limit = time_max << time_shift;
    sf.0.state.store(state_over_limit, Ordering::Relaxed);

    assert!(matches!(sf.next_id(), Err(Error::OverTimeLimit)));
    Ok(())
}

// --- SnowflakeId trait tests ---

#[test]
fn test_snowflake_id_display() {
    let id = SnowflakeId::new(12345);
    assert_eq!(id.to_string(), "12345");
}

#[test]
fn test_snowflake_id_from_u64() {
    let id: SnowflakeId = 12345u64.into();
    assert_eq!(id.as_u64(), 12345);
    let raw: u64 = id.into();
    assert_eq!(raw, 12345);
}

#[test]
fn test_snowflake_id_from_str() {
    let id: SnowflakeId = "12345".parse().unwrap();
    assert_eq!(id.as_u64(), 12345);

    let err = "not_a_number".parse::<SnowflakeId>();
    assert!(err.is_err());
}

#[test]
fn test_snowflake_id_ord() {
    let id1 = SnowflakeId::new(100);
    let id2 = SnowflakeId::new(200);
    assert!(id1 < id2);
    assert!(id2 > id1);
    assert_eq!(id1, SnowflakeId::new(100));
}

#[test]
fn test_snowflake_id_deref() {
    let id = SnowflakeId::new(42);
    assert_eq!(*id, 42u64);
    // Can use u64 methods via Deref
    assert_eq!(id.leading_zeros(), 58);
}

#[test]
fn test_snowflake_id_encodings() {
    let id = SnowflakeId::new(255);
    assert_eq!(id.hex(), "ff");
    assert_eq!(id.base2(), "11111111");
    assert_eq!(id.string(), "255");
    assert_eq!(id.int64(), 255);
    assert_eq!(id.int_bytes(), [0, 0, 0, 0, 0, 0, 0, 255]);
}

#[test]
fn test_snowflake_id_partial_eq_u64() {
    let id = SnowflakeId::new(100);
    assert_eq!(id, 100u64);
    assert_ne!(id, 200u64);
    assert_eq!(id.as_ref(), &100u64);
    assert!(id < 200u64);
}

#[test]
fn test_snowflake_id_from_str_hex() {
    let id1: SnowflakeId = "12345".parse().unwrap();
    let id2: SnowflakeId = "0x3039".parse().unwrap();
    assert_eq!(id1, id2);
    assert_eq!(id1.as_u64(), 12345);

    let id3: SnowflakeId = "0X3039".parse().unwrap();
    assert_eq!(id1, id3);
}

#[test]
fn test_snowflake_id_try_from_string() {
    let id = SnowflakeId::try_from("12345".to_string()).unwrap();
    assert_eq!(id.as_u64(), 12345);
}

#[test]
fn test_snowflake_id_try_from_str() {
    let id = SnowflakeId::try_from("0x3039").unwrap();
    assert_eq!(id.as_u64(), 12345);
}

#[test]
fn test_snowflake_id_try_from_i64() {
    let id = SnowflakeId::try_from(12345i64).unwrap();
    assert_eq!(id.as_u64(), 12345);

    assert!(SnowflakeId::try_from(-1i64).is_err());
}

// --- Serde tests ---

#[cfg(feature = "serde")]
#[test]
fn test_serde_snowflake_id_roundtrip() {
    let id = SnowflakeId::new(1_234_567_890_123_456_789);
    let json = serde_json::to_string(&id).unwrap();
    assert_eq!(json, "1234567890123456789");
    let back: SnowflakeId = serde_json::from_str(&json).unwrap();
    assert_eq!(id, back);
}

#[cfg(feature = "serde")]
#[test]
fn test_serde_snowflake_id_string_roundtrip() {
    use crate::SnowflakeIdString;
    let id = SnowflakeIdString(SnowflakeId::new(1_234_567_890_123_456_789));
    let json = serde_json::to_string(&id).unwrap();
    assert_eq!(json, "\"1234567890123456789\"");
    let back: SnowflakeIdString = serde_json::from_str(&json).unwrap();
    assert_eq!(id, back);
}

#[cfg(feature = "serde")]
#[test]
fn test_serde_decomposed_snowflake() {
    let sf = Snowflake::builder()
        .start_time(0)
        .clock_source(|| 1)
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()
        .unwrap();
    let id = sf.next_id().unwrap();
    let decomposed = sf.decompose(id);
    let json = serde_json::to_string(&decomposed).unwrap();
    assert!(json.contains("\"id\""));
    assert!(json.contains("\"time\""));
    assert!(json.contains("\"sequence\""));
    assert!(json.contains("\"data_center_id\""));
    assert!(json.contains("\"machine_id\""));
}

// --- Clock drift tests ---

#[cfg(feature = "std")]
#[test]
fn test_clock_drift_error_strategy() -> Result<(), BoxDynError> {
    let sf = Snowflake::builder()
        .clock_drift_strategy(ClockDriftStrategy::Error)
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()?;

    // Generate one ID to establish a baseline time
    let _id = sf.next_id()?;

    // Read current elapsed time and set state to a time far ahead of it
    let time_shift = sf.0.bit_len_sequence;
    let current_elapsed = crate::time::current_millis() - sf.0.start_time;
    let future_time = (current_elapsed as u64) + 100_000; // 100 seconds in the future
    sf.0.state
        .store(future_time << time_shift, Ordering::Relaxed);

    // Now next_id should detect clock drift and return Error::ClockDrift
    let result = sf.next_id();
    assert!(matches!(result, Err(Error::ClockDrift { .. })));

    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_clock_drift_last_timestamp_strategy() -> Result<(), BoxDynError> {
    let sf = Snowflake::builder()
        .clock_drift_strategy(ClockDriftStrategy::LastTimestamp)
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()?;

    // Generate one ID to establish a baseline
    let _id = sf.next_id()?;

    // Read current elapsed time and set state to a time far ahead of it
    let time_shift = sf.0.bit_len_sequence;
    let current_elapsed = crate::time::current_millis() - sf.0.start_time;
    let future_time = (current_elapsed as u64) + 100_000;
    sf.0.state
        .store(future_time << time_shift, Ordering::Relaxed);

    // With LastTimestamp strategy, should still generate IDs using the old timestamp
    let id1 = sf.next_id()?;
    let id2 = sf.next_id()?;
    assert!(id2 > id1, "IDs should be monotonically increasing");

    // Decompose and verify the time matches the "last known" timestamp
    let parts = sf.decompose(id1);
    assert_eq!(parts.time, future_time);

    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_clock_drift_exceeded() -> Result<(), BoxDynError> {
    let sf = Snowflake::builder()
        .clock_drift_strategy(ClockDriftStrategy::Wait)
        .max_clock_drift_ms(50)
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()?;

    // Generate one ID to establish a baseline
    let _id = sf.next_id()?;

    // Read current elapsed time and set state to a time far ahead (drift > 50ms)
    let time_shift = sf.0.bit_len_sequence;
    let current_elapsed = crate::time::current_millis() - sf.0.start_time;
    let future_time = (current_elapsed as u64) + 100_000; // 100 seconds >> 50ms
    sf.0.state
        .store(future_time << time_shift, Ordering::Relaxed);

    // Should return ClockDriftExceeded since drift (100s) >> max (50ms)
    let result = sf.next_id();
    assert!(matches!(
        result,
        Err(Error::ClockDriftExceeded {
            drift_ms: _,
            max_ms: 50
        })
    ));

    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_clock_drift_wait_strategy_normal() -> Result<(), BoxDynError> {
    // Default Wait strategy should work normally when there's no clock drift
    let sf = Snowflake::builder()
        .clock_drift_strategy(ClockDriftStrategy::Wait)
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()?;

    let mut last_id = SnowflakeId::new(0);
    for _ in 0..100 {
        let id = sf.next_id()?;
        assert!(id > last_id, "IDs should be monotonically increasing");
        last_id = id;
    }

    Ok(())
}

// --- Combined feature test ---

#[cfg(feature = "std")]
#[test]
fn test_full_features() {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()
        .unwrap();

    let id = sf.next_id().unwrap();
    assert!(id.as_u64() > 0);

    let decomposed = sf.decompose(id);
    assert_eq!(decomposed.machine_id, 1);
    assert_eq!(decomposed.data_center_id, 1);

    // Verify serde roundtrip when serde feature is enabled
    #[cfg(feature = "serde")]
    {
        let json = serde_json::to_string(&id).unwrap();
        let back: SnowflakeId = serde_json::from_str(&json).unwrap();
        assert_eq!(id, back);
    }
}

// --- Performance optimization tests ---

#[cfg(feature = "std")]
#[test]
fn test_next_ids_uniqueness() -> Result<(), BoxDynError> {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()?;

    let ids = sf.next_ids(10_000)?;
    assert_eq!(ids.len(), 10_000);

    let set: HashSet<_> = ids.iter().collect();
    assert_eq!(set.len(), 10_000, "duplicate IDs found in batch");

    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_next_ids_empty() -> Result<(), BoxDynError> {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()?;

    let ids = sf.next_ids(0)?;
    assert!(ids.is_empty());

    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_next_ids_concurrent() -> Result<(), BoxDynError> {
    let sf = Arc::new(
        Snowflake::builder()
            .machine_id(&|| Ok(1))
            .data_center_id(&|| Ok(1))
            .finalize()?,
    );
    let ids = Arc::new(Mutex::new(HashSet::new()));
    let mut handles = vec![];

    for _ in 0..10 {
        let sf_clone = Arc::clone(&sf);
        let ids_clone = Arc::clone(&ids);
        handles.push(thread::spawn(move || {
            let batch = sf_clone.next_ids(1000).unwrap();
            let mut lock = ids_clone.lock().unwrap();
            for id in batch {
                assert!(lock.insert(id), "duplicate ID detected: {id}");
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }

    let final_count = ids.lock().unwrap().len();
    assert_eq!(final_count, 10_000);

    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_next_ids_monotonic() -> Result<(), BoxDynError> {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(7))
        .data_center_id(&|| Ok(3))
        .finalize()?;

    let ids = sf.next_ids(1000)?;
    assert_eq!(ids.len(), 1000);
    // Batched IDs are returned in strictly increasing order, both within a
    // millisecond (sequence advances) and across the millisecond boundary.
    for w in ids.windows(2) {
        assert!(w[1] > w[0], "batch IDs must be strictly increasing");
    }
    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_next_ids_spans_millis() -> Result<(), BoxDynError> {
    // Default bit_len_sequence = 12 -> sequence range is 0..=4095 per millisecond.
    // Requesting 10_000 IDs forces the batch across multiple millisecond
    // boundaries, exercising the multi-segment allocation path.
    let expected_machine = 11u64;
    let expected_dc = 13u64;
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(expected_machine as u16))
        .data_center_id(&|| Ok(expected_dc as u16))
        .finalize()?;

    let count = 10_000;
    let ids = sf.next_ids(count)?;
    assert_eq!(ids.len(), count);

    // All unique, even across the millisecond boundary.
    let set: HashSet<_> = ids.iter().collect();
    assert_eq!(
        set.len(),
        count,
        "duplicate IDs across millisecond boundary"
    );

    // Strictly increasing across segments.
    for w in ids.windows(2) {
        assert!(w[1] > w[0], "IDs not monotonic across boundary");
    }

    // Every ID decomposes back to the configured machine / data center id,
    // proving the batched assembly uses the same layout as `next_id`.
    for id in &ids {
        let parts = sf.decompose(*id);
        assert_eq!(parts.machine_id, expected_machine);
        assert_eq!(parts.data_center_id, expected_dc);
    }

    Ok(())
}

#[test]
fn test_cache_line_alignment() {
    use crate::snowflake::SharedSnowflake;
    use std::mem::align_of;
    assert!(
        align_of::<SharedSnowflake>() >= 64,
        "SharedSnowflake alignment {} is less than 64",
        align_of::<SharedSnowflake>()
    );
}

#[cfg(not(feature = "std"))]
#[test]
fn global_clock_advances_independently_of_injected_clocks() {
    let builder = || {
        Snowflake::builder()
            .start_time(0)
            .machine_id(&|| Ok(0))
            .data_center_id(&|| Ok(0))
    };
    let global = builder().finalize().unwrap();
    let local = builder().clock_source(|| 42).finalize().unwrap();
    for time in [100, 101] {
        crate::set_time_source(time);
        assert_eq!(
            global.decompose(global.next_id().unwrap()).time,
            time as u64
        );
        assert_eq!(local.decompose(local.next_id().unwrap()).time, 42);
    }
}

#[test]
fn test_snowflake_id_core_traits() {
    // Verify core trait implementations that must work without std
    let id = SnowflakeId::new(12345);
    assert_eq!(id.as_u64(), 12345);
    assert_eq!(format!("{id}"), "12345");
    assert_eq!(id.int64(), 12345i64);

    let id2 = SnowflakeId::new(12345);
    assert_eq!(id, id2);
    assert_eq!(id, 12345u64);

    let id3 = SnowflakeId::new(99999);
    assert!(id < id3);
}

// --- Encoding decode roundtrip + API enhancement tests (v2.1.3) ---

#[test]
fn test_snowflake_id_encoding_roundtrip() {
    // base32 / base58 / base64 encode -> decode must be the identity.
    for raw in [0_u64, 1, 255, 4095, 1_000_000, u64::MAX / 2, u64::MAX] {
        let id = SnowflakeId::new(raw);
        assert_eq!(
            SnowflakeId::from_base64(&id.base64()).unwrap(),
            id,
            "base64 roundtrip for {raw}"
        );
        assert_eq!(
            SnowflakeId::from_base58(&id.base58()).unwrap(),
            id,
            "base58 roundtrip for {raw}"
        );
        assert_eq!(
            SnowflakeId::from_base32(&id.base32()).unwrap(),
            id,
            "base32 roundtrip for {raw}"
        );
    }
}

#[test]
fn test_snowflake_id_decode_invalid() {
    // Characters outside each alphabet are rejected.
    assert!(SnowflakeId::from_base32("!!invalid!!").is_err());
    // 0, O, I, l are deliberately excluded from the base58 alphabet.
    assert!(SnowflakeId::from_base58("0OIl").is_err());
    assert!(SnowflakeId::from_base64("not-base64@@@").is_err());
    // base64 that does not decode to exactly 8 bytes is rejected.
    assert!(SnowflakeId::from_base64("AAAA").is_err());
}

#[cfg(feature = "std")]
#[test]
fn test_compose_decompose_roundtrip() -> Result<(), BoxDynError> {
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(7))
        .data_center_id(&|| Ok(3))
        .finalize()?;

    let (time, dc, machine, seq) = (123_u64, 3, 7, 999);
    let id = sf.compose(time, dc, machine, seq)?;
    let parts = sf.decompose(id);
    assert_eq!(parts.time, time);
    assert_eq!(parts.data_center_id, dc);
    assert_eq!(parts.machine_id, machine);
    assert_eq!(parts.sequence, seq);

    // Components outside their bit width are rejected.
    assert!(sf.compose(1_u64 << 41, 0, 0, 0).is_err()); // time overflow (default 41 bits)
    assert!(sf.compose(0, 1 << 5, 0, 0).is_err()); // data center overflow (default 5 bits)
    assert!(sf.compose(0, 0, 0, 1 << 12).is_err()); // sequence overflow (default 12 bits)
    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_snowflake_default() -> Result<(), BoxDynError> {
    // Default uses zero machine / data center IDs (no IP fallback dependency).
    let sf = Snowflake::default();
    let id = sf.next_id()?;
    assert!(id.as_u64() > 0);
    let parts = sf.decompose(id);
    assert_eq!(parts.machine_id, 0);
    assert_eq!(parts.data_center_id, 0);
    Ok(())
}

#[cfg(feature = "std")]
#[test]
fn test_absolute_millis() -> Result<(), BoxDynError> {
    let start = crate::time::current_millis();
    let sf = Snowflake::builder()
        .start_time(start)
        .machine_id(&|| Ok(1))
        .data_center_id(&|| Ok(1))
        .finalize()?;
    let id = sf.next_id()?;
    let parts = sf.decompose(id);
    let abs = parts.absolute_millis(start);
    // absolute_millis == start + elapsed, so it must fall within [start, now].
    let now = crate::time::current_millis();
    assert!(
        abs >= start && abs <= now + 100,
        "absolute_millis={abs}, start={start}, now={now}"
    );
    assert_eq!(abs, start + parts.time as i64);
    Ok(())
}
