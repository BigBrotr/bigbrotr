//! The runner of history: it asks each relay what is due there (`plan`), one reading at a time, as many relays at once as
//! there are connections and memory. What a relay was asked is in the record (`presence::looked`), read once at the start
//! and kept from what the stage tells since. The relay that waits longest goes first. The windows of the operator (`sync`) and
//! the richer bodies that a job asks (`refetch`) go out from here too.

mod progress;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::permit::Pool;
use bigbrotr_core::reading::{End, Reason};
use bigbrotr_core::{EventId, KindRuns, RelayId, Window};
use bigbrotr_jobs::io::keep::{self, Keep};
use bigbrotr_net::actor::{By, Ended, Order, OwnFault};
use bigbrotr_net::reading::EVENTS;
use bigbrotr_store::config_log::ConfigStart;
use bigbrotr_store::pg::rows::job;
use bigbrotr_store::presence;
use bigbrotr_store::writer::{Acked, LookedAt};
use bigbrotr_store::{Error, Store};
use futures_util::StreamExt;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::time::{Instant, MissedTickBehavior, sleep_until};

use super::actors::{Crew, Done};
use super::admit::{Told, Toward};
use super::due::Why;
use super::flow::{Actors, Shares, read_actors};
use super::memory::{Account, Charge};
use super::plan::{Asks, Brought, Came, Of, ReadingPlan, Wants};
use super::refetch::Refetch;
use super::rows::Board;
use super::stages;
use super::sync::Syncs;
use super::ways::Ways;
use crate::date::{unix_ms, unix_s};
use progress::Gave;

/// The registry and the jobs are read this often (start value).
pub(super) const READ_EVERY: Duration = Duration::from_secs(30);
/// The next readings are chosen this long after the end of one.
const AGAIN: Duration = Duration::from_secs(1);
/// The first second of history is read again this often: the months that stay move with the calendar.
const BOTTOM_EVERY: Duration = Duration::from_secs(3_600);
/// The longest time that a relay keeps its connection while others wait (start value).
const TURN: Duration = Duration::from_secs(900);
/// The reads of known copies at once: each is one range of the record, and a core of ClickHouse.
const KNOWN_READS: usize = 4;

/// The clock of the runner, read once at each step: the wall clock in the role.
pub(super) type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// What the file says of history.
#[derive(Clone)]
pub(super) struct Setup {
    /// `since` as a `created_at`; `None`: `"none"`, history asks nothing.
    pub(super) since: Option<u64>,
    /// History asks nothing below the bottom that it sets.
    pub(super) keep: Keep,
    /// `Wants` without its `since`.
    pub(super) wants: Wants,
    /// The `config_log` row of the file, but its time and its bottom.
    pub(super) logged: ConfigStart,
    pub(super) every: Duration,
    pub(super) clock: Clock,
}

impl Setup {
    /// The first second that history asks at `now`; `None`: it asks nothing.
    pub(super) async fn bottom(
        &self,
        store: &Store,
        now: SystemTime,
    ) -> Result<Option<u64>, Error> {
        let Some(since) = self.since else {
            return Ok(None);
        };
        keep::bottom(store, since, &self.keep, now).await.map(Some)
    }

    /// Writes the `config_log` row of a time from which history asks down to `bottom`.
    pub(super) async fn log(
        &self,
        store: &Store,
        at_ms: i64,
        bottom: Option<u64>,
    ) -> Result<(), Error> {
        let row = ConfigStart {
            at_ms,
            since: bottom.unwrap_or(u64::MAX),
            ..self.logged.clone()
        };
        store.log_config(&row).await
    }
}

/// The parts of the role that the runner drives.
pub(super) struct Parts {
    pub(super) store: Arc<Store>,
    pub(super) actors: Actors,
    pub(super) board: Board,
    pub(super) shares: Shares,
    /// What the stage tells.
    pub(super) toward: mpsc::UnboundedReceiver<Toward>,
    /// What each acknowledged epoch tells.
    pub(super) acked: mpsc::UnboundedReceiver<Acked>,
    /// The pools of the actors: nothing is asked while history waits.
    pub(super) pool: Pool,
    /// History goes again.
    pub(super) wake: watch::Receiver<()>,
    pub(super) account: Account,
    pub(super) tally: stages::Tally,
    /// The first second that history asks, as the start wrote it.
    pub(super) bottom: Option<u64>,
}

/// The known copies of a relay for a reading by its lists.
struct Known {
    relay: RelayId,
    asks: Asks,
    charge: Charge,
    /// `None`: they were not read, so nothing is asked.
    copies: Option<Vec<(u64, EventId)>>,
    /// Those from this second up are all there.
    from: u64,
}

pub(super) struct Runner {
    crew: Crew,
    parts: Parts,
    setup: Setup,
    wants: Wants,
    plans: HashMap<RelayId, ReadingPlan>,
    /// The record told what was looked at before this start.
    is_loaded: bool,
    /// The memory of each reading that runs, and why each one was ordered.
    charges: HashMap<RelayId, Charge>,
    syncs: Syncs,
    refetch: Refetch,
    gave: HashMap<RelayId, Gave>,
    known_reads: Arc<Semaphore>,
    known_tx: mpsc::UnboundedSender<Known>,
    known: mpsc::UnboundedReceiver<Known>,
    /// When the next readings are chosen, for those that ended since the last time.
    again_at: Option<Instant>,
    bottom_at: SystemTime,
    now: SystemTime,
}

impl Runner {
    pub(super) fn new(crew: Crew, parts: Parts, setup: Setup) -> Runner {
        let (known_tx, known) = mpsc::unbounded_channel();
        Runner {
            crew,
            wants: Wants {
                since: parts.bottom,
                ..setup.wants.clone()
            },
            bottom_at: (setup.clock)(),
            parts,
            setup,
            plans: HashMap::new(),
            is_loaded: false,
            charges: HashMap::new(),
            syncs: Syncs::default(),
            refetch: Refetch::default(),
            gave: HashMap::new(),
            known_reads: Arc::new(Semaphore::new(KNOWN_READS)),
            known_tx,
            known,
            again_at: None,
            now: UNIX_EPOCH,
        }
    }

    /// Runs until `stop` fires. The role stops the actors after; what they read until then goes to the record without this.
    pub(super) async fn run(mut self, mut stop: oneshot::Receiver<()>) {
        let mut tick = tokio::time::interval(self.setup.every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let again = self.again_at;
            tokio::select! {
                _ = &mut stop => return,
                _ = tick.tick() => self.step().await,
                Ok(()) = self.parts.wake.changed() => self.plan().await,
                () = sleep_until(again.unwrap_or_else(Instant::now)), if again.is_some() => self.plan().await,
                Some(told) = self.parts.toward.recv() => self.toward(told).await,
                Some(done) = self.crew.next() => self.crew_does(done).await,
                Some(known) = self.known.recv() => self.compares(known),
                Some(acked) = self.parts.acked.recv() => self.acked(acked).await,
            }
        }
    }

    fn now_s(&self) -> u64 {
        unix_s(self.now)
    }

    /// The next readings are chosen soon, once for all that ends until then.
    fn soon(&mut self) {
        self.again_at.get_or_insert_with(|| Instant::now() + AGAIN);
    }

    /// One read of the registry, of the windows of the operator and of the bottom, then the next readings.
    async fn step(&mut self) {
        self.now = (self.setup.clock)();
        match self.crew.read(self.now).await {
            Ok(stopped) => stopped.into_iter().for_each(|relay| self.stopped(relay)),
            Err(e) => {
                tracing::warn!(error = %e, "registry not read; the actors stay until the next read");
            }
        }
        if !self.is_loaded {
            match self.load().await {
                Ok(()) => self.is_loaded = true,
                Err(e) => {
                    tracing::warn!(error = %e, "what was read of the relays is not known; read again at the next step");
                    return;
                }
            }
        }
        self.bottom().await;
        self.read_syncs().await;
        self.refetch().await;
        self.plan().await;
        self.tells();
    }

    /// What the record says of the times that were looked at.
    async fn load(&mut self) -> Result<(), Error> {
        let mut plans: HashMap<RelayId, ReadingPlan> = HashMap::new();
        let mut looked = std::pin::pin!(presence::looked(&self.parts.store));
        let mut readings = 0_u64;
        while let Some(l) = looked.next().await {
            let l = l?;
            let plan = plans.entry(l.relay).or_default();
            plan.looked(l.at, &l.kinds, &self.wants);
            readings += 1;
        }
        self.plans = plans;
        tracing::info!(
            readings,
            relays = self.plans.len(),
            "the readings of the record are known"
        );
        Ok(())
    }

    fn stopped(&mut self, relay: RelayId) {
        if let Some(plan) = self.plans.get_mut(&relay) {
            plan.stopped();
        }
        self.charges.remove(&relay);
        self.refetch.stop_relay(relay);
    }

    async fn crew_does(&mut self, done: Done) {
        if self.crew.take(done).await.is_some() {
            self.soon();
        }
    }

    /// The bottom of history now. One that differs goes into `config_log`, where each coverage reads it.
    async fn bottom(&mut self) {
        if self.now < self.bottom_at + BOTTOM_EVERY {
            return;
        }
        let store = &self.parts.store;
        let read = async {
            let bottom = self.setup.bottom(store, self.now).await?;
            if bottom != self.wants.since {
                self.setup.log(store, unix_ms(self.now), bottom).await?;
            }
            Ok::<_, Error>(bottom)
        };
        match read.await {
            Ok(bottom) => (self.wants.since, self.bottom_at) = (bottom, self.now),
            Err(e) => {
                tracing::warn!(error = %e, "the first month of history is not read; read again at the next step");
            }
        }
    }

    async fn read_syncs(&mut self) {
        match job::syncs(&self.parts.store).await {
            Ok(rows) => self.syncs.read(rows),
            Err(e) => {
                tracing::warn!(error = %e, "the windows of relay sync are not read; read again at the next step");
                return;
            }
        }
        let crew = &self.crew;
        self.syncs.fail(|relay| crew.reads(relay));
        self.end_syncs().await;
    }

    /// The rows of the windows that ended say so. One that is not written stays, for the next step.
    async fn end_syncs(&mut self) {
        for (id, failed) in self.syncs.ends() {
            let why = failed.flatten().map(Reason::word);
            let end = (failed.is_none(), why.as_deref());
            match job::sync_ends(&self.parts.store, id, end, self.now).await {
                Ok(()) => {
                    self.syncs.ended(id);
                    tracing::info!(job = id, done = end.0, why, "a window of relay sync ended");
                }
                Err(e) => {
                    tracing::warn!(error = %e, job = id, "the end of a window of relay sync is not written; written at the next step");
                }
            }
        }
    }

    async fn acked(&mut self, acked: Acked) {
        self.parts.shares.read(&acked.unsure);
        for l in acked.looked {
            if let LookedAt::Read { window, .. } = l.at {
                self.syncs.stored(l.relay, window);
            }
        }
        self.end_syncs().await;
    }

    async fn toward(&mut self, told: Toward) {
        self.now = (self.setup.clock)();
        match told {
            Toward::Reading(Told::Hears(relay, from_ms, kinds)) => {
                let from = u64::try_from(from_ms / 1_000).unwrap_or(0);
                let plan = self.plans.entry(relay).or_default();
                plan.hears(from, &kinds, &self.wants);
            }
            Toward::Reading(Told::Looked(l)) => {
                let plan = self.plans.entry(l.relay).or_default();
                plan.looked(l.at, &l.kinds, &self.wants);
                // Live ended: what comes meanwhile is read as soon as an hour is missing.
                if matches!(l.at, LookedAt::Heard { .. }) {
                    self.soon();
                }
            }
            Toward::Reading(Told::Ended { e, is_new }) => self.ended(&e, is_new),
            Toward::Fetched {
                relay,
                missed,
                unsent,
                broken,
            } => {
                if let Some(why) = broken {
                    tracing::debug!(relay_id = relay.0, why = why.word(), "a refetch broke off");
                }
                let ended = self.refetch.came(relay, &missed, &unsent);
                self.end_refetch(&ended).await;
                self.soon();
            }
            Toward::Stored(ids) => self.end_refetch(&ids).await,
        }
    }

    /// A reading of the past ended, and what it read came before.
    fn ended(&mut self, e: &Ended, is_new: bool) {
        let now = self.now_s();
        let gave = self.gave.entry(e.relay).or_default();
        gave.add(now, e.received, e.bytes);
        // One with a login follows.
        if !e.is_last {
            return;
        }
        let why = match e.end {
            End::Short { reason, .. } => Some(reason),
            End::Complete => None,
        };
        if why.is_some_and(|why| matches!(why, Reason::Said(word) if word.is_fixed())) {
            self.crew.is_refused(e.relay);
        }
        let came = Came {
            end: e.end,
            brought: match e.received {
                _ if is_new => Brought::New,
                0 => Brought::Nothing,
                _ => Brought::Known,
            },
            is_our_fault: self.crew.fault(e.relay).is_some(),
            has_lists: e.has_lists,
        };
        let plan = self.plans.entry(e.relay).or_default();
        // One of an actor that stopped: another one is asked already.
        let started = u64::try_from(e.started_ms / 1_000).unwrap_or(0);
        if plan.reads_since().is_none_or(|since| started < since) {
            return;
        }
        let Some(asks) = plan.ended(came, &self.wants, now) else {
            return;
        };
        self.charges.remove(&e.relay);
        if let Of::Job(id) = asks.of {
            let of_relay = why.filter(|why| why.is_of_relay() && !came.is_our_fault);
            let reached = e.end.read(asks.window).t_from;
            self.syncs.came(id, reached, of_relay, now);
        }
        self.soon();
    }

    /// The ways to `relays` now. The places in use are those of the relays that are read, probed or asked for bodies.
    fn ways(&self, relays: impl IntoIterator<Item = RelayId>) -> Ways {
        let mut ways = Ways::new(self.crew.history_pool());
        let works = self
            .charges
            .keys()
            .chain(self.refetch.asked.keys())
            .copied();
        let works: HashSet<RelayId> = works.chain(self.crew.probing()).collect();
        for relay in works {
            if let Some((reach, host)) = self.crew.reach(relay) {
                ways.works(relay, reach, &host);
            }
        }
        for relay in relays {
            if let Some((reach, host)) = self.crew.reach(relay) {
                ways.add(relay, reach, &host);
            }
        }
        ways
    }

    /// Orders the readings that are due and have room, the relay that waited longest first.
    async fn plan(&mut self) {
        self.again_at = None;
        self.now = (self.setup.clock)();
        if !self.parts.pool.history_goes() || !self.is_loaded {
            return;
        }
        let now = self.now_s();
        let mut due = Vec::new();
        for relay in self.crew.running() {
            let job = self.syncs.next(relay);
            let plan = self.plans.entry(relay).or_default();
            let Some(asks) = plan.next(job, &self.wants, now) else {
                continue;
            };
            let is_job = matches!(asks.of, Of::Job(_));
            // A copy of another relay is read where the operator asks it alone.
            if is_job || !self.crew.is_copy(relay) {
                due.push(((!is_job, plan.waits_since(now), relay), asks));
            }
        }
        due.sort_unstable_by_key(|(place, _)| *place);
        let mut ways = self.ways(due.iter().map(|((.., relay), _)| *relay));
        // Reading again has its part of the places too.
        let pool = u64::try_from(self.crew.history_pool()).unwrap_or(0);
        let mut again = (pool * self.wants.again).div_ceil(100);
        for relay in self.charges.keys() {
            let reads = self.plans.get(relay).and_then(ReadingPlan::reads);
            again -= u64::from(is_again(reads.as_ref())).min(again);
        }
        for ((.., relay), asks) in due {
            if is_again(Some(&asks)) && again == 0 || !ways.fits(relay) {
                continue;
            }
            // A connection that stands is read on while the network takes no new one.
            if self.crew.fault(relay).is_some_and(|f| f != OwnFault::Path) {
                continue;
            }
            let plan = self.plans.entry(relay).or_default();
            let by_lists = plan.has_lists(now);
            let Some(charge) = self.parts.account.charge(by_lists) else {
                break;
            };
            ways.take(relay);
            again -= u64::from(is_again(Some(&asks))).min(again);
            plan.began(asks, now);
            if let Of::Job(id) = asks.of
                && self.syncs.asked(id)
                && let Err(e) = job::sync_runs(&self.parts.store, id, self.now).await
            {
                tracing::warn!(error = %e, job = id, "a window of relay sync runs, and its row does not say so");
            }
            match by_lists {
                true => self.reads_known(relay, asks, charge),
                false => {
                    self.charges.insert(relay, charge);
                    self.orders(relay, asks, None);
                }
            }
        }
    }

    /// Reads the copies that are known on `relay` in the window of `asks`, the newest first, as many as `charge` has room for.
    fn reads_known(&mut self, relay: RelayId, asks: Asks, charge: Charge) {
        let most = charge.known();
        // Its place holds while the record is read.
        let (reads, store) = (Arc::clone(&self.known_reads), Arc::clone(&self.parts.store));
        let actors = read_actors(&self.parts.actors);
        let kinds = actors.get(&relay).and_then(|a| a.asks(asks.part));
        drop(actors);
        let kinds = KindRuns::asked(kinds.as_deref());
        let known = self.known_tx.clone();
        tokio::spawn(async move {
            let _one = reads.acquire().await;
            let read = known_copies(&store, relay, asks.window, &kinds, most).await;
            let (copies, from) = match read {
                Ok((copies, from)) => (Some(copies), from),
                Err(e) => {
                    tracing::warn!(error = %e, relay_id = relay.0, "the known copies of a relay are not read; read again");
                    (None, 0)
                }
            };
            let _ = known.send(Known {
                relay,
                asks,
                charge,
                copies,
                from,
            });
        });
    }

    fn compares(&mut self, known: Known) {
        let Known {
            relay,
            mut asks,
            mut charge,
            copies,
            from,
        } = known;
        let plan = self.plans.entry(relay).or_default();
        if plan.reads() != Some(asks) {
            return;
        }
        let Some(copies) = copies else {
            plan.stopped();
            self.soon();
            return;
        };
        charge.holds(copies.len());
        self.charges.insert(relay, charge);
        // One second has more of them than there is room for: it is read by pages, with what is above it.
        let known = (from < asks.window.t_to).then_some(copies);
        if known.is_some() {
            asks.window.t_from = asks.window.t_from.max(from);
        }
        // What is below was not asked: the end of this reading says nothing of it.
        plan.began(asks, unix_s(self.now));
        self.orders(relay, asks, known);
    }

    fn orders(&self, relay: RelayId, asks: Asks, known: Option<Vec<(u64, EventId)>>) {
        // An actor that stopped meanwhile: `stopped` made the time due again.
        if let Some(actor) = read_actors(&self.parts.actors).get(&relay) {
            actor.read(Order {
                window: asks.window,
                part: asks.part,
                events: EVENTS,
                by: known.map_or(By::Pages, |known| By::Lists(known.into())),
                turn: Some(TURN),
            });
        }
    }

    /// Asks the ids of a refetch of the relays that can be asked now.
    async fn refetch(&mut self) {
        let goes = self.parts.pool.history_goes();
        self.refetch.history(self.now, goes);
        match self.parts.store.refetch_rows().await {
            Ok(rows) => self.refetch.rows(rows),
            Err(e) => {
                tracing::warn!(error = %e, "rows of a refetch not read; read again at the next step");
                return;
            }
        }
        let by_relay = self.refetch.by_relay();
        let mut ways = self.ways(by_relay.keys().copied());
        self.parts.board.refetches(by_relay);
        if !goes {
            return;
        }
        let can = ways.clone();
        let step = self
            .refetch
            .step(|relay| can.can(relay), |relay| ways.take(relay));
        for (relay, ids) in step.requests {
            self.refetch.asked.insert(relay, ids.clone());
            let actors = read_actors(&self.parts.actors);
            match actors.get(&relay) {
                Some(actor) => actor.fetch(ids),
                None => self.refetch.stop_relay(relay),
            }
        }
        if !step.lost.is_empty() {
            tracing::info!(
                ids = step.lost.len(),
                "no relay to ask for these ids of a refetch"
            );
            self.end_refetch(&step.lost).await;
        }
    }

    /// The rows of `ids` in `refetch` go. A row that stays is asked again: a later step finds it.
    async fn end_refetch(&self, ids: &[EventId]) {
        if ids.is_empty() {
            return;
        }
        if let Err(e) = self.parts.store.end_refetch(ids).await {
            tracing::warn!(error = %e, ids = ids.len(), "rows of a refetch not deleted; asked again");
        }
    }
}

fn is_again(asks: Option<&Asks>) -> bool {
    asks.is_some_and(|asks| asks.of == Of::Due(Why::Again))
}

/// The copies that `relay` has in `window`, `most` at most, and the second from which up they are all there.
pub(crate) async fn known_copies(
    store: &Store,
    relay: RelayId,
    window: Window,
    kinds: &KindRuns,
    most: usize,
) -> Result<(Vec<(u64, EventId)>, u64), Error> {
    let below = (window.t_to, EventId([0; 32]));
    let copies = presence::copies(store, relay, window.t_from, below, kinds);
    let mut copies = std::pin::pin!(copies);
    let mut known = Vec::new();
    while let Some(copy) = copies.next().await {
        let copy = copy?;
        if known.len() == most {
            known.retain(|(at, _)| *at > copy.created_at);
            return Ok((known, copy.created_at + 1));
        }
        if copy.is_there() {
            known.push((copy.created_at, copy.id));
        }
    }
    Ok((known, window.t_from))
}
