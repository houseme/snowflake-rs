// Copyright 2022 houseme
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// http://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or http://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

//! Time source abstraction supporting both `std` and `no_std` environments.

#[cfg(feature = "std")]
use std::time::SystemTime;

/// Get current time in milliseconds since Unix epoch (std version).
#[cfg(feature = "std")]
pub(crate) fn current_millis() -> i64 {
    unix_millis(SystemTime::now())
}

#[cfg(feature = "std")]
fn unix_millis(time: SystemTime) -> i64 {
    // Truncate fractional milliseconds toward zero on both sides of the
    // epoch. Even Duration::MAX in milliseconds fits in i128.
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_millis()).unwrap_or(i64::MAX),
        Err(e) => i64::try_from(-(e.duration().as_millis() as i128)).unwrap_or(i64::MIN),
    }
}

#[cfg(all(test, feature = "std", not(loom)))]
#[test]
fn system_time_truncates_submillisecond_fractions_toward_zero() {
    use std::time::Duration;
    let epoch = SystemTime::UNIX_EPOCH;
    assert_eq!(unix_millis(epoch), 0);
    for micros in [999, 1_000, 1_999, 1_234_567] {
        let d = Duration::from_micros(micros);
        let ms = (micros / 1_000) as i64;
        assert_eq!(unix_millis(epoch + d), ms);
        assert_eq!(unix_millis(epoch - d), -ms);
    }
}

// --- no_std time source ---

#[cfg(not(feature = "std"))]
use core::sync::atomic::{AtomicI64, Ordering};

/// Global time source for no_std environments.
///
/// Must be set via [`set_time_source`] before generating IDs unless a
/// per-generator clock is supplied with [`crate::Builder::clock_source`].
#[cfg(not(feature = "std"))]
static NO_STD_TIME_SOURCE: AtomicI64 = AtomicI64::new(0);

/// Get current time in milliseconds (no_std version).
///
/// Returns the value last set via [`set_time_source`].
#[cfg(not(feature = "std"))]
pub(crate) fn current_millis() -> i64 {
    NO_STD_TIME_SOURCE.load(Ordering::Relaxed)
}

/// Set the time source for no_std environments.
///
/// Must be called periodically (e.g., from a timer interrupt or RTC read)
/// with the current time in milliseconds since Unix epoch.
///
/// # Example
///
/// ```rust,ignore
/// // In a timer interrupt handler or main loop:
/// snowflake_me::set_time_source(get_rtc_millis());
/// ```
#[cfg(not(feature = "std"))]
pub fn set_time_source(millis: i64) {
    NO_STD_TIME_SOURCE.store(millis, Ordering::Relaxed);
}
