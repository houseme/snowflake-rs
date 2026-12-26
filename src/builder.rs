// Copyright 2022 houseme
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// http://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or http://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

use crate::Snowflake;
use crate::clock::ClockDriftStrategy;
use crate::error::{BoxDynError, Error};
use crate::snowflake::SharedSnowflake;
use crate::sync::{Arc, AtomicU64};

extern crate alloc;
use alloc::format;

#[cfg(feature = "std")]
use crate::time::current_millis;

/// A builder for constructing the [`Snowflake`] generator.
///
/// Use [`Snowflake::builder()`] to create an instance.
pub struct Builder<'a> {
    start_time: Option<i64>,
    machine_id: Option<&'a dyn Fn() -> Result<u16, BoxDynError>>,
    data_center_id: Option<&'a dyn Fn() -> Result<u16, BoxDynError>>,
    check_machine_id: Option<&'a dyn Fn(u16) -> bool>,
    check_data_center_id: Option<&'a dyn Fn(u16) -> bool>,
    bit_len_time: u8,
    bit_len_sequence: u8,
    bit_len_data_center_id: u8,
    bit_len_machine_id: u8,
    clock_drift_strategy: ClockDriftStrategy,
    max_clock_drift_ms: Option<i64>,
    clock_source: Option<alloc::sync::Arc<dyn Fn() -> i64 + Send + Sync>>,
    #[cfg(feature = "std")]
    wait_timeout: Option<std::time::Duration>,
}

impl Default for Builder<'_> {
    fn default() -> Self {
        Builder::new()
    }
}

impl<'a> Builder<'a> {
    /// Construct a new builder with default configuration.
    #[must_use]
    pub fn new() -> Self {
        Self {
            start_time: None,
            machine_id: None,
            data_center_id: None,
            check_machine_id: None,
            check_data_center_id: None,
            bit_len_time: 41,
            bit_len_sequence: 12,
            bit_len_data_center_id: 5,
            bit_len_machine_id: 5,
            clock_drift_strategy: ClockDriftStrategy::default(),
            max_clock_drift_ms: None,
            clock_source: None,
            #[cfg(feature = "std")]
            wait_timeout: None,
        }
    }

    /// Set the start time in milliseconds since the Unix epoch.
    ///
    /// When the `std` feature is enabled, [`Builder::finalize`] fails with
    /// `Error::StartTimeAheadOfCurrentTime`
    /// if this value is later than the current clock source time.
    #[must_use]
    pub fn start_time(mut self, start_time: i64) -> Self {
        self.start_time = Some(start_time);
        self
    }

    /// Use a custom clock returning milliseconds since the Unix epoch.
    ///
    /// The clock is shared by all clones of the generator and must be safe to
    /// call concurrently. This can provide a platform clock without `std` or a
    /// deterministic clock for testing. Backward changes are handled according
    /// to the configured [`ClockDriftStrategy`].
    ///
    /// Calls can sample the clock multiple times when waiting or retrying.
    /// Concurrent reservations in the same millisecond can reuse a sample
    /// within one call. The callback should return promptly because a wait
    /// timeout cannot interrupt it.
    #[must_use]
    pub fn clock_source<F>(mut self, clock_source: F) -> Self
    where
        F: Fn() -> i64 + Send + Sync + 'static,
    {
        self.clock_source = Some(alloc::sync::Arc::new(clock_source));
        self
    }

    /// Limit the time a generation call may spend waiting for the clock.
    ///
    /// The timeout starts on the first wait and covers all subsequent waits
    /// within that call, including batch generation. It uses a monotonic clock
    /// and returns [`Error::WaitTimeout`] on expiry. A clock callback cannot
    /// be interrupted. After waiting begins, the budget is checked again
    /// before committing IDs, even if the callback reports a new tick.
    /// Without a timeout, waiting is unbounded unless the clock drift limit is
    /// exceeded. A zero timeout allows no waiting.
    #[cfg(feature = "std")]
    #[must_use]
    pub fn wait_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.wait_timeout = Some(timeout);
        self
    }

    /// Set the machine ID.
    ///
    /// If the provided closure returns an error, [`Builder::finalize`] will fail.
    #[must_use]
    pub fn machine_id(mut self, machine_id: &'a dyn Fn() -> Result<u16, BoxDynError>) -> Self {
        self.machine_id = Some(machine_id);
        self
    }

    /// Set the data center ID.
    ///
    /// If the provided closure returns an error, [`Builder::finalize`] will fail.
    #[must_use]
    pub fn data_center_id(
        mut self,
        data_center_id: &'a dyn Fn() -> Result<u16, BoxDynError>,
    ) -> Self {
        self.data_center_id = Some(data_center_id);
        self
    }

    /// Set a validation function for the machine ID.
    ///
    /// If the function returns `false`, [`Builder::finalize`] will fail.
    #[must_use]
    pub fn check_machine_id(mut self, check_machine_id: &'a dyn Fn(u16) -> bool) -> Self {
        self.check_machine_id = Some(check_machine_id);
        self
    }

    /// Set a validation function for the data center ID.
    ///
    /// If the function returns `false`, [`Builder::finalize`] will fail.
    #[must_use]
    pub fn check_data_center_id(mut self, check_data_center_id: &'a dyn Fn(u16) -> bool) -> Self {
        self.check_data_center_id = Some(check_data_center_id);
        self
    }

    /// Set the bit length of the timestamp section.
    #[must_use]
    pub fn bit_len_time(mut self, bit_len_time: u8) -> Self {
        self.bit_len_time = bit_len_time;
        self
    }

    /// Set the bit length of the sequence number section.
    #[must_use]
    pub fn bit_len_sequence(mut self, bit_len_sequence: u8) -> Self {
        self.bit_len_sequence = bit_len_sequence;
        self
    }

    /// Set the bit length of the data center ID section (0 through 16).
    #[must_use]
    pub fn bit_len_data_center_id(mut self, bit_len_data_center_id: u8) -> Self {
        self.bit_len_data_center_id = bit_len_data_center_id;
        self
    }

    /// Set the bit length of the machine ID section (0 through 16).
    #[must_use]
    pub fn bit_len_machine_id(mut self, bit_len_machine_id: u8) -> Self {
        self.bit_len_machine_id = bit_len_machine_id;
        self
    }

    /// Set the strategy for handling backward clock drift.
    ///
    /// Defaults to [`ClockDriftStrategy::Wait`].
    #[must_use]
    pub fn clock_drift_strategy(mut self, strategy: ClockDriftStrategy) -> Self {
        self.clock_drift_strategy = strategy;
        self
    }

    /// Set the maximum allowed clock drift in milliseconds.
    ///
    /// When using [`ClockDriftStrategy::Wait`], if the drift exceeds this limit,
    /// [`Error::ClockDriftExceeded`] is returned instead of waiting indefinitely.
    /// Only effective with the `Wait` strategy.
    /// Negative values are rejected by [`Builder::finalize`].
    #[must_use]
    pub fn max_clock_drift_ms(mut self, ms: i64) -> Self {
        self.max_clock_drift_ms = Some(ms);
        self
    }

    /// Finish building and create a [`Snowflake`] instance.
    ///
    /// Returns an error if validation fails or any configured closure returns an error.
    pub fn finalize(self) -> Result<Snowflake, Error> {
        let total_bits = u16::from(self.bit_len_time)
            + u16::from(self.bit_len_sequence)
            + u16::from(self.bit_len_data_center_id)
            + u16::from(self.bit_len_machine_id);
        if total_bits != 63
            || self.bit_len_data_center_id > u16::BITS as u8
            || self.bit_len_machine_id > u16::BITS as u8
        {
            return Err(Error::InvalidBitLength(
                self.bit_len_time,
                self.bit_len_sequence,
                self.bit_len_data_center_id,
                self.bit_len_machine_id,
            ));
        }

        if let Some(max_ms) = self.max_clock_drift_ms
            && max_ms < 0
        {
            return Err(Error::InvalidClockDrift(max_ms));
        }

        #[cfg(feature = "std")]
        if let Some(start_time) = self.start_time
            && start_time
                > self
                    .clock_source
                    .as_ref()
                    .map_or_else(current_millis, |clock| clock())
        {
            return Err(Error::StartTimeAheadOfCurrentTime(start_time));
        }
        // Default epoch: 2022-01-01 00:00:00 UTC, in Unix milliseconds.
        let start_time = self.start_time.unwrap_or(1_640_995_200_000);

        #[cfg(feature = "ip-fallback")]
        let ip_derived_ids = if self.machine_id.is_none() || self.data_center_id.is_none() {
            get_ids_from_ip()
        } else {
            None
        };

        let machine_id_mask = ((1u64 << self.bit_len_machine_id) - 1) as u16;
        let machine_id = if let Some(machine_id_fn) = self.machine_id {
            machine_id_fn().map_err(Error::MachineIdFailed)?
        } else {
            #[cfg(feature = "ip-fallback")]
            {
                if let Some((_, machine_id)) = ip_derived_ids {
                    machine_id & machine_id_mask
                } else {
                    // For compatibility, leave the NoPrivateIP error on hold for now
                    return Err(Error::NoPrivateIP);
                }
            }
            #[cfg(not(feature = "ip-fallback"))]
            {
                return Err(Error::MachineIdFailed(
                    "Machine ID not provided and `ip-fallback` feature is disabled".into(),
                ));
            }
        };

        if machine_id > machine_id_mask {
            return Err(Error::MachineIdFailed(
                format!("Machine ID {machine_id} is greater than the max allowed value {machine_id_mask}").into(),
            ));
        }

        if let Some(check_machine_id) = self.check_machine_id
            && !check_machine_id(machine_id)
        {
            return Err(Error::CheckMachineIdFailed);
        }

        let data_center_id_mask = ((1u64 << self.bit_len_data_center_id) - 1) as u16;
        let data_center_id = if let Some(data_center_id_fn) = self.data_center_id {
            data_center_id_fn().map_err(Error::DataCenterIdFailed)?
        } else {
            #[cfg(feature = "ip-fallback")]
            {
                if let Some((data_center_id, _)) = ip_derived_ids {
                    data_center_id & data_center_id_mask
                } else {
                    return Err(Error::NoPrivateIP);
                }
            }
            #[cfg(not(feature = "ip-fallback"))]
            {
                return Err(Error::DataCenterIdFailed(
                    "Data Center ID not provided and `ip-fallback` feature is disabled".into(),
                ));
            }
        };

        if data_center_id > data_center_id_mask {
            return Err(Error::DataCenterIdFailed(
                format!("Data Center ID {data_center_id} is greater than the max allowed value {data_center_id_mask}").into(),
            ));
        }

        if let Some(check_data_center_id) = self.check_data_center_id
            && !check_data_center_id(data_center_id)
        {
            return Err(Error::CheckDataCenterIdFailed);
        }

        let sequence_mask = (1u64 << self.bit_len_sequence) - 1;
        let node_bits = ((u64::from(data_center_id) << self.bit_len_machine_id)
            | u64::from(machine_id))
            << self.bit_len_sequence;
        // A positive epoch can leave fewer milliseconds on the signed clock
        // than fit in the wire format. Neither limit can be waited past.
        let last_time = ((1u64 << self.bit_len_time) - 1).min(i64::MAX.abs_diff(start_time));
        let shared = Arc::new(SharedSnowflake {
            state: AtomicU64::new(u64::MAX),
            start_time,
            node_bits,
            sequence_mask,
            last_id: (last_time << (63 - self.bit_len_time)) | node_bits | sequence_mask,
            bit_len_time: self.bit_len_time,
            bit_len_sequence: self.bit_len_sequence,
            bit_len_data_center_id: self.bit_len_data_center_id,
            bit_len_machine_id: self.bit_len_machine_id,
            clock_drift_strategy: self.clock_drift_strategy,
            max_clock_drift_ms: self.max_clock_drift_ms,
            clock_source: self.clock_source,
            #[cfg(feature = "std")]
            wait_timeout: self.wait_timeout,
        });

        #[cfg(feature = "tracing")]
        tracing::info!(
            machine_id,
            data_center_id,
            bit_len_time = self.bit_len_time,
            bit_len_sequence = self.bit_len_sequence,
            "snowflake generator initialized"
        );
        Ok(Snowflake(shared))
    }
}

/// Get the data center ID and machine ID from the private IP address (v4 or v6).
/// Returns a tuple (data_center_id, machine_id).
#[cfg(feature = "ip-fallback")]
fn get_ids_from_ip() -> Option<(u16, u16)> {
    let interfaces = pnet_datalink::interfaces();
    ids_from_addresses(
        interfaces
            .iter()
            .filter(|iface| iface.is_up() && !iface.is_loopback())
            .flat_map(|iface| iface.ips.iter().map(|network| network.ip())),
    )
}

#[cfg(feature = "ip-fallback")]
fn ids_from_addresses(addresses: impl IntoIterator<Item = std::net::IpAddr>) -> Option<(u16, u16)> {
    use std::net::IpAddr;

    // Remember the first IPv6 candidate while looking for a preferred IPv4
    // address. Both choices come from one snapshot of the interfaces.
    let mut fallback = None;
    for address in addresses {
        match address {
            IpAddr::V4(ip) if ip.is_private() => {
                let [_, _, dc, machine] = ip.octets();
                return Some((u16::from(dc), u16::from(machine)));
            }
            IpAddr::V6(ip)
                if fallback.is_none() && (ip.is_unique_local() || ip.is_unicast_link_local()) =>
            {
                let segments = ip.segments();
                fallback = Some((segments[6], segments[7]));
            }
            _ => {}
        }
    }
    fallback
}

#[cfg(all(test, feature = "ip-fallback"))]
#[test]
fn node_selection_prefers_private_ipv4_then_first_local_ipv6() {
    let select =
        |addresses: &[&str]| ids_from_addresses(addresses.iter().map(|s| s.parse().unwrap()));
    assert_eq!(select(&["2001:db8::1", "192.0.2.1", "172.32.0.1"]), None);
    assert_eq!(
        select(&["fd00::abcd:1234", "fe80::2:3"]),
        Some((0xabcd, 0x1234))
    );
    assert_eq!(select(&["fe80::2:3"]), Some((2, 3)));
    assert_eq!(
        select(&["fe80::2:3", "172.16.4.5", "10.0.6.7"]),
        Some((4, 5))
    );
}
