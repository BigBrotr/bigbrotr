//! What one process asked of its relays and how the relays refused, for the day counters of the per-relay status row
//! (docs/spec/collect.md#limits, the refusal measure). A count goes in where the request goes out and where the refusal
//! is read; the role takes all of them at each 10 s tick and writes them in one statement. So a request costs no
//! message and no statement, and a process that dies loses the counts since its last tick.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::RelayId;
use crate::refusal::Refusal;

const DAY_MS: i64 = 86_400_000;

/// The counts of one relay in one UTC day.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Asked {
    /// Days since 1970-01-01.
    pub day: i64,
    /// Every `REQ`, `COUNT`, `NEG-OPEN` and request by ids that went out.
    pub requests: u32,
    /// The refusals by `Refusal::key`.
    pub refusals: BTreeMap<&'static str, u32>,
}

impl Asked {
    /// Adds `more`. The row holds one day, so the counts of an earlier day than the newest go nowhere.
    fn add(&mut self, more: Asked) {
        if more.day < self.day {
            return;
        }
        if more.day > self.day {
            *self = more;
            return;
        }
        self.requests = self.requests.saturating_add(more.requests);
        for (answer, n) in more.refusals {
            let sum = self.refusals.entry(answer).or_default();
            *sum = sum.saturating_add(n);
        }
    }
}

/// The counts of every relay since the last `take`. A clone is the same table.
#[derive(Clone, Debug, Default)]
pub struct Asks(Arc<Mutex<HashMap<RelayId, Asked>>>);

impl Asks {
    /// One request to `relay` went out at `unix_ms`.
    pub fn request(&self, relay: RelayId, unix_ms: i64) {
        self.add(relay, unix_ms, 1, BTreeMap::new());
    }

    /// `relay` refused with `refusal` at `unix_ms`.
    pub fn refusal(&self, relay: RelayId, unix_ms: i64, refusal: Refusal) {
        self.add(relay, unix_ms, 0, BTreeMap::from([(refusal.key(), 1)]));
    }

    fn add(
        &self,
        relay: RelayId,
        unix_ms: i64,
        requests: u32,
        refusals: BTreeMap<&'static str, u32>,
    ) {
        let more = Asked {
            day: unix_ms.div_euclid(DAY_MS),
            requests,
            refusals,
        };
        self.give_back(HashMap::from([(relay, more)]));
    }

    /// The counts, which start again from nothing.
    pub fn take(&self) -> HashMap<RelayId, Asked> {
        std::mem::take(&mut *self.lock())
    }

    /// Adds `counts` that a `take` gave and that were not written.
    pub fn give_back(&self, counts: HashMap<RelayId, Asked>) {
        let mut all = self.lock();
        for (relay, more) in counts {
            all.entry(relay).or_default().add(more);
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<RelayId, Asked>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The counts of a day add up over a write that failed, the newest UTC day of a relay wins, whichever comes
    /// first, and a `take` leaves nothing. Source of truth: the calls, counted by hand (1,700,006,400 s is
    /// 2023-11-15T00:00:00Z).
    #[test]
    fn counts_of_the_newest_day() {
        let midnight_ms = 1_700_006_400_000;
        let (a, b) = (RelayId(1), RelayId(2));
        let asks = Asks::default();
        asks.request(a, midnight_ms - 1);
        asks.request(b, midnight_ms - 1);
        asks.refusal(b, midnight_ms - 1, Refusal::Http(429));
        let failed = asks.take();
        assert_eq!(asks.take(), HashMap::new());
        asks.request(a, midnight_ms);
        asks.request(b, midnight_ms - 1);
        asks.refusal(b, midnight_ms - 1, Refusal::Http(429));
        asks.refusal(b, midnight_ms - 1, Refusal::ClosedRateLimited);
        asks.give_back(failed);
        let day = midnight_ms / DAY_MS;
        let asked = |day, requests, refusals: &[(&'static str, u32)]| Asked {
            day,
            requests,
            refusals: refusals.iter().copied().collect(),
        };
        let want = [
            (a, asked(day, 1, &[])),
            (b, asked(day - 1, 2, &[("429", 2), ("rate-limited", 1)])),
        ];
        assert_eq!(asks.take(), HashMap::from(want));
    }
}
