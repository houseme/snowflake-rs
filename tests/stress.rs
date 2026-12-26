//! Shared-generator stress and per-call latency. See docs/BENCHMARKS.md.
#![cfg(all(feature = "std", not(loom)))]

use snowflake_me::Snowflake;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

fn report(name: &str, samples: &mut [u64]) {
    samples.sort_unstable();
    let percentile = |p: u64| samples[(samples.len() as u64 * p).div_ceil(1000) as usize - 1];
    println!(
        "{name} calls={} latency_ns p50={} p95={} p99={} p99.9={} max={}",
        samples.len(),
        percentile(500),
        percentile(950),
        percentile(990),
        percentile(999),
        samples.last().unwrap(),
    );
}

fn exercise(workers: usize, rounds: usize, batch: usize, high_capacity: bool) {
    assert!((1..=128).contains(&workers) && rounds > 0);
    // Bound retained IDs and timing samples even for erroneous environment input.
    let total = batch
        .checked_add(1)
        .and_then(|n| n.checked_mul(rounds))
        .and_then(|n| n.checked_mul(workers))
        .filter(|&n| n <= 8_000_000)
        .expect("use at most 8,000,000 IDs per run");
    let builder = Snowflake::builder()
        .machine_id(&|| Ok(7))
        .data_center_id(&|| Ok(3))
        .wait_timeout(Duration::from_secs(5));
    let builder = if high_capacity {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap();
        builder
            .start_time(now.as_millis() as i64 - 1_000)
            .bit_len_time(31)
            .bit_len_sequence(22)
    } else {
        builder
    };
    let sf = builder.finalize().unwrap();
    let ready = Barrier::new(workers);
    let runs = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let generator = sf.clone();
            let ready = &ready;
            handles.push(scope.spawn(move || {
                let mut ids = Vec::with_capacity(total / workers);
                let mut singles = Vec::with_capacity(rounds);
                let mut batches = Vec::with_capacity(if batch == 0 { 0 } else { rounds });
                ready.wait();
                let start = Instant::now();
                for _ in 0..rounds {
                    let call = Instant::now();
                    let id = generator.next_id().unwrap();
                    singles.push(call.elapsed().as_nanos() as u64);
                    ids.push(id);
                    if batch != 0 {
                        let call = Instant::now();
                        generator.next_ids_into(batch, &mut ids).unwrap();
                        batches.push(call.elapsed().as_nanos() as u64);
                    }
                }
                (start, Instant::now(), ids, singles, batches)
            }));
        }
        handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });

    // Exclude spawn/join, sorting and validation from the timed interval.
    let first = runs.iter().map(|run| run.0).min().unwrap();
    let last = runs.iter().map(|run| run.1).max().unwrap();
    let elapsed = last.duration_since(first);
    let mut ids = Vec::with_capacity(total);
    let mut singles = Vec::with_capacity(workers * rounds);
    let mut batches = Vec::new();
    for (_, _, local, single_times, batch_times) in runs {
        assert_eq!(local.len(), total / workers);
        assert!(local.windows(2).all(|w| w[0] < w[1]), "worker order");
        ids.extend(local);
        singles.extend(single_times);
        batches.extend(batch_times);
    }
    assert_eq!(ids.len(), total);
    ids.sort_unstable();
    assert!(ids.windows(2).all(|w| w[0] != w[1]), "duplicate ID");
    for id in ids {
        let parts = sf.decompose(id);
        assert_eq!((parts.machine_id, parts.data_center_id), (7, 3));
        assert!(id.int64() >= 0);
    }
    println!(
        "workers={workers} rounds={rounds} batch={batch} high_capacity={high_capacity} verified={total} elapsed={elapsed:?} ids/s={:.0}",
        total as f64 / elapsed.as_secs_f64()
    );
    report("next_id", &mut singles);
    if batch != 0 {
        report("next_ids_into", &mut batches);
    }
}

#[test]
fn mixed_concurrent_reservations() {
    exercise(4, 128, 63, false);
    exercise(4, 128, 63, true);
}

fn exercise_polls(ticks: usize) {
    const PER_TICK: usize = 1 << 16;
    let tick = Arc::new(AtomicI64::new(1));
    let clock = tick.clone();
    let sf = Snowflake::builder()
        .machine_id(&|| Ok(7))
        .data_center_id(&|| Ok(3))
        .start_time(0)
        .clock_source(move || clock.load(Ordering::Relaxed))
        .wait_timeout(Duration::ZERO)
        .bit_len_sequence(16)
        .bit_len_time(37)
        .finalize()
        .unwrap();
    let ready = Barrier::new(8);
    let mut ids = thread::scope(|scope| {
        let workers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    let mut local = Vec::new();
                    ready.wait();
                    loop {
                        let observed = tick.load(Ordering::Relaxed);
                        if let Some(id) = sf.try_next_id().unwrap() {
                            local.push(id);
                            local.extend(sf.try_reserve_ids(30).unwrap());
                            assert!(local.len() <= ticks * PER_TICK);
                        } else if observed == ticks as i64 {
                            break;
                        } else {
                            // Only advance a tick we observed before polling. A stale
                            // worker must not skip capacity in a newer millisecond.
                            let _ = tick.compare_exchange(
                                observed,
                                observed + 1,
                                Ordering::Relaxed,
                                Ordering::Relaxed,
                            );
                        }
                    }
                    assert!(local.is_sorted());
                    local
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    ids.sort_unstable();
    assert_eq!(ids.len(), ticks * PER_TICK);
    for (i, id) in ids.into_iter().enumerate() {
        let time = (1 + i / PER_TICK) as u64;
        let seq = (i % PER_TICK) as u64;
        assert_eq!(id, sf.compose(time, 3, 7, seq).unwrap());
    }
}

#[test]
fn competing_polls_fill_exactly_one_tick() {
    exercise_polls(1);
}

#[test]
fn competing_polls_fill_every_tick() {
    exercise_polls(4);
}

#[test]
#[ignore = "4,194,304 IDs across 64 manually advanced ticks"]
fn stress_polls() {
    exercise_polls(64);
}

#[test]
#[ignore = "configurable release stress run, see docs/BENCHMARKS.md"]
fn stress() {
    let setting = |key, default| match std::env::var(key) {
        Ok(s) => s
            .parse::<usize>()
            .unwrap_or_else(|_| panic!("invalid {key}")),
        Err(std::env::VarError::NotPresent) => default,
        Err(e) => panic!("{key}: {e}"),
    };
    let high_capacity = setting("SNOWFLAKE_HIGH_CAPACITY", 0);
    assert!(high_capacity <= 1, "SNOWFLAKE_HIGH_CAPACITY must be 0 or 1");
    exercise(
        setting("SNOWFLAKE_THREADS", 8),
        setting("SNOWFLAKE_ROUNDS", 10_000),
        setting("SNOWFLAKE_BATCH", 31),
        high_capacity == 1,
    );
}
