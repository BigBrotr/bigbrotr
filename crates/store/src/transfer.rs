//! The monthly transfer (docs/spec/flow.md#transfer): `transfer_per_month` counts every byte received, live
//! included, per calendar month in UTC, and gives history a quota per day and live a part of the day. The quota of the
//! day comes by the half hour: when history has used what came so far, the governor sets the credit to 0 until the next
//! part. Collect chooses which relays are live from the part of live (docs/spec/flow.md#live-cap). The governor keeps the
//! count of the month in its row, so a restart keeps the bytes used.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::calendar::{self, Month};

const DAY_SECONDS: u64 = 86_400;
/// The quota of a day comes in one part each half hour (start value), so a backlog of history cannot use at 00:00 UTC what
/// the hourly revisits of the day need (docs/spec/flow.md#transfer).
const PART_SECONDS: u64 = 1_800;
const PARTS: u64 = DAY_SECONDS / PART_SECONDS;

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
    /// Of `used`: what the census said last that it received in the month (`with_census`).
    #[serde(default)]
    pub census: u64,
}

impl MonthCount {
    /// The count of a new installation, or of a row with no count, at the time `at`.
    pub fn start(at: SystemTime) -> MonthCount {
        MonthCount {
            day: day_of(at),
            ..MonthCount::default()
        }
    }

    /// The count that a role left in the `transfer` of its row, or a new one.
    pub fn kept(transfer: Option<&serde_json::Value>, at: SystemTime) -> MonthCount {
        transfer
            .and_then(|t| MonthCount::deserialize(t).ok())
            .unwrap_or_else(|| MonthCount::start(at))
    }

    /// The count with that of the census in the same month: a process of its own, which counts what it receives in its
    /// own row. One that says less than before, as after a restore, adds nothing until it says more.
    pub fn with_census(self, census: MonthCount) -> MonthCount {
        if Month::of_day(census.day) != Month::of_day(self.day) {
            return self;
        }
        let bytes = census.used.max(self.census);
        MonthCount {
            used: self.used.saturating_add(bytes - self.census),
            census: bytes,
            ..self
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
        let is_same_month = Month::of_day(day) == Month::of_day(self.day);
        MonthCount {
            day,
            used: if is_same_month { self.used } else { 0 },
            census: if is_same_month { self.census } else { 0 },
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

    /// What has come of the quota of the day when `parts` parts have started.
    fn of_parts(&self, cap: u64, parts: u64) -> u64 {
        let come = u128::from(self.quota(cap)) * u128::from(parts) / u128::from(PARTS);
        u64::try_from(come).unwrap_or(u64::MAX)
    }

    /// What has come of the quota of the day at `at`: a part at the start of each half hour. What history leaves of one
    /// stays for the rest of the day.
    pub fn come(&self, cap: u64, at: SystemTime) -> u64 {
        self.of_parts(cap, parts_started(at))
    }

    /// History has used what has come of the quota, and waits for the next part. A cap of 0 is no limit.
    pub fn waits(&self, cap: u64, at: SystemTime) -> bool {
        cap > 0 && self.history_today >= self.come(cap, at)
    }

    /// The second, since 1970-01-01, at which history that waits at `at` goes on: the next part of this day that gives it
    /// something, else the start of the day of `next_quota`.
    pub fn goes_on(&self, cap: u64, at: SystemTime) -> Option<u64> {
        let part = (parts_started(at)..PARTS)
            .find(|started| self.history_today < self.of_parts(cap, started + 1));
        match part {
            Some(started) => Some(self.day * DAY_SECONDS + started * PART_SECONDS),
            None => Some(self.next_quota(cap)? * DAY_SECONDS),
        }
    }

    /// No part of this day gives history something more, and the next day is not the next part: history is stopped. A wait
    /// inside a day is no stop, also one of some parts, which what comes after the end of a part can use up.
    pub fn stops(&self, cap: u64, at: SystemTime) -> bool {
        let next = self.day * DAY_SECONDS + parts_started(at) * PART_SECONDS;
        let tomorrow = (self.day + 1) * DAY_SECONDS;
        let is_later = |on| on > next && on >= tomorrow;
        self.waits(cap, at) && self.goes_on(cap, at).is_none_or(is_later)
    }
}

/// A month that used `used` bytes has none left of `cap`.
pub fn is_used(used: u64, cap: u64) -> bool {
    used >= cap - cap / OF_LIVE
}

fn day_of(at: SystemTime) -> u64 {
    seconds_of(at) / DAY_SECONDS
}

/// The parts of its day that have started at `at`.
fn parts_started(at: SystemTime) -> u64 {
    seconds_of(at) % DAY_SECONDS / PART_SECONDS + 1
}

fn seconds_of(at: SystemTime) -> u64 {
    at.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
