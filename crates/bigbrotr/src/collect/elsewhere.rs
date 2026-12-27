//! The ids held elsewhere that the spot check of a long stretch asks (docs/spec/collect.md#spot-checks): of each month
//! the 50 most replicated ids of each day, read once for every relay and kept in RAM. So a check reads no more of the
//! record than which of its candidates the relay gave. A stretch of two days or less reads its own ids: the pool would
//! be too thin.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use bigbrotr_core::time::Partition;
use bigbrotr_core::{Access, EventId, RelayId, Window};
use bigbrotr_store::Store;
use bigbrotr_store::coverage::Held;

use super::scheduler::samples::{self, Known, SAMPLE};
use super::spot::Stretch;

const DAY_S: u64 = 86_400;
/// The longest stretch that reads its own ids: the recent window of a revisit.
pub(super) const OWN_S: u64 = 2 * DAY_S;
/// The ids of one day: 48 B each, so 6 MB for 85 full months.
const A_DAY: usize = 50;
/// The ids of the one partition before 2020, or from 2040: those of the days of a month.
const A_MONTH: usize = 31 * A_DAY;
/// A pool is read again after this time, so that no relay learns the ids that it is asked by.
const KEPT_MS: i64 = 86_400_000;
/// A pool with less than half of its ids: the record can hold more of the month since. The month is small, so its read
/// is.
const KEPT_THIN_MS: i64 = 3_600_000;

/// The pools of the months that a check asked for.
pub(super) struct Elsewhere {
    store: Arc<Store>,
    seed: u64,
    months: HashMap<Partition, Pool>,
}

struct Pool {
    ids: Vec<Held>,
    until_ms: i64,
}

impl Elsewhere {
    /// `seed`: one that no relay can guess.
    pub(super) fn new(store: Arc<Store>, seed: u64) -> Elsewhere {
        Elsewhere {
            store,
            seed,
            months: HashMap::new(),
        }
    }

    /// At most `SAMPLE` ids of each month of `window` that other relays gave and `relay` did not, none of them named by
    /// the session (`claimed`, `Stretch::absent`).
    pub(super) async fn sample(
        &mut self,
        relay: RelayId,
        (stretch, window): (&Stretch, Window),
        claimed: impl Fn(&EventId) -> bool,
        (seed, now_ms): (u64, i64),
    ) -> Result<Vec<Known>, bigbrotr_store::Error> {
        /// The candidates of one month, and those that its relay did not give.
        struct Of {
            left: VecDeque<Known>,
            sample: Vec<Known>,
        }
        let mut months = Vec::new();
        for month in window.months() {
            let mut held = self.pool(month, now_ms).await?.to_vec();
            held.retain(|h| window.contains(h.created_at));
            stretch.absent(&mut held);
            held.retain(|h| !claimed(&h.id));
            months.push(Of {
                left: samples::elsewhere(&held, window, seed).into(),
                sample: Vec::new(),
            });
        }
        // A relay that holds most of the archive gave most of the candidates: each round asks twice as many.
        let mut most = 2 * SAMPLE;
        loop {
            let mut asked = Vec::new();
            for (n, m) in months.iter_mut().enumerate() {
                if m.sample.len() < SAMPLE {
                    let take = m.left.len().min(most);
                    asked.extend(m.left.drain(..take).map(|k| (n, k)));
                }
            }
            if asked.is_empty() {
                break;
            }
            let ids: Vec<(u64, EventId)> =
                asked.iter().map(|(_, k)| (k.created_at, k.id)).collect();
            // To a session of either access: what the relay gave once is not held elsewhere alone.
            let given = (self.store)
                .given_by(relay, &ids, i64::MAX, Access::Auth)
                .await?;
            let given: HashSet<EventId> = given.into_iter().map(|(_, id, _)| id).collect();
            for (n, k) in asked {
                if months[n].sample.len() < SAMPLE && !given.contains(&k.id) {
                    months[n].sample.push(k);
                }
            }
            most = most.saturating_mul(2);
        }
        Ok(months.into_iter().flat_map(|m| m.sample).collect())
    }

    /// The pool of `month`, read when it is too old.
    async fn pool(
        &mut self,
        month: Partition,
        now_ms: i64,
    ) -> Result<&[Held], bigbrotr_store::Error> {
        let old = |p: &Pool| p.until_ms <= now_ms || p.until_ms > now_ms.saturating_add(KEPT_MS);
        if self.months.get(&month).is_none_or(old) {
            let seconds = month.seconds();
            let window = Window {
                t_from: *seconds.start(),
                t_to: seconds.end().saturating_add(1),
            };
            let calendar = month != Partition::BEFORE_2020 && month != Partition::FROM_2040;
            let part = if calendar {
                (A_DAY, DAY_S)
            } else {
                (A_MONTH, u64::MAX)
            };
            let ids = self.store.most_held(window, part, self.seed).await?;
            let thin = ids.len() < A_MONTH / 2;
            let kept = if thin { KEPT_THIN_MS } else { KEPT_MS };
            let until_ms = now_ms.saturating_add(kept);
            self.months.insert(month, Pool { ids, until_ms });
        }
        Ok(self.months.get(&month).map_or(&[], |p| &p.ids))
    }
}
