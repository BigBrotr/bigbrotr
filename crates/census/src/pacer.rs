//! The census learns the pace of the new connections that the path of the network carries, for both roles that dial
//! (docs/spec/collect.md#learned-pace). The rule is `core::path`; here are its inputs, the counts of both roles at each
//! 10 s tick and the probes of the canary, and its outputs, the pace of this process and the row `path_pace`, which
//! collect reads.

use std::sync::{Mutex, MutexGuard, PoisonError};

use bigbrotr_core::path::{Kept, Learner, Opens, Path, census_gap};
use bigbrotr_store::chain::Clock;
use tokio::sync::Notify;

use crate::Error;
use crate::canary::{Family, Probe};
use crate::checks::{Net, system_time};

pub(crate) struct Pacer {
    state: Mutex<State>,
    /// The dials to relays that were up fail: a probe says at once whether the path broke.
    due: Notify,
}

struct State {
    key: u32,
    collects: bool,
    learner: Learner,
    /// The counts at the last tick: those of this process and those of collect.
    before: (Opens, Opens),
}

impl Pacer {
    /// `key`: `[resources] new_connections_per_second`. `collects`: collect runs in this installation.
    pub(crate) fn new(key: u32, collects: bool) -> Pacer {
        Pacer {
            state: Mutex::new(State {
                key,
                collects,
                learner: Learner::new(key, collects, Kept::default()),
                before: Default::default(),
            }),
            due: Notify::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Goes on from what the last run learned, before the first dial.
    async fn start<R>(&self, net: &Net<R>, clock: &dyn Clock) -> Result<(), Error> {
        let kept = net.coordination.path(clock.now_ms()).await;
        let kept = kept.map_err(Error::Store)?;
        // Those of a collect that ran before.
        let opens = net.coordination.collect_opens().await;
        let opens = opens.map_err(Error::Store)?.unwrap_or_default();
        let mut state = self.state();
        state.learner = Learner::new(state.key, state.collects, kept);
        state.before = (net.table.opens(), opens);
        let pace = state.learner.pace();
        net.table.pace(census_gap(pace));
        if pace < state.key {
            tracing::info!(pace, key = state.key, "the pace is what the path carried");
        }
        Ok(())
    }

    /// Reads the counts of one tick.
    async fn tick<R>(&self, net: &Net<R>, clock: &dyn Clock) {
        // With no answer the next tick has the counts of both.
        let Ok(collect) = net.coordination.collect_opens().await else {
            return;
        };
        let own = net.table.opens();
        let (before, kept) = {
            let mut state = self.state();
            let (own_before, collect_before) = state.before;
            let collect = collect.unwrap_or(collect_before);
            state.before = (own, collect);
            let opens = own.since(own_before).plus(collect.since(collect_before));
            let before = state.learner.kept();
            if state.learner.tick(opens) {
                self.due.notify_one();
            }
            (before, state.learner.kept())
        };
        if kept != before {
            tracing::info!("the network takes new connections again");
            net.keep(kept, clock).await;
        }
    }

    /// Ends when a probe is to say at once whether the path broke.
    pub(crate) async fn due(&self) {
        loop {
            self.due.notified().await;
            if self.state().learner.kept().path == Path::Works {
                return;
            }
        }
    }

    /// What `probe`, made at `at_ms`, says of the pace: at the end of a round (`round`), or because dials failed.
    pub(crate) async fn judged<R>(
        &self,
        (net, clock): (&Net<R>, &dyn Clock),
        probe: &Probe,
        round: bool,
        at_ms: i64,
    ) {
        let Some(path) = probe.path() else { return };
        let (before, kept, pace) = {
            let mut state = self.state();
            let before = (state.learner.pace(), state.learner.kept().holds);
            if round {
                state.learner.round(path, at_ms);
            } else {
                state.learner.broke(path, at_ms);
            }
            (before, state.learner.kept(), state.learner.pace())
        };
        net.table.pace(census_gap(pace));
        if pace < before.0 {
            tracing::warn!(
                "the network broke at {} new connections a second: {pace} a second from now",
                before.0
            );
        } else if pace > before.0 {
            tracing::info!(
                "the network carries {} new connections a second: {pace} a second from now",
                before.0
            );
        }
        if let (None, Some(holds)) = (before.1, kept.holds) {
            tracing::warn!("the network takes no new connection beside the {holds} that are open");
        }
        net.keep(kept, clock).await;
    }
}

impl<R> Net<R> {
    /// The pace goes on from what the last run learned: before the first dial of a run that learns it.
    pub async fn learned(&self, clock: &dyn Clock) -> Result<(), Error> {
        match &self.pacer {
            Some(pacer) => pacer.start(self, clock).await,
            None => Ok(()),
        }
    }

    /// Reads what the dials of the installation did in the last 10 s: the role calls it at its tick.
    pub async fn count_dials(&self, clock: &dyn Clock) {
        if let Some(pacer) = &self.pacer {
            pacer.tick(self, clock).await;
        }
    }

    /// The row has the time of its write, by which collect knows it from the one before.
    async fn keep(&self, kept: Kept, clock: &dyn Clock) {
        let at = system_time(clock.now_ms());
        if let Err(e) = self.coordination.keep_path(kept, at).await {
            tracing::warn!(error = %e, "the pace is not written; the next round writes it");
        }
    }
}

impl Probe {
    /// `None`: no relay was asked, or too few to say.
    pub(crate) fn path(&self) -> Option<Path> {
        match (self.passed(), self.lost()) {
            (true, Some(Family::V4)) => Some(Path::BrokenV4),
            (true, _) => Some(Path::Works),
            (false, _) => self.failed().then_some(Path::Broken),
        }
    }
}
