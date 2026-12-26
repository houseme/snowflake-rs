# Benchmarking ID generation

Run benchmarks with the default `std` feature on an otherwise idle host. Record
the commit, Rust version, target, CPU, feature set, benchmark filter, and power
settings with each result. `cargo bench` uses the optimized bench profile.

```sh
cargo bench --bench bench
cargo bench --bench bench -- 'next_id/'
cargo bench --bench bench -- 'next_ids/fixed_clock/'
cargo bench --bench bench -- 'next_ids/high_capacity/'
cargo bench --bench bench -- 'concurrent/high_capacity/'
cargo bench --bench bench -- 'concurrent_batch/high_capacity/'
cargo bench --bench bench -- 'stalled_clock/'
cargo bench --bench bench -- 'encoding|decoding'
```

The complete suite includes many cases and can take several minutes. For a smoke
run, append `--test` after `--`; smoke runs verify execution, not performance.

## What the groups measure

| Group | Work measured |
| --- | --- |
| `builder/finalize` | Successful construction with explicit node IDs, including allocation and destruction. It does not benchmark the error returned by `Snowflake::new()` when IP fallback is disabled. |
| `next_id/default_capacity/single` | Sustained generation with the default 41/12/5/5 layout and production clock. Sequence exhaustion and clock waiting are included. |
| `next_id/high_capacity/single` | One call at a time with a 31/22/5/5 layout and a recent custom epoch, using the same production clock. The much higher sequence capacity helps expose clock, state update, and API costs. |
| `next_id/fixed_clock/single` | A constant clock callback at the epoch and 53 sequence bits isolate reservation costs from the OS clock. |
| `next_ids/fixed_clock/batch_reuse/{1,8,32,100}` | One reservation into a preallocated buffer with the same fixed clock. Compare time per batch at equal sizes. |
| `next_id/advancing_clock/single` | An atomic counter advances one millisecond on every read. Each call pays for the counter and starts a new tick. |
| `try_reserve_ids/fixed_clock/100` | Reserve 100 IDs without a buffer and consume only the last one. This measures reservation cost, excluding materializing the batch. |
| `stalled_clock/poll` | The current tick is full. Check that `try_next_id()` returns `Ok(None)` on every call. |
| `stalled_clock/zero_timeout` | With `std`, an exhausted millisecond and zero wait budget must return `Error::WaitTimeout` on each call. |
| `concurrent/{default_capacity,high_capacity}/{1,2,4,8,16}` | Shared-state generation using persistent worker threads. Each Criterion iteration represents 1,000 IDs per worker. |
| `concurrent_batch/{default_capacity,high_capacity}/{1,2,4,8,16}` | The same 1,000 IDs per worker in ten calls to `next_ids_into`, reusing a private vector per worker. |
| `next_ids/{default_capacity,high_capacity}/batch_alloc/*` | Batch reservation and allocation of a result vector. |
| `next_ids/{default_capacity,high_capacity}/singles_alloc/*` | The same number of individual calls collected into a new result vector. |
| `next_ids/{default_capacity,high_capacity}/batch_reuse/*` | Batch reservation into a preallocated vector cleared before each call. |
| `next_ids/{default_capacity,high_capacity}/singles_reuse/*` | Individual calls collected into an equally preallocated and cleared vector. |
| `compose`, `decompose` | Assemble or unpack a single ID with the default bit layout. |
| `encoding/*`, `decoding/*` | A cycle of eight values from zero through `u64::MAX`, including short and long encodings. Decoder inputs are prepared before timing. |

Throughput cases require every generation call to succeed. The timeout case
checks the exact error and reports time per failed call. Each benchmark consumes
outputs with `black_box`. Allocating cases include result allocation and
destruction. Reusing cases exclude initial allocation. The `next_ids_into` API appends, so the
benchmark clears its vector explicitly before each iteration.

The default 12-bit sequence contains 4,096 values per millisecond. With a normally
advancing millisecond clock, one shared generator therefore has a sustained
capacity of roughly **4,096,000 IDs/s**, independent of how many threads call it.
A result near this rate can hide improvements in CPU cost. The high-capacity
layout has 4,194,304 values per millisecond, retaining the real clock read and CAS
path while moving the sequence ceiling well beyond usual CPU throughput. Its
31-bit timestamp expires about 24.9 days after the epoch selected at benchmark
setup; it is a measurement configuration, not a recommendation for deployed IDs.
Neither configuration freezes the clock or advances synthetic time on each call.

Concurrent workers are created and synchronized before timing. One command and
one result per worker are exchanged for each Criterion sample; workers perform
all iterations for that sample before replying. Thread creation and joining are
excluded, while dispatch, wakeup, scheduling, checksum accumulation, and result
collection remain included and are amortized across the sample. The one-worker
case exposes some harness overhead, but it should not be subtracted from other
results. The returned duration spans dispatch through completion of every worker.

Criterion estimates the average time for the measured work. Use the stress test
below for latency percentiles that include clock waits. Compare contention under
the same thread count and workload. Use a CPU profiler and allocation
measurements when making claims about reduced CPU time or memory traffic.

The benchmark executable uses `std`. It can compile against the library with
`--no-default-features`, in which case it supplies a host system-clock callback;
those runs are not directly comparable to the production-clock `std` groups.

## Concurrent stress and tail latency

The `std` integration test runs a small mixed workload in `cargo test`.
A separate fixed-clock test starts eight workers together, drains a single
16-bit sequence using `try_next_id()` and `try_reserve_ids(30)`, then checks all 65,536 IDs against
the expected node and sequence. Run the configurable workload in release
mode on an otherwise idle machine.

```sh
cargo test --locked --release --test stress competing_polls_fill_exactly_one_tick
cargo test --locked --release --test stress -- --ignored --nocapture
SNOWFLAKE_THREADS=16 SNOWFLAKE_ROUNDS=5000 SNOWFLAKE_BATCH=63 SNOWFLAKE_HIGH_CAPACITY=1 \
  cargo test --locked --release --test stress -- --ignored --nocapture
SNOWFLAKE_THREADS=4 SNOWFLAKE_ROUNDS=500000 SNOWFLAKE_BATCH=0 \
  cargo test --locked --release --features use-strong-cas --test stress -- --ignored --nocapture
SNOWFLAKE_THREADS=8 SNOWFLAKE_ROUNDS=100 SNOWFLAKE_BATCH=8191 \
  cargo test --locked --release --test stress -- --ignored --nocapture
```

| Setting | Default | Meaning |
| --- | ---: | --- |
| `SNOWFLAKE_THREADS` | 8 | 1–128 workers sharing one generator through clones. |
| `SNOWFLAKE_ROUNDS` | 10000 | Positive number of rounds per worker. |
| `SNOWFLAKE_BATCH` | 31 | Each round calls `next_id` once, then appends this many IDs with `next_ids_into`. Zero skips the batch. |
| `SNOWFLAKE_HIGH_CAPACITY` | 0 | Set to 1 for the high-capacity layout. Both modes use the system clock. |

The expected count is `threads × rounds × (1 + batch)`. The test retains all
IDs and latencies for exact checks, so each run is limited to 8 million IDs.
It checks each worker's order before sorting all IDs to detect duplicates.
It also verifies the total, node fields and sign bit. Any generation error,
including a five-second clock wait timeout, fails the run.

Throughput spans the earliest worker start through the last completion.
It includes storing IDs, per-call timing, scheduling and clock waits. Worker
creation, initial buffer allocation, sorting and validation are outside this
interval. P50, P95, P99, P99.9 and maximum latency are in nanoseconds, using
nearest ranks separately for single calls and whole batches. Clock resolution
and timing overhead matter for short calls. Workers issue the next request only
after the current call finishes, so the measurements exclude external queueing.

## Comparing CAS and observability features

Use the same benchmark names and host settings for each feature variant. Save
separate baselines so Criterion does not silently compare incompatible cases.

```sh
cargo bench --bench bench -- 'concurrent/high_capacity/' --save-baseline weak
cargo bench --bench bench --features use-strong-cas -- 'concurrent/high_capacity/' --baseline weak
cargo bench --bench bench -- 'next_id/high_capacity/' --save-baseline plain
cargo bench --bench bench --features metrics -- 'next_id/high_capacity/' --baseline plain
cargo bench --bench bench --features tracing -- 'next_id/high_capacity/' --baseline plain
```

The metrics and tracing commands above measure compiled instrumentation **without
an installed recorder or subscriber**. They do not measure an active telemetry
backend. Measure the deployed backend separately with its real labels, filtering,
formatting, and export behavior. Avoid `--all-features` for an attribution run:
it changes multiple factors at once, including the CAS strategy and IP fallback.
The constructor group supplies both node IDs, so enabling `ip-fallback` does not
enumerate interfaces. Benchmark `Snowflake::new()` separately when automatic
interface discovery is part of the startup cost you want to measure.

## Comparing revisions

When comparing revisions, use this same harness on both revisions (or restrict
the harness to APIs present in both) and alternate baseline/candidate order to
check for host drift. Use separate Cargo target directories for the two builds.
Run each case in A1, B1, B2, A2 order. Compare the two baseline runs first.
If they drift outside the tolerance chosen before testing, repeat on a quieter
host before drawing conclusions about elapsed time.

For fixed-work comparisons on macOS, compile with
`cargo test --locked --release --test stress --no-run`. Use the executable
path printed by Cargo for each build in place of `$STRESS` below.

```sh
SNOWFLAKE_THREADS=1 SNOWFLAKE_HIGH_CAPACITY=1 SNOWFLAKE_ROUNDS=4000000 SNOWFLAKE_BATCH=0 \
  /usr/bin/time -l "$STRESS" --ignored --exact stress --nocapture
SNOWFLAKE_THREADS=1 SNOWFLAKE_HIGH_CAPACITY=1 SNOWFLAKE_ROUNDS=4000 SNOWFLAKE_BATCH=999 \
  /usr/bin/time -l "$STRESS" --ignored --exact stress --nocapture
```

Each command verifies 4 million IDs. Where available, the OS instruction
counter covers the entire process, including timing, sorting, and verification.
Report it separately from the generation interval and observed ID throughput.

Earlier measurements that created threads inside every
iteration, discarded single-call results, used one constant encoding value, or
returned unchecked errors are not comparable to this suite. Never convert a
short local benchmark into a universal speedup or production latency claim.

## Local reservation comparison against 2.3.0

The unreleased generator stores the last wire ID in the atomic so that single
and batch reservations can claim consecutive IDs directly. Like
[Snowdon](https://docs.rs/snowdon/0.2.0/snowdon/struct.Generator.html), it
distinguishes temporary exhaustion from the end of the ID space.
[For callers that handle retries themselves](https://crates.io/crates/ferroid/3.1.1),
`try_next_id` lets the application schedule its next attempt without a runtime
dependency. These measurements compare revisions of this crate only.

Local Criterion runs used `d1abeb0` (A) and the working tree (B), Rust 1.101.0,
Apple M5 Max, aarch64 macOS, default features, separate target directories and
the same workloads. For each row, run the exact case in A1/B1/B2/A2 order
with `--warm-up-time 0.25 --measurement-time 0.8 --sample-size 25 --noplot`.
Values are Criterion time estimates. The change compares the mean of B1 and B2
with the mean of A1 and A2. Negative means less time per iteration.

| Case | A1 | B1 | B2 | A2 | Change |
| --- | ---: | ---: | ---: | ---: | ---: |
| `concurrent_batch/high_capacity/4` (µs per 4,000 IDs) | 2.3001 | 1.7514 | 1.7770 | 2.3087 | −23.4% |
| `concurrent/high_capacity/4` (µs per 4,000 IDs) | 503.62 | 486.38 | 498.93 | 504.04 | −2.2% |
| `stalled_clock/zero_timeout` (ns) | 35.034 | 3.3819 | 3.3352 | 35.883 | −90.5% |
| `encoding/hex` (ns) | 18.414 | 13.989 | 14.099 | 17.837 | −22.5% |
| `encoding/base2` (ns) | 24.981 | 22.041 | 21.700 | 24.641 | −11.8% |

The host had intermittent load and power settings were uncontrolled. Rows with
more than 5% baseline drift were excluded. Single-thread generation with system,
fixed and advancing clocks, the eight-ID fixed-clock batch and the 100-ID
system-clock batch failed that check even on repeat runs. The small difference
for four concurrent single-ID workers is within run-to-run variation. No general
single-ID speedup is established. Default-layout capacity remains 4,096 IDs/ms.

Four separate release stress runs verified 16,233,600 IDs in total, with
uniqueness checked independently in each run. These used the four configurable
workloads above, including strong CAS and batches spanning multiple milliseconds.
