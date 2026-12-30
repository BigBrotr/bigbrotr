//! The clock of the binary: today in UTC, and a system time as Unix milliseconds or seconds. The calendar and the time
//! values of the reads are in `core::time`.

use std::time::{SystemTime, UNIX_EPOCH};

use bigbrotr_core::clock;
pub(crate) use bigbrotr_core::time::Date;
pub(crate) use bigbrotr_core::unix_ms;

/// `t` in Unix seconds; a time before 1970 is 0.
pub(crate) fn unix_s(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The system clock in Unix milliseconds: the clock of collect, of which W is a time.
pub(crate) fn now_ms() -> i64 {
    unix_ms(clock::now())
}

/// Today in UTC, from the system clock.
pub(crate) fn today() -> Date {
    let secs = unix_s(clock::now());
    Date::from_days(i64::try_from(secs / 86_400).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Property: a time converts to whole Unix seconds, and a time before 1970 to 0. Source of truth: the epoch
    // arithmetic, computed by hand.
    #[test]
    fn unix_times() {
        use std::time::Duration;
        let after = UNIX_EPOCH + Duration::from_millis(1_800_000_000_123);
        assert_eq!(unix_s(after), 1_800_000_000);
        let before = UNIX_EPOCH - Duration::from_millis(1_500);
        assert_eq!(unix_s(before), 0);
    }
}
