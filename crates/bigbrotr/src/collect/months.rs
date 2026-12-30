//! Of which months of the record each relay gave this installation an id, and when it gave the first
//! (docs/spec/collect.md#given-months): so a read of `sightings` for one relay that would find nothing is not made. The
//! first session that asks a whole month reads what the record holds of it, for every relay; the admission stage says
//! what comes in this process.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, MutexGuard, PoisonError};

use bigbrotr_core::time::Partition;
use bigbrotr_core::{RelayId, Window};
use bigbrotr_store::{Error, Store};

#[derive(Default)]
pub(super) struct Months {
    given: Mutex<GivenMonths>,
    /// Held by the one read of `sightings` that goes at a time.
    reads: tokio::sync::Mutex<()>,
}

impl Months {
    pub(super) fn given(&self) -> MutexGuard<'_, GivenMonths> {
        self.given.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads from the record what a session of `relay` on `window` needs to know and nobody has read.
    pub(super) async fn read(
        &self,
        store: &Store,
        relay: RelayId,
        window: Window,
    ) -> Result<(), Error> {
        if self.given().unread(relay, window).is_empty() {
            return Ok(());
        }
        let _one = self.reads.lock().await;
        // The read before this one can have had them too.
        let months = self.given().unread(relay, window);
        if !months.is_empty() {
            let rows = store.given_in(&months).await?;
            self.given().before(&months, rows);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct GivenMonths {
    /// The arrival of the first id of each month; `i64::MIN`: before the read of the month.
    first: HashMap<RelayId, BTreeMap<Partition, i64>>,
    /// The months that were read: one that is here and not in `first` has nothing of the relay.
    read: BTreeSet<Partition>,
}

impl GivenMonths {
    /// The months of `window`, whole from their first second, that no read had and of which `relay` gave nothing in this
    /// process. A read of a month for all relays costs as one for a relay with nothing in it, which reads the index of the
    /// whole month; for a part of a month it would cost more.
    fn unread(&self, relay: RelayId, window: Window) -> Vec<Partition> {
        let gave = self.first.get(&relay);
        let unread = |m: &Partition| {
            m.start() >= window.t_from
                && !self.read.contains(m)
                && !gave.is_some_and(|first| first.contains_key(m))
        };
        window.months().filter(unread).collect()
    }

    /// `rows`: what the record holds of `months`, read after the last row of an earlier process was in it.
    pub(super) fn before(
        &mut self,
        months: &[Partition],
        rows: impl IntoIterator<Item = (RelayId, Partition)>,
    ) {
        for (relay, month) in rows {
            self.first.entry(relay).or_default().insert(month, i64::MIN);
        }
        self.read.extend(months);
    }

    /// `relay` gave an id with `created_at` at `at_ms`.
    pub(super) fn gave(&mut self, relay: RelayId, created_at: u64, at_ms: i64) {
        let month = Partition::of(created_at);
        let first = self.first.entry(relay).or_default();
        let first = first.entry(month).or_insert(at_ms);
        *first = at_ms.min(*first);
    }

    /// `relay` gave no id of the months of `window` at `by_ms` or before. `false` with a month that was not read.
    pub(super) fn none(&self, relay: RelayId, window: Window, by_ms: i64) -> bool {
        let gave = self.first.get(&relay);
        let had =
            |m: &Partition| gave.is_some_and(|first| first.get(m).is_some_and(|at| *at <= by_ms));
        window.months().all(|m| self.read.contains(&m) && !had(&m))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY_S: u64 = 86_400;
    /// 2020-01-01, 2023-11-01 and 2040-01-01.
    const FIRST: u64 = 1_577_836_800;
    const NOV: u64 = 1_698_796_800;
    const LAST: u64 = 2_208_988_800;

    fn window(t_from: u64, t_to: u64) -> Window {
        Window { t_from, t_to }
    }

    // Property: `none` holds for the read months of which the relay gave nothing up to the asked arrival, and for no other:
    // the month of an id at its first and at its last second, a window that ends where the month begins, one that spans
    // it, the times before 2020 and from 2040. What the record held at the read counts at any time, and a month that no
    // read had is not known. Source of truth: the calendar, by hand.
    #[test]
    fn none_is_what_no_read_would_find() {
        let (relay, other) = (RelayId(1), RelayId(2));
        let mut months = GivenMonths::default();
        let nov = window(NOV, NOV + 30 * DAY_S);
        months.gave(relay, NOV, 50);
        months.gave(relay, NOV + 30 * DAY_S - 1, 40);
        months.gave(relay, NOV, 60);
        assert!(!months.none(other, nov, i64::MAX), "nobody read it");
        let all: Vec<Partition> = window(0, u64::MAX).months().collect();
        let but_nov: Vec<Partition> = (all.iter().copied())
            .filter(|m| *m != Partition::of(NOV))
            .collect();
        months.before(&but_nov, [(relay, Partition::BEFORE_2020)]);
        assert!(!months.none(RelayId(3), window(0, u64::MAX), i64::MAX));
        months.before(&all, [(other, Partition::of(NOV))]);

        for (by_ms, none) in [(39, true), (40, false), (i64::MAX, false)] {
            for asked in [
                nov,
                window(NOV - 90 * DAY_S, NOV + 90 * DAY_S),
                window(NOV + DAY_S, NOV + DAY_S + 1),
            ] {
                assert_eq!(months.none(relay, asked, by_ms), none, "{asked:?} {by_ms}");
            }
        }
        for beside in [
            window(FIRST, NOV),
            window(NOV + 30 * DAY_S, LAST),
            window(LAST, u64::MAX),
        ] {
            assert!(months.none(relay, beside, i64::MAX), "{beside:?}");
        }
        assert!(!months.none(relay, window(0, FIRST), i64::MIN));
        assert!(months.none(relay, window(FIRST, FIRST), i64::MAX), "empty");
        assert!(!months.none(other, nov, i64::MIN));
        assert!(months.none(RelayId(3), window(0, u64::MAX), i64::MAX));
    }

    // Property: a window asks a read of each of its months that it holds from the first second, once for all relays, and
    // not of one of which its relay gave something in this process, whose own read is made in any case. Restricted: a part
    // of a month asks none. Source of truth: the calendar, by hand.
    #[test]
    fn a_month_is_read_once_and_whole() {
        let (relay, other) = (RelayId(1), RelayId(2));
        let mut months = GivenMonths::default();
        let [oct, nov] = [NOV - 31 * DAY_S, NOV].map(Partition::of);
        let two = window(NOV - 31 * DAY_S, NOV + DAY_S);
        assert_eq!(months.unread(relay, two), [nov, oct]);
        assert_eq!(months.unread(relay, window(NOV - 1, NOV + 1)), [nov]);
        assert!(
            months
                .unread(relay, window(NOV + 1, NOV + DAY_S))
                .is_empty()
        );
        assert!(months.unread(relay, window(NOV, NOV)).is_empty());
        months.gave(relay, NOV + 5, 0);
        assert_eq!(months.unread(relay, two), [oct]);
        assert_eq!(months.unread(other, two), [nov, oct]);
        months.before(&[nov], []);
        assert_eq!(months.unread(other, two), [oct]);
        months.before(&[oct], []);
        assert!(months.unread(other, two).is_empty());
    }
}
