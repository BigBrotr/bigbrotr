//! The ids held elsewhere that a spot check asks (docs/spec/collect.md#held-elsewhere), from pools in RAM that are read
//! once for every relay: of each month the 50 most replicated ids of each day, and of the last days, which every revisit
//! asks, the 100 most replicated ids of each hour. So a check reads no more of the record than which of its candidates
//! the relay gave. A stretch that the pools have no 20 ids for reads its own ones (`Elsewhere::read_on`): a short one, one
//! of a relay that has the most replicated ids itself, and one of the last days whose ids came after its pools were read.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use bigbrotr_core::time::Partition;
use bigbrotr_core::{Access, EventId, RelayId, Window};
use bigbrotr_store::Store;
use bigbrotr_store::coverage::Held;

use super::scheduler::samples::{self, Known, SAMPLE};
use super::spot::Stretch;

const HOUR_S: u64 = 3_600;
const DAY_S: u64 = 86_400;
/// A stretch that starts in these last days takes the pools of its hours: the 48 h of a revisit, and a day more for one
/// that waits.
const RECENT_S: u64 = 3 * DAY_S;
/// The longest stretch of the last days that reads its own ids.
const OWN_RECENT_S: u64 = HOUR_S;
/// The longest older one: only its relay walks it, so a pool of its hours would serve no other.
const OWN_S: u64 = 2 * DAY_S;
/// The ids of one hour of the last days: 48 B each, so 0.35 MB.
const AN_HOUR: usize = 100;
/// The ids of one day of a month: 6 MB for 85 full months.
const A_DAY: usize = 50;
/// The ids of the one partition before 2020, or from 2040: those of the days of a month.
const A_MONTH: usize = 31 * A_DAY;
/// A pool is read again after this time, so that no relay learns the ids that it is asked by.
const KEPT_MS: i64 = 86_400_000;
/// A pool with less than half of its ids: the record can hold more of its time since. That time holds little, so its
/// read is small.
const KEPT_THIN_MS: i64 = 3_600_000;

/// The pools of the months and of the hours that a check asked for.
pub(super) struct Elsewhere {
    store: Arc<Store>,
    seed: u64,
    months: HashMap<Partition, Pool>,
    /// By the number of the hour since 1970, UTC.
    hours: BTreeMap<u64, Pool>,
}

struct Pool {
    ids: Vec<Held>,
    /// At its read the record held more ids of its time than these: a day of it has as many as a pool takes.
    cut: bool,
    until_ms: i64,
}

impl Pool {
    /// The pool read at `now_ms` with at most `most` ids for each `every_s` seconds; `full`: the ids of a full one.
    fn new(ids: Vec<Held>, (most, every_s): (usize, u64), full: usize, now_ms: i64) -> Pool {
        let mut of: HashMap<u64, usize> = HashMap::new();
        for held in &ids {
            *of.entry(held.created_at / every_s).or_default() += 1;
        }
        let kept = if ids.len() < full / 2 {
            KEPT_THIN_MS
        } else {
            KEPT_MS
        };
        Pool {
            cut: of.into_values().any(|n| n >= most),
            until_ms: now_ms.saturating_add(kept),
            ids,
        }
    }

    /// Its time is over, or the clock was set back.
    fn old(&self, now_ms: i64) -> bool {
        self.until_ms <= now_ms || self.until_ms > now_ms.saturating_add(KEPT_MS)
    }
}

/// What a check asks of a session.
struct Asks<'a, F> {
    relay: RelayId,
    stretch: &'a Stretch,
    /// The session named the id since: a wanted one whose body another relay gave.
    claimed: F,
    seed: u64,
}

impl<F: Fn(&EventId) -> bool> Asks<'_, F> {
    /// Leaves in `held` the ids that the session says the relay does not have.
    fn absent(&self, held: &mut Vec<Held>) {
        self.stretch.absent(held);
        held.retain(|h| !(self.claimed)(&h.id));
    }
}

/// `window` starts in the last days before `now_ms`.
fn recent(window: Window, now_ms: i64) -> bool {
    let now = u64::try_from(now_ms / 1_000).unwrap_or(0);
    window.t_from >= now.saturating_sub(RECENT_S)
}

impl Elsewhere {
    /// `seed`: one that no relay can guess.
    pub(super) fn new(store: Arc<Store>, seed: u64) -> Elsewhere {
        Elsewhere {
            store,
            seed,
            months: HashMap::new(),
            hours: BTreeMap::new(),
        }
    }

    /// At most `SAMPLE` ids of each month of `window`, or of all of it when it starts in the last days, that other relays
    /// gave and `relay` did not, the most replicated first, none of them named by the session (`claimed`,
    /// `Stretch::absent`).
    pub(super) async fn sample(
        &mut self,
        relay: RelayId,
        (stretch, window): (&Stretch, Window),
        claimed: impl Fn(&EventId) -> bool,
        (seed, now_ms): (u64, i64),
    ) -> Result<Vec<Known>, bigbrotr_store::Error> {
        /// The candidates of one sample, and those that its relay did not give. `cut`: the record can hold more.
        struct Of {
            window: Window,
            cut: bool,
            left: VecDeque<Known>,
            sample: Vec<Known>,
        }
        let asks = Asks {
            relay,
            stretch,
            claimed,
            seed,
        };
        let recent = recent(window, now_ms);
        let own = if recent { OWN_RECENT_S } else { OWN_S };
        if window.t_to.saturating_sub(window.t_from) <= own {
            let held = self.near(&asks, window).await?;
            let mut ids = samples::elsewhere(&held, window, seed);
            ids.truncate(SAMPLE);
            return Ok(ids);
        }
        let mut pools: Vec<(Window, Vec<Held>, bool)> = Vec::new();
        if recent {
            // The record can hold more of these hours than at the read of their pools, also when it held little then: at
            // the first start, or after a stop.
            let ids = self.hours(window, now_ms).await?;
            pools.push((window, ids, true));
        } else {
            for month in window.months() {
                let (ids, cut) = self.month(month, now_ms).await?;
                let seconds = month.seconds();
                let of = Window {
                    t_from: window.t_from.max(*seconds.start()),
                    t_to: window.t_to.min(seconds.end().saturating_add(1)),
                };
                pools.push((of, ids, cut));
            }
        }
        let of = |(window, mut held, cut): (Window, Vec<Held>, bool)| {
            held.retain(|h| window.contains(h.created_at));
            asks.absent(&mut held);
            Of {
                window,
                cut,
                left: samples::elsewhere(&held, window, seed).into(),
                sample: Vec::new(),
            }
        };
        let mut samples: Vec<Of> = pools.into_iter().map(of).collect();
        // A relay that holds most of the archive gave most of the candidates: each round asks twice as many.
        let mut most = 2 * SAMPLE;
        loop {
            let mut asked = Vec::new();
            for (n, m) in samples.iter_mut().enumerate() {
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
                if samples[n].sample.len() < SAMPLE && !given.contains(&k.id) {
                    samples[n].sample.push(k);
                }
            }
            most = most.saturating_mul(2);
        }
        for of in samples.iter_mut().filter(|of| of.cut) {
            self.read_on(&asks, of.window, &mut of.sample).await?;
        }
        Ok(samples.into_iter().flat_map(|m| m.sample).collect())
    }

    /// Fills `sample` up to `SAMPLE` with the ids of the seconds of `window`: of its newest hour, then of twice as long
    /// below it, until it is full or all of the window is read. A relay that has the most replicated ids of each hour or
    /// day is asked the others.
    async fn read_on(
        &self,
        asks: &Asks<'_, impl Fn(&EventId) -> bool>,
        window: Window,
        sample: &mut Vec<Known>,
    ) -> Result<(), bigbrotr_store::Error> {
        let (mut t_to, mut length) = (window.t_to, HOUR_S);
        while sample.len() < SAMPLE && t_to > window.t_from {
            let t_from = t_to.saturating_sub(length).max(window.t_from);
            let part = Window { t_from, t_to };
            let mut held = self.near(asks, part).await?;
            held.retain(|h| sample.iter().all(|k| k.id != h.id));
            let more = samples::elsewhere(&held, part, asks.seed).into_iter();
            sample.extend(more.take(SAMPLE - sample.len()));
            (t_to, length) = (t_from, length.saturating_mul(2));
        }
        Ok(())
    }

    /// At least `SAMPLE` ids of the seconds of `window`, or all. The store cuts its answer at a limit, the most replicated
    /// first, before the ids that the session itself named leave it: those are popular ids most of all, so each read asks
    /// for as many more, and for more again while fewer than a sample are left of a cut answer.
    async fn near(
        &self,
        asks: &Asks<'_, impl Fn(&EventId) -> bool>,
        window: Window,
    ) -> Result<Vec<Held>, bigbrotr_store::Error> {
        let mut limit = (asks.stretch.named.within(window)).saturating_add(SAMPLE);
        loop {
            let most = u32::try_from(limit).unwrap_or(u32::MAX);
            let read = self
                .store
                .held_elsewhere(asks.relay, window, most, asks.seed);
            let mut held = read.await?;
            let whole = held.len() < limit;
            asks.absent(&mut held);
            if whole || held.len() >= SAMPLE {
                return Ok(held);
            }
            limit = limit.saturating_mul(4);
        }
    }

    /// The ids of the hours of `window`. Those with no pool are read, each run of them with one statement: at the first
    /// check two days, then one hour each hour, whatever the number of relays. A check asks only ids that are 1 h old, so
    /// each hour that it reads is over.
    async fn hours(
        &mut self,
        window: Window,
        now_ms: i64,
    ) -> Result<Vec<Held>, bigbrotr_store::Error> {
        let now = u64::try_from(now_ms / 1_000).unwrap_or(0);
        let bottom = now.saturating_sub(RECENT_S) / HOUR_S;
        self.hours.retain(|h, p| *h >= bottom && !p.old(now_ms));
        let end = window.t_to.div_ceil(HOUR_S);
        let mut from = window.t_from / HOUR_S;
        while from < end {
            let to = (from..end)
                .find(|h| self.hours.contains_key(h))
                .unwrap_or(end);
            if from < to {
                let read = Window {
                    t_from: from * HOUR_S,
                    t_to: to * HOUR_S,
                };
                let ids = self.store.most_held(read, (AN_HOUR, HOUR_S), self.seed);
                let mut of: BTreeMap<u64, Vec<Held>> = (from..to).map(|h| (h, vec![])).collect();
                for held in ids.await? {
                    of.entry(held.created_at / HOUR_S).or_default().push(held);
                }
                let pools = of
                    .into_iter()
                    .map(|(h, ids)| (h, Pool::new(ids, (AN_HOUR, HOUR_S), AN_HOUR, now_ms)));
                self.hours.extend(pools);
            }
            from = to + 1;
        }
        let of = self.hours.range(window.t_from / HOUR_S..end);
        Ok(of.flat_map(|(_, p)| p.ids.iter().copied()).collect())
    }

    /// The ids of the pool of `month`, read when it is too old, and whether the record holds more of one of its days.
    async fn month(
        &mut self,
        month: Partition,
        now_ms: i64,
    ) -> Result<(Vec<Held>, bool), bigbrotr_store::Error> {
        if self.months.get(&month).is_none_or(|p| p.old(now_ms)) {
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
            self.months
                .insert(month, Pool::new(ids, part, A_MONTH, now_ms));
        }
        let pool = self.months.get(&month);
        Ok(pool.map_or((Vec::new(), false), |p| (p.ids.clone(), p.cut)))
    }
}
