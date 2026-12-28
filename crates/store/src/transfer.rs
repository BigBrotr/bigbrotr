//! The monthly transfer (docs/spec/flow.md#transfer): `transfer_per_month` counts every byte received, live
//! included, per calendar month in UTC, and gives history a quota per day and live a part of the day. When the day's
//! quota is used, the governor sets the credit to 0 until 00:00 UTC; collect chooses which relays are live from the part
//! of live (docs/spec/flow.md#live-cap). The governor keeps the count of the month in its row, so a restart keeps the
//! bytes used.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::calendar::{self, Month};

const DAY_SECONDS: u64 = 86_400;

/// History plans with the cap less one part in this many (start value): the room for a day on which live takes more than
/// on the day before.
const OF_HISTORY: u64 = 100;
/// Live plans with the cap less one part in this many, and stops there (start value): what still comes until every socket
/// is closed.
const OF_LIVE: u64 = 1_000;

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
pub struct MonthCount {
    /// The UTC day of the count, in days since 1970-01-01.
    pub day: u64,
    /// Bytes received in the month of `day`, live and history, `day` included.
    pub used: u64,
    pub live_today: u64,
    pub history_today: u64,
    /// Live bytes of the day before `day`; 0 when nothing was counted that day.
    pub live_last_day: u64,
}

impl MonthCount {
    /// The count of a new installation, or of a row with no count, at the time `at`.
    pub fn start(at: SystemTime) -> MonthCount {
        MonthCount {
            day: day_of(at),
            ..MonthCount::default()
        }
    }

    /// The count at the time `at`: on a new UTC day the day counts start from 0, on a new month the month count too.
    /// A time before `day` (a clock set back) keeps the day.
    pub fn at(self, at: SystemTime) -> MonthCount {
        self.on(day_of(at))
    }

    fn on(self, day: u64) -> MonthCount {
        if day <= self.day {
            return self;
        }
        MonthCount {
            day,
            used: if Month::of_day(day) == Month::of_day(self.day) {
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
    pub fn add(self, live: u64, history: u64) -> MonthCount {
        MonthCount {
            used: self.used.saturating_add(live).saturating_add(history),
            live_today: self.live_today.saturating_add(live),
            history_today: self.history_today.saturating_add(history),
            ..self
        }
    }

    /// The bytes of a day that live and history can take from `at` to the end of the month so that the month stays under
    /// `cap`. 0: the cap is used.
    pub fn day_part(&self, cap: u64, at: SystemTime) -> u64 {
        let left = (cap - cap / OF_LIVE).saturating_sub(self.used);
        let end = Month::of_day(self.day).next().start_s();
        let seconds = end.saturating_sub(seconds_of(at)).max(1);
        let day = u128::from(left) * u128::from(DAY_SECONDS) / u128::from(seconds);
        u64::try_from(day).unwrap_or(u64::MAX)
    }

    /// `cap` has no bytes left for the rest of the month: collect holds no live socket until the next one.
    pub fn is_used(&self, cap: u64) -> bool {
        is_used(self.used, cap)
    }

    /// The history quota of `day` under `cap`: from the bytes used before that day, and never more than the month has
    /// left now, so history waits too when the cap is used.
    pub fn quota(&self, cap: u64) -> u64 {
        let (y, m, d) = calendar::civil(self.day);
        let before = self
            .used
            .saturating_sub(self.live_today)
            .saturating_sub(self.history_today);
        let day = day_quota(
            cap - cap / OF_HISTORY,
            before,
            self.live_last_day,
            calendar::days_in_month(y, m) - d + 1,
        );
        let left = (cap - cap / OF_LIVE).saturating_sub(self.used);
        day.min(self.history_today.saturating_add(left))
    }

    /// The next UTC day, in days since 1970-01-01, that starts with a history quota under `cap` when live goes on as on
    /// the larger of its last two days: the next day, else the first day of the next month. `None`: live alone takes
    /// what a day of that month gives.
    pub fn next_quota(&self, cap: u64) -> Option<u64> {
        let live = self.live_today.max(self.live_last_day);
        let end = MonthCount {
            used: self.used.saturating_add(live - self.live_today),
            live_today: live,
            ..*self
        };
        let month = MonthCount {
            day: Month::of_day(self.day).next().start_s() / DAY_SECONDS,
            live_last_day: live,
            ..MonthCount::default()
        };
        [end.on(self.day + 1), month]
            .into_iter()
            .find(|count| count.quota(cap) > 0)
            .map(|count| count.day)
    }

    /// History has used the quota of the day. A cap of 0 is no limit.
    pub fn spent(&self, cap: u64) -> bool {
        cap > 0 && self.history_today >= self.quota(cap)
    }
}

/// A month that used `used` bytes has none left of `cap`.
pub fn is_used(used: u64, cap: u64) -> bool {
    used >= cap - cap / OF_LIVE
}

fn day_of(at: SystemTime) -> u64 {
    seconds_of(at) / DAY_SECONDS
}

fn seconds_of(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
