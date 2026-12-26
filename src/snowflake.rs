// Copyright 2022 houseme
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// http://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or http://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

use crate::builder::Builder;
use crate::clock::ClockDriftStrategy;
use crate::error::*;
use crate::id::SnowflakeId;
use crate::sync::{Arc, AtomicU64, Ordering};
use crate::time;

extern crate alloc;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ops::{Range, RangeInclusive};

/// Shared state and configuration for the [`Snowflake`] generator.
///
/// Designed to be lock-free for high concurrency performance.
/// Aligned to 64 bytes to reduce sharing with adjacent allocations on targets
/// with 64-byte cache lines; threads still contend on the shared atomic state.
#[repr(align(64))]
pub(crate) struct SharedSnowflake {
    // Hot path — written by every next_id() call
    /// Last issued wire ID, or `u64::MAX` before the first reservation.
    pub(crate) state: AtomicU64,

    // Immutable layout and clock configuration.
    /// Start timestamp in milliseconds since Unix epoch.
    pub(crate) start_time: i64,
    /// Node identifiers already shifted into their positions in the wire ID.
    pub(crate) node_bits: u64,
    /// Largest sequence within one millisecond.
    pub(crate) sequence_mask: u64,
    /// Last ID reachable by both the clock and the time field.
    pub(crate) last_id: u64,
    /// Bit length of the timestamp section.
    pub(crate) bit_len_time: u8,
    /// Bit length of the sequence number section.
    pub(crate) bit_len_sequence: u8,
    /// Bit length of the data center ID section.
    pub(crate) bit_len_data_center_id: u8,
    /// Bit length of the machine ID section.
    pub(crate) bit_len_machine_id: u8,
    /// Strategy for handling backward clock drift.
    pub(crate) clock_drift_strategy: ClockDriftStrategy,
    /// Maximum allowed clock drift in milliseconds (for `Wait` strategy).
    pub(crate) max_clock_drift_ms: Option<i64>,
    /// Optional per-generator clock, shared by clones.
    pub(crate) clock_source: Option<alloc::sync::Arc<dyn Fn() -> i64 + Send + Sync>>,
    /// Maximum elapsed duration after a generation call first needs to wait.
    #[cfg(feature = "std")]
    pub(crate) wait_timeout: Option<core::time::Duration>,
}

/// A high-performance, distributed, unique ID generator.
///
/// Instances can be safely cloned and shared across threads (cloning is a cheap `Arc` increment).
#[derive(Clone)]
pub struct Snowflake(pub(crate) Arc<SharedSnowflake>);

impl Snowflake {
    /// Create a new `Snowflake` generator with default configuration.
    ///
    /// # Errors
    ///
    /// Returns an error if `machine_id` or `data_center_id` cannot be resolved
    /// (e.g., when the `ip-fallback` feature is disabled and no IDs are provided).
    pub fn new() -> Result<Self, Error> {
        Builder::new().finalize()
    }

    /// Create a new [`Builder`] to configure a `Snowflake` generator.
    #[must_use]
    pub fn builder<'a>() -> Builder<'a> {
        Builder::new()
    }

    /// Atomically update the packed state, retaining a racing writer's state
    /// on failure so the retry does not need another atomic load.
    fn cas(&self, current: u64, new: u64) -> Result<u64, u64> {
        if cfg!(feature = "use-strong-cas") {
            self.0
                .state
                .compare_exchange(current, new, Ordering::AcqRel, Ordering::Relaxed)
        } else {
            self.0
                .state
                .compare_exchange_weak(current, new, Ordering::AcqRel, Ordering::Relaxed)
        }
    }

    /// Generate the next unique ID.
    ///
    /// State updates use lock-free CAS operations. The call can wait for the
    /// clock when sequences are exhausted or the drift strategy requires it.
    /// Clones share the same state and clock.
    ///
    /// # Errors
    ///
    /// Returns [`Error::OverTimeLimit`] if the elapsed timestamp does not fit
    /// its configured field or the final representable clock reading has run
    /// out of sequences. Backward clocks return [`Error::ClockDrift`],
    /// [`Error::BeforeEpoch`], or [`Error::ClockDriftExceeded`] according to the
    /// configured strategy. With `std`, a configured wait timeout returns
    /// `Error::WaitTimeout` if the clock does not recover within the budget.
    pub fn next_id(&self) -> Result<SnowflakeId, Error> {
        let ids = self.reserve(1, Some(&mut WaitBudget::default()))?;
        Ok(SnowflakeId::new(ids.start))
    }

    /// Attempt to generate one ID without waiting for the clock.
    ///
    /// Returns `Ok(None)` without consuming a sequence when the current tick
    /// is full or [`ClockDriftStrategy::Wait`] would pause. Retry after the
    /// clock advances. This also works without `std`. A custom clock can still
    /// block, and competing writers can cause CAS retries.
    ///
    /// # Errors
    ///
    /// The same clock and time-limit errors as [`Self::next_id`] apply.
    /// This method ignores the wait timeout and never starts a timer.
    pub fn try_next_id(&self) -> Result<Option<SnowflakeId>, Error> {
        Ok(self.reserve(1, None)?.next().map(SnowflakeId::new))
    }

    /// Reserve up to `limit` consecutive IDs in one millisecond without a
    /// buffer or a clock wait. The iterator may be shorter than requested.
    /// It is empty for a zero limit or when [`Self::try_next_id`] would
    /// return `Ok(None)`.
    ///
    /// The reservation happens immediately. Dropping the iterator discards
    /// unused IDs. Iteration never reads the clock or touches shared state.
    /// Use [`Self::next_ids_into`] for an exact count across multiple ticks.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::try_next_id`].
    ///
    /// ```
    /// use snowflake_me::Snowflake;
    /// let sf = Snowflake::builder()
    ///     .start_time(0).clock_source(|| 1)
    ///     .machine_id(&|| Ok(1)).data_center_id(&|| Ok(1))
    ///     .finalize()?;
    /// let ids = sf.try_reserve_ids(5_000)?;
    /// assert_eq!(ids.count(), 4_096);
    /// assert_eq!(sf.try_next_id()?, None);
    /// # Ok::<(), snowflake_me::Error>(())
    /// ```
    pub fn try_reserve_ids(
        &self,
        limit: usize,
    ) -> Result<impl Iterator<Item = SnowflakeId> + use<>, Error> {
        let ids = if limit == 0 {
            0..0
        } else {
            self.reserve(limit as u64, None)?
        };
        Ok(ids.map(SnowflakeId::new))
    }

    /// Generate multiple unique IDs in a single call.
    ///
    /// Reserves contiguous sequences with one CAS per chunk. Returned IDs are
    /// monotonically increasing, but another thread can reserve IDs between
    /// chunks. For repeated batches, [`Self::next_ids_into`] reuses a buffer.
    ///
    /// # Errors
    ///
    /// Returns the same clock and time-limit errors as [`Self::next_id`]. On
    /// error, previously reserved IDs are consumed and discarded. Use
    /// [`Self::next_ids_into`] to retain a successfully generated prefix.
    ///
    /// # Panics
    ///
    /// Panics if the required vector capacity exceeds `isize::MAX` bytes.
    /// For fallible allocation, use [`Vec::try_reserve`] before [`Self::next_ids_into`].
    pub fn next_ids(&self, count: usize) -> Result<Vec<SnowflakeId>, Error> {
        let mut ids = Vec::with_capacity(count);
        self.next_ids_into(count, &mut ids)?;
        Ok(ids)
    }

    /// Append `count` unique IDs to a reusable output buffer.
    ///
    /// Existing entries are preserved. Clear the buffer before calling when
    /// only the new batch is needed. No allocation is required if the buffer
    /// has room for `count` additional IDs. Each appended batch is strictly
    /// increasing; existing entries need not belong to this generator.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::next_id`]. If a later chunk fails,
    /// IDs already appended remain valid and reserved; they are never rolled
    /// back or issued again. Compare the buffer length before and after the
    /// call to find the number generated. A configured wait timeout is shared
    /// across all chunks and starts when this call first needs to wait.
    ///
    /// # Panics
    ///
    /// Panics if the resulting vector would exceed `isize::MAX` bytes.
    ///
    /// # Examples
    ///
    /// ```
    /// use snowflake_me::Snowflake;
    /// let generator = Snowflake::builder()
    ///     .machine_id(&|| Ok(1))
    ///     .data_center_id(&|| Ok(1))
    ///     .start_time(0)
    ///     .clock_source(|| 1_000)
    ///     .finalize()?;
    /// let mut ids = Vec::with_capacity(100);
    /// generator.next_ids_into(100, &mut ids)?;
    /// ids.clear();
    /// generator.next_ids_into(100, &mut ids)?;
    /// # Ok::<(), snowflake_me::Error>(())
    /// ```
    pub fn next_ids_into(&self, count: usize, output: &mut Vec<SnowflakeId>) -> Result<(), Error> {
        // Reserve before claiming sequences, so allocation cannot fail between
        // claiming a chunk and appending its IDs.
        output.reserve(count);
        let mut remaining = count as u64;
        let mut wait = WaitBudget::default();
        while remaining != 0 {
            let ids = self.reserve(remaining, Some(&mut wait))?;
            remaining -= ids.end - ids.start;
            output.extend(ids.map(SnowflakeId::new));
        }
        Ok(())
    }

    /// Claim up to `count` consecutive wire IDs in a single tick. Only a
    /// caller without a wait budget can receive an empty range.
    // Specialize the single-ID path for count = 1 and polling for no wait budget.
    #[inline(always)]
    fn reserve(&self, count: u64, mut wait: Option<&mut WaitBudget>) -> Result<Range<u64>, Error> {
        let shared = &self.0;
        let shift = 63 - shared.bit_len_time;
        let mask = shared.sequence_mask;
        let mut observed_drift = false;
        let mut observed_exhaustion = false;
        let mut state = shared.state.load(Ordering::Relaxed);

        'read_clock: loop {
            if let Some(budget) = &wait {
                budget.check_timeout(shared)?;
            }
            if state == shared.last_id {
                #[cfg(feature = "metrics")]
                metrics::counter!("snowflake_sequence_exhaustion_total").increment(1);
                return Err(Error::OverTimeLimit);
            }

            // Bit 63 is clear in every valid ID, including the final ID.
            let initialized = state != u64::MAX;
            let last_time = if initialized { state >> shift } else { 0 };
            // The builder caps the last reachable timestamp at i64::MAX.
            let last_timestamp = shared.start_time + last_time as i64;
            let timestamp = shared
                .clock_source
                .as_ref()
                .map_or_else(time::current_millis, |clock| clock());
            let reuse_tick = if timestamp < last_timestamp {
                if !observed_drift {
                    #[cfg(feature = "metrics")]
                    metrics::counter!("snowflake_clock_drift_events_total").increment(1);
                    #[cfg(feature = "tracing")]
                    tracing::warn!(last_time, timestamp, strategy = ?shared.clock_drift_strategy, "clock drift detected");
                    observed_drift = true;
                }
                match shared.clock_drift_strategy {
                    ClockDriftStrategy::Wait => {
                        let drift_ms = last_timestamp.abs_diff(timestamp);
                        if let Some(max_ms) = shared.max_clock_drift_ms
                            && drift_ms > max_ms as u64
                        {
                            return Err(Error::ClockDriftExceeded { drift_ms, max_ms });
                        }
                        false
                    }
                    ClockDriftStrategy::LastTimestamp if initialized => true,
                    _ if timestamp < shared.start_time => {
                        return Err(Error::BeforeEpoch {
                            timestamp,
                            start_time: shared.start_time,
                        });
                    }
                    _ => {
                        return Err(Error::ClockDrift {
                            last_time,
                            current_time: timestamp.abs_diff(shared.start_time),
                        });
                    }
                }
            } else {
                initialized && timestamp == last_timestamp
            };

            let mut first = if reuse_tick && state & mask != mask {
                state + 1
            } else if timestamp > last_timestamp || (!initialized && timestamp == last_timestamp) {
                let elapsed = timestamp.abs_diff(shared.start_time);
                if elapsed > shared.last_id >> shift {
                    return Err(Error::OverTimeLimit);
                }
                (elapsed << shift) | shared.node_bits
            } else {
                if reuse_tick && !observed_exhaustion {
                    #[cfg(feature = "metrics")]
                    metrics::counter!("snowflake_sequence_exhaustion_total").increment(1);
                    #[cfg(feature = "tracing")]
                    tracing::debug!("sequence exhausted, waiting for next millisecond");
                    observed_exhaustion = true;
                }
                let Some(budget) = &mut wait else {
                    return Ok(0..0);
                };
                budget.pause(shared)?;
                state = shared.state.load(Ordering::Relaxed);
                continue;
            };
            let tick_end = first | mask;
            loop {
                // A clock callback may itself outlast an active wait budget.
                // Check before publishing, including on same-tick retries.
                if let Some(budget) = &wait {
                    budget.check_timeout(shared)?;
                }
                // The offset folds to zero for single IDs. Bit 63 stays clear,
                // so the exclusive end of the returned range always fits.
                let last = first + (count - 1).min(tick_end - first);
                match self.cas(state, last) {
                    Ok(_) => {
                        #[cfg(feature = "metrics")]
                        {
                            metrics::counter!("snowflake_ids_generated_total")
                                .increment(last - first + 1);
                            let utilization = if mask == 0 {
                                1.0
                            } else {
                                (last & mask) as f64 / mask as f64
                            };
                            metrics::gauge!("snowflake_sequence_utilization").set(utilization);
                        }
                        #[cfg(feature = "tracing")]
                        tracing::trace!(
                            time = first >> shift,
                            count = last - first + 1,
                            "snowflake ids generated"
                        );
                        return Ok(first..last + 1);
                    }
                    Err(actual) => state = actual,
                }
                // Only a competing writer in the same tick can leave a
                // usable suffix. Resample across transitions and exhaustion.
                if (state | mask) != tick_end || state == tick_end {
                    continue 'read_clock;
                }
                first = state + 1;
            }
        }
    }

    /// Inclusive ID bounds for a Unix millisecond across all nodes sharing
    /// this layout and epoch. The bounds are query keys, not reserved IDs.
    ///
    /// This only uses the encoded timestamp. It never samples the clock or
    /// consumes sequences. During rollback, IDs issued with
    /// [`ClockDriftStrategy::LastTimestamp`] retain their previous timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`Error::BeforeEpoch`] before the configured epoch or
    /// [`Error::OverTimeLimit`] beyond the timestamp field.
    ///
    /// ```
    /// use snowflake_me::Snowflake;
    /// let sf = Snowflake::default();
    /// let bounds = sf.id_range_at(1_640_995_200_000)?;
    /// assert_eq!(*bounds.start(), 0u64);
    /// assert_eq!(*bounds.end(), (1u64 << 22) - 1);
    /// # Ok::<(), snowflake_me::Error>(())
    /// ```
    pub fn id_range_at(&self, timestamp: i64) -> Result<RangeInclusive<SnowflakeId>, Error> {
        let start_time = self.0.start_time;
        if timestamp < start_time {
            return Err(Error::BeforeEpoch {
                timestamp,
                start_time,
            });
        }
        let shift = 63 - self.0.bit_len_time;
        let elapsed = timestamp.abs_diff(start_time);
        if elapsed > self.0.last_id >> shift {
            return Err(Error::OverTimeLimit);
        }
        let first = elapsed << shift;
        let last = first | ((1u64 << shift) - 1);
        Ok(SnowflakeId::new(first)..=SnowflakeId::new(last))
    }

    /// Decompose a Snowflake ID into its constituent parts using the generator's configuration.
    #[must_use]
    pub fn decompose(&self, id: SnowflakeId) -> DecomposedSnowflake {
        DecomposedSnowflake::decompose(
            id.as_u64(),
            self.0.bit_len_time,
            self.0.bit_len_sequence,
            self.0.bit_len_data_center_id,
            self.0.bit_len_machine_id,
        )
    }

    /// Compose a Snowflake ID from its components — the inverse of [`decompose`](Self::decompose).
    ///
    /// Uses this generator's bit-length configuration. Each component must fit
    /// within its allotted bit width.
    ///
    /// # Errors
    ///
    /// Returns [`Error::ParseIdFailed`] if any component exceeds its configured
    /// bit width.
    pub fn compose(
        &self,
        time: u64,
        data_center_id: u64,
        machine_id: u64,
        sequence: u64,
    ) -> Result<SnowflakeId, Error> {
        let bit_len_sequence = self.0.bit_len_sequence;
        let bit_len_machine_id = self.0.bit_len_machine_id;
        let bit_len_data_center_id = self.0.bit_len_data_center_id;
        let bit_len_time = self.0.bit_len_time;

        let sequence_max = self.0.sequence_mask;
        let machine_max = (1u64 << bit_len_machine_id) - 1;
        let data_center_max = (1u64 << bit_len_data_center_id) - 1;
        let time_max = (1u64 << bit_len_time) - 1;

        if time > time_max
            || data_center_id > data_center_max
            || machine_id > machine_max
            || sequence > sequence_max
        {
            return Err(Error::ParseIdFailed(format!(
                "component out of range for compose: time={time}, data_center_id={data_center_id}, machine_id={machine_id}, sequence={sequence}"
            )));
        }

        let machine_shift = bit_len_sequence;
        let data_center_shift = bit_len_machine_id + machine_shift;
        let time_shift = bit_len_data_center_id + data_center_shift;

        let id = (time << time_shift)
            | (data_center_id << data_center_shift)
            | (machine_id << machine_shift)
            | sequence;
        Ok(SnowflakeId::new(id))
    }
}

impl Default for Snowflake {
    fn default() -> Self {
        // Zero machine / data center IDs avoid any IP-fallback dependency, so
        // finalization cannot fail. Production deployments should still set
        // explicit IDs via the builder for uniqueness across hosts.
        Builder::new()
            .machine_id(&|| Ok(0))
            .data_center_id(&|| Ok(0))
            .finalize()
            .expect("default Snowflake config (zero ids) cannot fail")
    }
}

/// Nanoseconds per millisecond, used to convert elapsed milliseconds to nanoseconds.
const NANOS_PER_MILLI: u64 = 1_000_000;

#[derive(Default)]
struct WaitBudget {
    spins: u8,
    #[cfg(feature = "std")]
    started: Option<std::time::Instant>,
}

impl WaitBudget {
    fn check_timeout(&self, _shared: &SharedSnowflake) -> Result<(), Error> {
        #[cfg(feature = "std")]
        if let (Some(started), Some(timeout)) = (self.started, _shared.wait_timeout)
            && started.elapsed() >= timeout
        {
            return Err(Error::WaitTimeout);
        }
        Ok(())
    }

    fn pause(&mut self, _shared: &SharedSnowflake) -> Result<(), Error> {
        #[cfg(feature = "std")]
        if let Some(timeout) = _shared.wait_timeout {
            if timeout.is_zero() {
                return Err(Error::WaitTimeout);
            }
            self.started.get_or_insert_with(std::time::Instant::now);
        }
        if self.spins < 64 {
            self.spins += 1;
            core::hint::spin_loop();
        } else {
            #[cfg(loom)]
            loom::thread::yield_now();
            #[cfg(all(feature = "std", not(loom)))]
            std::thread::yield_now();
            #[cfg(all(not(feature = "std"), not(loom)))]
            core::hint::spin_loop();
        }
        Ok(())
    }
}

/// All components of a decomposed Snowflake ID.
///
/// Created by calling [`Snowflake::decompose`] or [`DecomposedSnowflake::decompose`].
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DecomposedSnowflake {
    /// The Snowflake ID.
    pub id: SnowflakeId,
    /// Elapsed milliseconds since the configured start time.
    pub time: u64,
    /// Sequence number within the same millisecond.
    pub sequence: u64,
    /// Data center ID.
    pub data_center_id: u64,
    /// Machine ID.
    pub machine_id: u64,
}

impl DecomposedSnowflake {
    /// Decompose a Snowflake ID into its components based on the provided bit lengths.
    ///
    /// # Panics
    ///
    /// Panics if the total bit length does not equal 63.
    #[must_use]
    pub fn decompose(
        id: u64,
        bit_len_time: u8,
        bit_len_sequence: u8,
        bit_len_data_center_id: u8,
        bit_len_machine_id: u8,
    ) -> Self {
        let total_bits = bit_len_time as u32
            + bit_len_sequence as u32
            + bit_len_data_center_id as u32
            + bit_len_machine_id as u32;
        assert_eq!(total_bits, 63, "Total bit length must be 63");

        // Compute the bit-shift offset for each ID section.
        let sequence_shift = 0;
        let machine_id_shift = sequence_shift + bit_len_sequence;
        let data_center_id_shift = machine_id_shift + bit_len_machine_id;
        let time_shift = data_center_id_shift + bit_len_data_center_id;

        let sequence_mask = (1u64 << bit_len_sequence) - 1;
        let machine_id_mask = (1u64 << bit_len_machine_id) - 1;
        let data_center_id_mask = (1u64 << bit_len_data_center_id) - 1;

        Self {
            id: SnowflakeId::new(id),
            time: id >> time_shift,
            data_center_id: (id >> data_center_id_shift) & data_center_id_mask,
            machine_id: (id >> machine_id_shift) & machine_id_mask,
            sequence: (id >> sequence_shift) & sequence_mask,
        }
    }

    /// Returns the underlying `SnowflakeId`.
    #[must_use]
    pub fn to_id(&self) -> SnowflakeId {
        self.id
    }

    /// Returns elapsed nanoseconds, saturating at [`i64::MAX`] for wide timestamps.
    /// Use `i128::from(self.time) * 1_000_000` for an exact wide result.
    #[must_use]
    pub fn nanos_time(&self) -> i64 {
        self.time
            .saturating_mul(NANOS_PER_MILLI)
            .min(i64::MAX as u64) as i64
    }

    /// Returns the ID as a signed `i64`.
    #[must_use]
    pub fn int64(&self) -> i64 {
        self.id.int64()
    }

    /// Returns the decimal string representation of the ID.
    #[must_use]
    pub fn string(&self) -> String {
        self.id.string()
    }

    /// Returns the binary string representation of the ID.
    #[must_use]
    pub fn base2(&self) -> String {
        self.id.base2()
    }

    /// Returns the base32 encoded string using a custom alphabet.
    #[must_use]
    pub fn base32(&self) -> String {
        self.id.base32()
    }

    /// Returns the lowercase hexadecimal string representation of the ID.
    #[must_use]
    pub fn hex(&self) -> String {
        self.id.hex()
    }

    /// Returns the base36 encoded string (digits + lowercase letters).
    #[must_use]
    pub fn base36(&self) -> String {
        self.id.base36()
    }

    /// Returns the base58 encoded string.
    #[must_use]
    pub fn base58(&self) -> String {
        self.id.base58()
    }

    /// Returns the base64 encoded string of the raw 8-byte ID.
    #[must_use]
    pub fn base64(&self) -> String {
        self.id.base64()
    }

    /// Returns the decimal string representation as bytes.
    #[must_use]
    pub fn bytes(&self) -> Vec<u8> {
        self.id.bytes()
    }

    /// Returns the raw 8-byte big-endian representation of the ID.
    #[must_use]
    pub fn int_bytes(&self) -> [u8; 8] {
        self.id.int_bytes()
    }

    /// Returns the elapsed time in milliseconds since the configured start time.
    #[must_use]
    pub fn elapsed_millis(&self) -> u64 {
        self.time
    }

    /// Returns the absolute Unix-millisecond timestamp of this ID.
    ///
    /// This is `start_time + elapsed_millis`, i.e. the wall-clock time at which
    /// the ID was generated, given the generator's configured `start_time`.
    /// Values beyond [`i64::MAX`] saturate, e.g. when using a different epoch.
    #[must_use]
    pub fn absolute_millis(&self, start_time: i64) -> i64 {
        start_time.saturating_add_unsigned(self.time)
    }
}

impl core::fmt::Display for DecomposedSnowflake {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "id={}, time={}, data_center={}, machine={}, seq={}",
            self.id, self.time, self.data_center_id, self.machine_id, self.sequence
        )
    }
}

impl From<&DecomposedSnowflake> for SnowflakeId {
    fn from(decomposed: &DecomposedSnowflake) -> Self {
        decomposed.id
    }
}
