//! The monthly transfer (docs/spec/flow.md#transfer): `transfer_per_month` counts every byte received, live
//! included, per calendar month in UTC, and gives history a quota per day. When the day's quota is used, the governor
//! sets the credit to 0 until 00:00 UTC; live is never cut. The governor keeps the count of the month in its row, so
//! a restart keeps the bytes used.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

const DAY_SECONDS: u64 = 86_400;

/// The history quota of one day: (cap − bytes used this month) ÷ days left, today included, − live bytes of the last
/// 24 h. The expected live traffic of the rest of the month is the live of the last day times the days left, so this
/// is (cap − used − expected live) ÷ days left. 0: history waits for the next day.
pub fn day_quota(cap: u64, used: u64, live_last_day: u64, days_left: u64) -> u64 {
    (cap.saturating_sub(used) / days_left.max(1)).saturating_sub(live_last_day)
}

/// The bytes the sockets receive since the last governor tick: live, and history with audit (the credit stops both).
/// Clones share the counters.
#[derive(Clone, Debug, Default)]
pub struct Received(Arc<[AtomicU64; 2]>);

impl Received {
    pub fn live(&self, bytes: u64) {
        self.0[0].fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn history(&self, bytes: u64) {
        self.0[1].fetch_add(bytes, Ordering::Relaxed);
    }

    /// The live and history bytes since the last call.
    pub(crate) fn take(&self) -> (u64, u64) {
        (
            self.0[0].swap(0, Ordering::Relaxed),
            self.0[1].swap(0, Ordering::Relaxed),
        )
    }
}

/// The count of the month at one UTC day, the `transfer` object of the `stages` document of the `governor` row. The
/// quota of the day follows from it and the cap, so a cap changed by a restart applies at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Month {
    /// The UTC day of the count, in days since 1970-01-01.
    pub day: u64,
    /// Bytes received in the month of `day`, live and history, `day` included.
    pub used: u64,
    pub live_today: u64,
    pub history_today: u64,
    /// Live bytes of the day before `day`; 0 when nothing was counted that day.
    pub live_last_day: u64,
}

impl Month {
    /// The count of a new installation, or of a row with no count, at the time `at`.
    pub fn start(at: SystemTime) -> Month {
        Month {
            day: day_of(at),
            ..Month::default()
        }
    }

    /// The count at the time `at`: on a new UTC day the day counts start from 0, on a new month the month count too.
    /// A time before `day` (a clock set back) keeps the day.
    pub fn at(self, at: SystemTime) -> Month {
        let day = day_of(at);
        if day <= self.day {
            return self;
        }
        Month {
            day,
            used: if month_of(day) == month_of(self.day) {
                self.used
            } else {
                0
            },
            live_today: 0,
            history_today: 0,
            live_last_day: if day == self.day + 1 {
                self.live_today
            } else {
                0
            },
        }
    }

    /// The count after `live` and `history` more bytes.
    pub fn add(self, live: u64, history: u64) -> Month {
        Month {
            used: self.used.saturating_add(live).saturating_add(history),
            live_today: self.live_today.saturating_add(live),
            history_today: self.history_today.saturating_add(history),
            ..self
        }
    }

    /// The history quota of `day` under `cap`: from the bytes used before that day.
    pub fn quota(&self, cap: u64) -> u64 {
        let (y, m, d) = civil(self.day);
        let before = self
            .used
            .saturating_sub(self.live_today)
            .saturating_sub(self.history_today);
        day_quota(cap, before, self.live_last_day, days_in_month(y, m) - d + 1)
    }

    /// History has used the quota of the day. A cap of 0 is no limit.
    pub fn spent(&self, cap: u64) -> bool {
        cap > 0 && self.history_today >= self.quota(cap)
    }
}

fn day_of(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / DAY_SECONDS)
}

fn month_of(day: u64) -> (u64, u64) {
    let (y, m, _) = civil(day);
    (y, m)
}

/// Year, month and day of `days` since 1970-01-01, proleptic Gregorian (the `civil_from_days` algorithm of
/// H. Hinnant, "chrono-Compatible Low-Level Date Algorithms").
fn civil(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + u64::from(m <= 2);
    (y, m, d)
}

fn days_in_month(y: u64, m: u64) -> u64 {
    match m {
        2 if (y.is_multiple_of(4) && !y.is_multiple_of(100)) || y.is_multiple_of(400) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::{civil, days_in_month};

    // Property: the day number gives the UTC calendar date, and each month its length, leap years included.
    // Source of truth: the dates of `date -u -d @<seconds>` for the day numbers below (seconds / 86,400), and the
    // Gregorian leap rule (2000 leap, 2100 not).
    #[test]
    fn calendar() {
        let cases = [
            (0, (1970, 1, 1)),
            (59, (1970, 3, 1)),
            (10_957, (2000, 1, 1)),
            (11_016, (2000, 2, 29)),
            (20_513, (2026, 3, 1)),
            (20_800, (2026, 12, 13)),
            (47_541, (2100, 3, 1)),
        ];
        for (day, want) in cases {
            assert_eq!(civil(day), want, "day {day}");
        }
        let lengths = [
            ((2026, 2), 28),
            ((2028, 2), 29),
            ((2000, 2), 29),
            ((2100, 2), 28),
            ((2026, 4), 30),
            ((2026, 12), 31),
        ];
        for ((y, m), want) in lengths {
            assert_eq!(days_in_month(y, m), want, "{y}-{m}");
        }
    }
}
