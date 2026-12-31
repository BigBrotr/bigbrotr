//! The relays that collect reads now, each with its actor: which ones by the registry, which of them hold a live place, in
//! which order they connect, and what stops them. The runner of history says what an actor reads; nothing here does.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::Limitation;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{Class, RelayId};
use bigbrotr_net::actor::status::{NoLive, Socket};
use bigbrotr_net::actor::{self, OwnFault, Stop, Stored};
use bigbrotr_net::addr::{LIVE_SOCKETS, Reach, Table};
use bigbrotr_net::dial::DialError;
use bigbrotr_net::probe::Probed;
use bigbrotr_store::alias::Registry;
use bigbrotr_store::pg::rows::endpoint::Step1;
use bigbrotr_store::{Error, Store, governor, pg};
use tokio::sync::mpsc;

use super::flow::{Acting, Actors, Shares, read_actors};
use super::live_cap::{self, Choice};
use super::relays::{self, Candidate, Given, Placement, Reason, Standing};
use super::rows::Board;
use crate::config::live_cap::{LiveTraffic, Priced};
use crate::config::{self, Demand};
use crate::date::unix_ms;
use crate::probe;

/// The addresses of a relay that found no live place are looked up again after this long (start value).
const LOOK_AGAIN: Duration = Duration::from_secs(3_600);
/// What the relays state of their limits, and what each gave on the last day, are read this often.
const STATED_EVERY: Duration = Duration::from_secs(3_600);
/// A relay that refuses what is asked of it is asked again, by the steps of a probe, after this long.
const PROBE_AGAIN: Duration = Duration::from_secs(86_400);

/// Starts an actor from what collect stored of the relay: with a live part (`true`), or with none.
pub(super) type Spawn = Box<dyn Fn(RelayId, RelayUrl, Stored, bool) -> Acting + Send + Sync>;

/// The addresses that a dial of the relay would try now; none when the lookup fails.
pub(super) type Lookup =
    Arc<dyn Fn(RelayUrl) -> Pin<Box<dyn Future<Output = Vec<IpAddr>> + Send>> + Send + Sync>;

/// The connections for the relays of now (`share::Share::follow`).
pub(super) type Follow = Box<dyn Fn(Demand) -> config::Collect + Send + Sync>;

/// Which relays collect reads, by the file.
#[derive(Clone)]
pub(super) struct Listed {
    /// `None`: `"discovered"`, every relay of the registry.
    pub(super) urls: Option<BTreeSet<String>>,
    pub(super) networks: Vec<Network>,
    /// The line of each URL in the seed list, for the order of the live places.
    pub(super) seeds: Arc<HashMap<String, usize>>,
    /// `transfer_per_month`, and what each relay is expected to send live.
    pub(super) traffic: LiveTraffic,
    /// `[collect] auth` is on: the actors have a key to answer a challenge with.
    pub(super) auth: bool,
    pub(super) provenance: bool,
}

impl Listed {
    /// The URL of the registry row `url` when collect reads its relay.
    pub(super) fn reads(&self, url: &str) -> Option<RelayUrl> {
        canonical(url).ok().filter(|u| {
            let urls = self.urls.as_ref();
            urls.is_none_or(|l| l.contains(u.as_str())) && self.networks.contains(&u.network())
        })
    }
}

/// The parts of the role that the relays need.
pub(super) struct Parts {
    pub(super) store: Arc<Store>,
    pub(super) actors: Actors,
    /// The URL and the host of each actor, and the last snapshot of each one that stopped.
    pub(super) board: Board,
    pub(super) follow: Follow,
    pub(super) spawn: Spawn,
    pub(super) lookup: Lookup,
    pub(super) shares: Shares,
    pub(super) table: Table,
}

/// A relay whose dial found no live place on any of its addresses.
#[derive(Default)]
struct Full {
    addresses: Vec<IpAddr>,
    /// The last lookup of the addresses; `None`: none has ended.
    looked: Option<SystemTime>,
    looking: bool,
}

/// What a task of the crew brings back.
pub(super) enum Done {
    /// The actor of this relay has ended.
    Stopped(RelayId),
    Looked(RelayId, Vec<IpAddr>),
    /// `None`: the probe measured nothing.
    Probed(RelayId, Option<Probed>),
}

pub(super) struct Crew {
    parts: Parts,
    listed: Listed,
    /// The relays that collect reads, and why each of them without a live place has none, at the last read of the
    /// registry.
    placed: Placement,
    /// The most connections of history, for the relays of that read.
    history_pool: usize,
    /// The relays that `transfer_per_month` takes out of live; `None` before the first read of the month.
    live_cap: Option<Choice>,
    /// The first read of the registry has started its actors: from now on the start of one is a change.
    started: bool,
    full: HashMap<RelayId, Full>,
    /// What each relay refuses of what live asks, by its last actor of this run, and before one by its last probe.
    refuses: HashMap<RelayId, Option<NoLive>>,
    /// The relays whose reading was refused by a word that no wait changes, since their last probe.
    refused: HashSet<RelayId>,
    /// The last probe of each relay, also one that measured nothing, and those that run.
    probed: HashMap<RelayId, SystemTime>,
    probing: HashSet<RelayId>,
    popular: Arc<probe::Popular>,
    spread: RandomState,
    /// The relays that compare lists, as their readings showed it: live costs less to leave there.
    lists: HashSet<RelayId>,
    /// The relays whose stopped actor has not ended yet, each with the actor that it is to have then: its URL, and whether
    /// it has a live part.
    ending: HashMap<RelayId, Option<(RelayUrl, bool)>>,
    /// The relays whose past another URL of the same relay gives.
    copies: HashSet<RelayId>,
    /// The time of the last read of the limits that the relays state; `None` before the first.
    stated_at: Option<SystemTime>,
    /// The events of the last closed day by relay, and the time of their last read; `None` before the first.
    gave: (Option<SystemTime>, HashMap<RelayId, u64>),
    now: SystemTime,
    done_tx: mpsc::UnboundedSender<Done>,
    done: mpsc::UnboundedReceiver<Done>,
}

impl Crew {
    pub(super) fn new(parts: Parts, listed: Listed) -> Crew {
        let (done_tx, done) = mpsc::unbounded_channel();
        Crew {
            parts,
            listed,
            placed: Placement::default(),
            history_pool: 0,
            live_cap: None,
            started: false,
            full: HashMap::new(),
            refuses: HashMap::new(),
            refused: HashSet::new(),
            probed: HashMap::new(),
            probing: HashSet::new(),
            popular: Arc::default(),
            spread: RandomState::new(),
            lists: HashSet::new(),
            ending: HashMap::new(),
            copies: HashSet::new(),
            stated_at: None,
            gave: (None, HashMap::new()),
            now: UNIX_EPOCH,
            done_tx,
            done,
        }
    }

    /// The next task of the crew that ended.
    pub(super) async fn next(&mut self) -> Option<Done> {
        self.done.recv().await
    }

    /// Takes what a task brought. The relay whose new actor started now.
    pub(super) async fn take(&mut self, done: Done) -> Option<RelayId> {
        match done {
            Done::Stopped(relay) => return self.ended(relay).await,
            Done::Looked(relay, addresses) => self.looked(relay, addresses),
            Done::Probed(relay, probed) => self.has_probed(relay, probed).await,
        }
        None
    }

    /// One read of the registry at `now`: stops the actor of each relay that is not collected any more, gives the live places,
    /// and starts an actor for each relay that has none. One whose place changes gets its new actor once the one before has
    /// ended. The relays whose actor stops.
    pub(super) async fn read(&mut self, now: SystemTime) -> Result<Vec<RelayId>, Error> {
        self.now = now;
        let rows = self.parts.store.relay_endpoints().await?;
        self.copies = match self.listed.urls {
            Some(_) => HashSet::new(),
            None => copies(&rows),
        };
        let mut collected = BTreeMap::new();
        let mut barred = BTreeSet::new();
        let active = rows.iter().map(|r| &r.relay);
        for r in active.filter(|r| r.state == pg::State::Active) {
            let Some(url) = self.listed.reads(&r.url) else {
                continue;
            };
            // Its host answers 403 each day: it stays while it has an open socket.
            if self.parts.board.bars(&url) && !self.is_connected(r.id) {
                barred.insert(r.id);
                continue;
            }
            collected.insert(r.id, (url, r.host));
        }
        self.parts.board.out(barred);
        let running = self.running();
        let mut stopped: Vec<RelayId> = running
            .into_iter()
            .filter(|relay| !collected.contains_key(relay))
            .collect();
        for relay in &stopped {
            tracing::debug!(
                relay_id = relay.0,
                "relay not collected any more: its actor stops"
            );
            self.stop(*relay);
        }
        self.ending.values_mut().for_each(|next| *next = None);
        for gone in [&mut self.refused, &mut self.lists] {
            gone.retain(|r| collected.contains_key(r));
        }
        self.full.retain(|r, _| collected.contains_key(r));
        self.refusals(&collected).await?;
        self.choose_live(&collected).await?;
        let placed = self.place(&collected);
        self.say(&placed);
        let mut start = Vec::new();
        for relay in self.turns(&collected).await {
            let Some((url, host)) = collected.remove(&relay) else {
                continue;
            };
            // The URL first: a refusal of the new actor finds the host of its pause.
            self.parts.board.add(relay, url.clone(), host);
            let live = placed.live.contains(&relay);
            let actors = read_actors(&self.parts.actors);
            let has_live = actors.get(&relay).map(Acting::has_live);
            drop(actors);
            match has_live {
                Some(has) if has == live => continue,
                Some(_) => {
                    self.stop(relay);
                    stopped.push(relay);
                }
                None => {}
            }
            match self.ending.get_mut(&relay) {
                Some(next) => *next = Some((url, live)),
                None => start.push((relay, url, live)),
            }
        }
        self.parts.board.revisit(&placed.revisit);
        self.placed = placed;
        self.start(start).await?;
        self.state_again().await;
        self.started = true;
        self.probe_next();
        Ok(stopped)
    }

    /// The relays with an actor.
    pub(super) fn running(&self) -> Vec<RelayId> {
        read_actors(&self.parts.actors).keys().copied().collect()
    }

    /// Whether collect reads `relay` since the last read of the registry; before the first one nobody knows.
    pub(super) fn reads(&self, relay: RelayId) -> bool {
        let placed = &self.placed;
        !self.started || placed.live.contains(&relay) || placed.revisit.contains_key(&relay)
    }

    /// Another URL of the same relay gives its past.
    pub(super) fn is_copy(&self, relay: RelayId) -> bool {
        self.copies.contains(&relay)
    }

    /// The most connections of history.
    pub(super) fn history_pool(&self) -> usize {
        self.history_pool
    }

    /// The probes that run: each takes a place of history.
    pub(super) fn probing(&self) -> impl Iterator<Item = RelayId> + '_ {
        self.probing.iter().copied()
    }

    /// A reading of `relay` was refused by a word that no wait changes: a probe finds the question that it takes.
    pub(super) fn is_refused(&mut self, relay: RelayId) {
        self.refused.insert(relay);
    }

    /// Whether `relay` compares lists, as a reading showed it.
    pub(super) fn has_lists(&mut self, relay: RelayId, has: bool) {
        match has {
            true => self.lists.insert(relay),
            false => self.lists.remove(&relay),
        };
    }

    fn is_connected(&self, relay: RelayId) -> bool {
        let actors = read_actors(&self.parts.actors);
        let actor = actors.get(&relay);
        actor.is_some_and(|a| a.status().socket == Socket::Connected)
    }

    /// Starts the actor of each of `new`, with a live part or without, from what is stored of the relay.
    async fn start(&mut self, new: Vec<(RelayId, RelayUrl, bool)>) -> Result<(), Error> {
        if new.is_empty() {
            return Ok(());
        }
        let ids: Vec<RelayId> = new.iter().map(|(relay, ..)| *relay).collect();
        let probes = self.parts.store.probes(&ids).await?;
        let probes: HashMap<RelayId, _> = probes.into_iter().map(|p| (p.relay, p)).collect();
        let stated = self.stated(&ids).await;
        for (relay, url, live) in new {
            let probed = probes.get(&relay);
            let filter = probed.and_then(|p| p.probe.history_filter);
            let waits = probed.and_then(|p| p.backoff.as_ref());
            let stored = Stored {
                no_live: self.refused_by(relay),
                history_filter: filter.map(probe::filter_of),
                ladder: waits.map_or_else(actor::Ladder::default, ladder_of),
                stated: stated.get(&relay).copied().unwrap_or_default(),
            };
            if self.started {
                tracing::debug!(relay_id = relay.0, live, "relay active: its actor starts");
            }
            let actor = (self.parts.spawn)(relay, url, stored, live);
            let actors = self.parts.actors.write();
            let mut actors = actors.unwrap_or_else(PoisonError::into_inner);
            actors.insert(relay, actor);
        }
        Ok(())
    }

    /// The stopped actor of `relay` has ended: the one that the last read of the registry wants starts. An error leaves the
    /// relay without one until the next read.
    async fn ended(&mut self, relay: RelayId) -> Option<RelayId> {
        let (url, live) = self.ending.remove(&relay)??;
        if let Err(e) = self.start(vec![(relay, url, live)]).await {
            tracing::warn!(error = %e, relay_id = relay.0, "actor not started; the next read of the registry starts it");
            return None;
        }
        Some(relay)
    }

    /// Stops the actor of `relay`, and waits for its end on a task of its own.
    fn stop(&mut self, relay: RelayId) {
        let actors = self.parts.actors.write();
        let mut actors = actors.unwrap_or_else(PoisonError::into_inner);
        let Some(actor) = actors.remove(&relay) else {
            return;
        };
        actor.stop(Stop::Removed);
        self.ending.entry(relay).or_default();
        let (board, done) = (self.parts.board.clone(), self.done_tx.clone());
        tokio::spawn(async move {
            board.ended(relay, actor.join().await);
            let _ = done.send(Done::Stopped(relay));
        });
    }

    /// Probes the relays that refuse what is asked of them, each once in `PROBE_AGAIN`.
    fn probe_next(&mut self) {
        let refuses = self.refuses.iter().filter(|(_, why)| why.is_some());
        let refused: BTreeSet<RelayId> = (refuses.map(|(relay, _)| *relay))
            .chain(self.refused.iter().copied())
            .collect();
        for relay in refused {
            let last = self.probed.get(&relay);
            let waits = last.is_some_and(|at| self.now < *at + PROBE_AGAIN);
            if !waits && !self.probing.contains(&relay) && self.fault(relay).is_none() {
                self.probe(relay);
            }
        }
    }

    fn probe(&mut self, relay: RelayId) {
        self.probing.insert(relay);
        self.probed.insert(relay, self.now);
        let (store, actors) = (
            Arc::clone(&self.parts.store),
            Arc::clone(&self.parts.actors),
        );
        let (popular, done) = (Arc::clone(&self.popular), self.done_tx.clone());
        let (now, seed) = (self.now, self.spread.hash_one(relay.0));
        tokio::spawn(async move {
            let ids = probe::step_ids((&store, &popular), Some(relay), now, seed).await;
            let probed = match ids {
                Ok(ids) => {
                    let result = read_actors(&actors).get(&relay).map(|h| h.probe(ids));
                    match result {
                        Some(result) => result.await.ok(),
                        None => None,
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, relay_id = relay.0, "ids of the probe not read; probed again later");
                    None
                }
            };
            let _ = done.send(Done::Probed(relay, probed));
        });
    }

    /// The actor holds what its probe found; the row keeps it for the next start.
    async fn has_probed(&mut self, relay: RelayId, probed: Option<Probed>) {
        self.probing.remove(&relay);
        let Some(p) = probed else {
            return;
        };
        self.refused.remove(&relay);
        let _rows = self.parts.board.write().await;
        let row = probe::row(&p, self.now);
        match self.parts.store.write_probe(relay, self.now, &row).await {
            Ok(()) => tracing::debug!(relay_id = relay.0, "relay probed"),
            Err(e) => tracing::warn!(error = %e, relay_id = relay.0, "probe not written"),
        }
    }

    /// Reads what each of `collected` refuses of what live asks: from its actor; from the last probe for one that had no
    /// actor in this run. With a key such a one is asked again, as the user can have changed what the relay grants it.
    async fn refusals(
        &mut self,
        collected: &BTreeMap<RelayId, (RelayUrl, u32)>,
    ) -> Result<(), Error> {
        self.refuses.retain(|r, _| collected.contains_key(r));
        let mut new = Vec::new();
        for &relay in collected.keys() {
            let actor = read_actors(&self.parts.actors)
                .get(&relay)
                .map(|a| a.status().no_live);
            if let Some(why) = actor {
                self.refuses.insert(relay, why);
            } else if !self.refuses.contains_key(&relay) {
                new.push(relay);
            }
        }
        if new.is_empty() {
            return Ok(());
        }
        let probes = self.parts.store.probes(&new).await?;
        self.refuses.extend(new.into_iter().map(|r| (r, None)));
        for p in probes {
            let login = !self.listed.auth && p.probe.auth_required == Some(true);
            let broad = p.probe.broad_filters_refused == Some(true);
            let why = login.then_some(NoLive::AuthRequired);
            let why = why.or(broad.then_some(NoLive::BroadFiltersRefused));
            self.refuses.insert(p.relay, why);
        }
        Ok(())
    }

    /// What `relay` refuses of what live asks.
    fn refused_by(&self, relay: RelayId) -> Option<NoLive> {
        self.refuses.get(&relay).copied().flatten()
    }

    /// Chooses which of `collected` are live under `transfer_per_month`, when a choice is due.
    /// One that refuses what live asks costs nothing live, so it is in no choice.
    async fn choose_live(
        &mut self,
        collected: &BTreeMap<RelayId, (RelayUrl, u32)>,
    ) -> Result<(), Error> {
        let cap = self.listed.traffic.cap;
        if cap == 0 {
            return Ok(());
        }
        let collected: BTreeMap<RelayId, &RelayUrl> = collected
            .iter()
            .filter(|(relay, _)| self.refused_by(**relay).is_none())
            .map(|(relay, (url, _))| (*relay, url))
            .collect();
        let (store, now) = (&self.parts.store, self.now);
        let count = governor::month(store, now).await?;
        let left = count.day_part(cap, now);
        let choice = match &mut self.live_cap {
            Some(choice) => choice,
            none => none.insert(Choice::new(store.out_for_traffic().await?)),
        };
        let pace = match choice.due(&count, left, now) {
            Some(pace) => pace,
            None if choice.is_short(collected.keys().copied()) => None,
            None => return Ok(()),
        };
        let measured = store.live_day_bytes().await?;
        let shares = self.parts.shares.week(unix_ms(now)).unwrap_or_default();
        let seed = |url: &RelayUrl| self.listed.seeds.get(url.as_str()).copied();
        let seeds: Vec<Option<usize>> = collected.values().map(|url| seed(url)).collect();
        let days = self.listed.traffic.days(&seeds);
        let said: Vec<(RelayId, u64)> = collected.keys().copied().zip(days).collect();
        let days = live_cap::day_bytes(&said, &measured);
        let relays = collected.iter().filter_map(|(relay, url)| {
            let (day, is_measured) = *days.get(relay)?;
            Some(Priced {
                relay: *relay,
                day,
                is_measured,
                class: Some(class_of(&self.lists, *relay)),
                alone: shares.get(relay).copied().unwrap_or(0.0),
                seed: seed(url),
            })
        });
        choice.choose(relays.collect(), (left, pace), count.day, now);
        Ok(())
    }

    /// The live places of `collected` (`relays::place`). A live part whose dial found no place on its addresses gives
    /// its own back; those addresses are looked up, so the relay takes a place again only when one of them has room.
    fn place(&mut self, collected: &BTreeMap<RelayId, (RelayUrl, u32)>) -> Placement {
        let shares = self
            .parts
            .shares
            .week(unix_ms(self.now))
            .unwrap_or_default();
        let mut candidates = Vec::with_capacity(collected.len());
        for (&relay, (url, _)) in collected {
            let socket = read_actors(&self.parts.actors)
                .get(&relay)
                .filter(|a| a.has_live())
                .map(|a| a.status().socket);
            let coming = self
                .ending
                .get(&relay)
                .and_then(|_| self.placed.live.get(&relay))
                .is_some();
            let standing = match socket {
                Some(Socket::Revisit) => {
                    self.full.entry(relay).or_default();
                    Standing::Full(Vec::new())
                }
                Some(_) => Standing::Live(
                    self.parts
                        .board
                        .peer(relay)
                        .filter(|ip| self.parts.table.cdn(*ip).is_none())
                        .filter(|_| !self.parts.table.is_own_host(url)),
                ),
                None => match self.full.get(&relay) {
                    Some(f) => Standing::Full(f.addresses.clone()),
                    None if coming => Standing::Live(None),
                    None => Standing::Free,
                },
            };
            if matches!(standing, Standing::Full(_)) {
                self.look(relay, url);
            }
            candidates.push(Candidate {
                relay,
                standing,
                alone: shares.get(&relay).copied().unwrap_or(0.0),
                seed: self.listed.seeds.get(url.as_str()).copied(),
                refuses: self.refused_by(relay),
            });
        }
        let is_out = |relay| self.live_cap.as_ref().is_some_and(|c| c.is_out(relay));
        // A smaller pool takes no new session from here on; live gets its places as those that run end.
        let sockets = (self.parts.follow)(relays::demand(&candidates, is_out, LIVE_SOCKETS));
        self.history_pool = usize::try_from(sockets.history_pool).unwrap_or(usize::MAX);
        self.parts.table.history_pool(self.history_pool);
        let open = u64::try_from(self.parts.table.history_sockets()).unwrap_or(u64::MAX);
        let budget = usize::try_from(sockets.live_beside(open)).unwrap_or(usize::MAX);
        let placed = relays::place(&candidates, is_out, budget, LIVE_SOCKETS);
        self.full.retain(|r, _| !placed.live.contains(r));
        placed
    }

    /// The order in which `collected` connect, which the table of the pace gets too: it holds at a start and after a cut
    /// of the network. The number of a day is read again each
    /// `STATED_EVERY`, as a day closes once; while the record does not answer the last one stays.
    async fn turns(&mut self, collected: &BTreeMap<RelayId, (RelayUrl, u32)>) -> Vec<RelayId> {
        if (self.gave.0).is_none_or(|at| self.now >= at + STATED_EVERY) {
            match self.parts.store.gave_last_day().await {
                Ok(events) => self.gave = (Some(self.now), events),
                Err(e) => {
                    tracing::warn!(error = %e, "the events of the last day by relay are not read; read again at the next step");
                }
            }
        }
        let given = |(&relay, (url, _)): (&RelayId, &(RelayUrl, u32))| Given {
            relay,
            events: self.gave.1.get(&relay).copied().unwrap_or(0),
            seed: self.listed.seeds.get(url.as_str()).copied(),
        };
        let turns = relays::turns(collected.iter().map(given).collect());
        let urls = turns.iter().filter_map(|r| collected.get(r));
        self.parts.table.order(urls.map(|(url, _)| url));
        turns
    }

    /// Looks up the addresses of `relay` when no lookup runs and the last one gave none or is old.
    fn look(&mut self, relay: RelayId, url: &RelayUrl) {
        let now = self.now;
        let Some(f) = self.full.get_mut(&relay) else {
            return;
        };
        let fresh = |t: SystemTime| now.duration_since(t).is_ok_and(|d| d < LOOK_AGAIN);
        if f.looking || (!f.addresses.is_empty() && f.looked.is_some_and(fresh)) {
            return;
        }
        f.looking = true;
        let (lookup, tx) = ((self.parts.lookup)(url.clone()), self.done_tx.clone());
        tokio::spawn(async move {
            let _ = tx.send(Done::Looked(relay, lookup.await));
        });
    }

    /// The lookup of `relay` ended: the next read of the registry reads its addresses.
    fn looked(&mut self, relay: RelayId, addresses: Vec<IpAddr>) {
        if let Some(f) = self.full.get_mut(&relay) {
            *f = Full {
                addresses: addresses.iter().map(IpAddr::to_canonical).collect(),
                looked: Some(self.now),
                looking: false,
            };
        }
    }

    /// One log line for each reason, when the number of the relays with no live place for it changes.
    fn say(&self, placed: &Placement) {
        let count = |p: &Placement, why| p.revisit.values().filter(|r| **r == why).count();
        for why in [
            Reason::LiveBudget,
            Reason::AddressCap,
            Reason::TrafficLimit,
            Reason::Refuses(NoLive::AuthRequired),
            Reason::Refuses(NoLive::Blocked),
            Reason::Refuses(NoLive::BroadFiltersRefused),
        ] {
            let relays = count(placed, why);
            if relays != count(&self.placed, why) {
                tracing::info!(
                    relays,
                    reason = why.as_str(),
                    live = placed.live.len(),
                    "relays with no live socket: history and the revisits read them"
                );
            }
        }
    }

    /// The limits that the newest NIP-11 document of each of `relays` states; none for a relay with no document, and for
    /// each when the record does not answer: the actors start without them, and the next step reads again.
    async fn stated(&mut self, relays: &[RelayId]) -> HashMap<RelayId, Limitation> {
        let host = |r: &RelayId| Some((*r, self.parts.board.host(*r)?));
        let keys: Vec<(RelayId, u32)> = relays.iter().filter_map(host).collect();
        match self.parts.store.nip11_facts(&keys).await {
            Ok(facts) => facts.iter().map(|(r, f)| (*r, stated_in(f))).collect(),
            Err(e) => {
                tracing::warn!(error = %e, "the limits that the relays state are not read; read again at the next step");
                self.stated_at = None;
                HashMap::new()
            }
        }
    }

    /// Tells every actor what its relay states now, each `STATED_EVERY`.
    async fn state_again(&mut self) {
        if self
            .stated_at
            .is_some_and(|at| self.now < at + STATED_EVERY)
        {
            return;
        }
        self.stated_at = Some(self.now);
        let relays: Vec<RelayId> = read_actors(&self.parts.actors).keys().copied().collect();
        let stated = self.stated(&relays).await;
        let actors = read_actors(&self.parts.actors);
        for (relay, limits) in stated {
            if let Some(actor) = actors.get(&relay) {
                actor.stated(limits);
            }
        }
    }

    /// The host of `relay` refused us, and rests.
    pub(super) fn is_paused(&self, relay: RelayId) -> bool {
        let url = self.parts.board.url(relay);
        url.is_some_and(|u| self.parts.table.paused(&u).is_some())
    }

    /// How history can reach `relay` now, with its host; `None`: it has no actor. Nothing asks one whose host rests, or that a
    /// fault of this installation holds.
    pub(super) fn reach(&self, relay: RelayId) -> Option<(Reach, String)> {
        if !read_actors(&self.parts.actors).contains_key(&relay) {
            return None;
        }
        let url = self.parts.board.url(relay)?;
        let held = read_actors(&self.parts.actors)
            .get(&relay)
            .is_some_and(|a| a.is_held());
        let reach = match self.parts.table.reach(&url) {
            _ if held || self.is_paused(relay) => Reach::Wait,
            reach => reach,
        };
        Some((reach, url.host().to_owned()))
    }

    pub(super) fn fault(&self, relay: RelayId) -> Option<OwnFault> {
        read_actors(&self.parts.actors).get(&relay)?.own_fault()
    }
}

/// The path relays of `registry` whose past the reference of their endpoint gives: a made-up path found the catch-all of
/// their host below their parent path, and they had no test of their own yet. One that a test left `active` is no copy.
fn copies(registry: &[pg::RelayEndpoint]) -> HashSet<RelayId> {
    let references = Registry::new(registry);
    let active = registry
        .iter()
        .filter(|r| r.relay.state == pg::State::Active);
    let is_copy = |r: &&pg::RelayEndpoint| {
        let row = r.row.as_ref();
        let catch_all = row.is_some_and(|e| matches!(e.step1, Step1::CatchAll(_)));
        let reference = r.key.as_ref().and_then(|k| references.reference(k));
        catch_all && reference.is_some_and(|x| x.relay.id != r.relay.id)
    };
    let untested = active.filter(|r| r.alias.at_ms.is_none());
    untested.filter(is_copy).map(|r| r.relay.id).collect()
}

/// The limits in `facts`, the JSON object of `docs.facts`.
fn stated_in(facts: &str) -> Limitation {
    #[derive(Default, serde::Deserialize)]
    struct Facts {
        #[serde(default)]
        limitation: Limitation,
    }
    let facts: Facts = serde_json::from_str(facts).unwrap_or_default();
    facts.limitation
}

/// The failure ladder of a relay as its last actor left it; none after a fault of the proxy, which is no failure of the
/// relay.
fn ladder_of(waits: &pg::Backoff) -> actor::Ladder {
    if waits.error == Some(DialError::ProxyUnreachable.to_string()) {
        return actor::Ladder::default();
    }
    actor::Ladder {
        failures: waits.attempts,
        next_attempt_ms: waits.next.map(unix_ms),
    }
}

/// `lists`: the relays that compare lists.
fn class_of(lists: &HashSet<RelayId>, relay: RelayId) -> Class {
    match lists.contains(&relay) {
        true => Class::Nip77,
        false => Class::Paged,
    }
}
