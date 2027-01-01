//! The relay status rows of collect and the
//! host pauses that they share.
//!
//! - A refusal: the pause that the shared table of the actors holds for the host goes into the rows of every relay
//!   of that host at once (`Rows::refused`).
//! - The end of the 403 rule (rule 7): the census takes its pause out of the rows, and the next tick ends the run of
//!   refusals of the host in the table (`Rows::end_403`).
//! - The 10 s tick (`Writing::tick`): the rows give the table each pause in force that it does not hold yet (another
//!   role wrote it, or an earlier process); each pause of the table that the rows do not hold yet is written again
//!   (its first write failed); then one statement writes the tick columns of each relay, from its actor's snapshot and
//!   collect's own values, where one changed, and what the actors asked and how the relays refused since the tick
//!   before (`Asks`).
//! - One task has the connection of the rows and does all of this (`Writing`): a write that PostgreSQL holds makes the
//!   rows late and nothing else, least of all the `governor` row, the heartbeat of collect. The ticks that come
//!   meanwhile are one tick, the newest.
//! - The start (`Rows::start`) takes the pauses of the rows before any actor dials, and the stop writes the last
//!   snapshot of each actor (`Writing::last`).
//! - The tick tells the stage summary what it saw (`Seen`): the socket state of each running relay as its row gets it,
//!   with the run of refused rounds that the rows held at their last read, and the host of each with its pause.
//! - `invalid` counts what the readings rejected in the UTC day
//!   (`Board::rejected`). The counts of the day that an earlier process wrote into a row are added once, at the first write,
//!   so a restart keeps them.
//!
//! The columns that other writers own keep the values of the row: the probe fields, the run of refused rounds, the pause and
//! the counters. The write of a probe and the tick hold one lock (`Board::writes`), so a tick never writes back a probe
//! field that it read before that probe was written.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::asks::Asks;
use bigbrotr_core::doc::HistoryState;
use bigbrotr_core::refusal::Pause;
use bigbrotr_core::relay_check::{Standing, State};
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::verify::Reject;
use bigbrotr_core::{RelayId, clock};
use bigbrotr_net::actor::status::{self as net_status, Fault, Outcome, Socket, Status};
use bigbrotr_net::addr::Table;
use bigbrotr_net::dial::DialError;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::relay_status::{self, Listed, NoLive, Tick};
use bigbrotr_store::writer::{ColdBytes, Lanes};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use super::flow::{Actors, Shares, read_actors};
use super::metrics::OUT_OF_FILTER;
use super::relays;
use super::stages::{States, Tally};
use crate::date::unix_ms;
use crate::relay::check;
use crate::status::stages::NoOther;

/// The URL of each relay that has an actor: the role and the runner add one with each actor they start.
pub(super) type Urls = Arc<RwLock<BTreeMap<RelayId, RelayUrl>>>;

const DAY_MS: i64 = 86_400_000;
/// The `last_error` of a relay that the network of this host kept from being reached (`Fault::Path`).
const NO_CONNECTION: &str = "the network of this host takes no new connection";

/// What the history runner and the admission stage tell the rows, shared with them. A clone is the same board.
#[derive(Clone, Default)]
pub(super) struct Board {
    pub(super) urls: Urls,
    /// The registry host id of each relay: the `host` of its `checks` rows (`evidence`). A relay row with no host has
    /// none here, and its connections give no row (`Epoch::push_check` refuses host 0).
    hosts: Arc<RwLock<HashMap<RelayId, u32>>>,
    /// The relays that collect reads or asks, as the runner last read the registry. The URL of one that left stays: its
    /// last connection may end after it.
    asked: Arc<RwLock<BTreeSet<RelayId>>>,
    /// The relays with no live place and why, as the runner last placed them.
    revisit: Arc<Mutex<BTreeMap<RelayId, relays::Reason>>>,
    /// The address that the last live socket of each relay reached; none behind a proxy.
    peers: Arc<Mutex<HashMap<RelayId, IpAddr>>>,
    /// The hosts whose pause the 403 rule holds (`Barred`), as the last read of the rows left them, and the relays
    /// that have no actor for it.
    barred: Arc<Mutex<Barred>>,
    /// How the relays stand whose last check is not written yet.
    standings: Arc<Mutex<BTreeMap<RelayId, Standing>>>,
    /// The relays that do not answer: nothing but their checks connects to them, and an answer ends it.
    silent: Arc<Mutex<BTreeSet<RelayId>>>,
    /// The last snapshot of each actor that the runner stopped, for the next tick.
    ended: Arc<Mutex<Vec<(RelayId, Status)>>>,
    invalid: Arc<Mutex<Counts>>,
    /// Whether history goes on with each relay, as the runner's last plan said it.
    history: Arc<Mutex<BTreeMap<RelayId, HistoryState>>>,
    /// Held by each write of the tick columns.
    writes: Arc<tokio::sync::Mutex<()>>,
}

/// The counts of each relay in its latest UTC day: the column `invalid`.
#[derive(Default)]
struct Counts {
    /// The counts that an earlier process wrote into the rows are taken.
    seeded: bool,
    days: HashMap<RelayId, Day>,
}

struct Day {
    /// Days since 1970-01-01, UTC.
    day: i64,
    /// In `invalid` by reject reason, keyed as the session rows key it (`too_large:<kind>`).
    counts: BTreeMap<String, u64>,
}

impl Counts {
    /// Adds `counts` to the day `day` of `relay`. A later day starts again from them; an earlier one is over for the
    /// row, so its late counts go nowhere.
    fn add(&mut self, relay: RelayId, day: i64, counts: impl IntoIterator<Item = (String, u64)>) {
        let d = self.days.entry(relay).or_insert_with(|| Day {
            day,
            counts: BTreeMap::new(),
        });
        if d.day > day {
            return;
        }
        if d.day < day {
            *d = Day {
                day,
                counts: BTreeMap::new(),
            };
        }
        for (key, n) in counts {
            let c = d.counts.entry(key).or_default();
            *c = c.saturating_add(n);
        }
    }

    /// The counts of each relay that has some on the UTC day of `at`.
    fn on(&self, at: SystemTime) -> impl Iterator<Item = (RelayId, &BTreeMap<String, u64>)> {
        let day = unix_ms(at).div_euclid(DAY_MS);
        self.days
            .iter()
            .filter(move |(_, d)| d.day == day && !d.counts.is_empty())
            .map(|(relay, d)| (*relay, &d.counts))
    }

    /// Adds, once, the counts of the UTC day of `at` that an earlier process wrote; `of` reads them from a row. A row's
    /// `at` is the time of the last tick that changed it, and a tick of a later day writes that day's counts, so a row
    /// whose `at` is in the day holds counts of the day.
    fn seed(&mut self, rows: &[Listed], at: SystemTime, of: impl Fn(&Tick) -> Vec<(String, u64)>) {
        if std::mem::replace(&mut self.seeded, true) {
            return;
        }
        let day = unix_ms(at).div_euclid(DAY_MS);
        for l in rows {
            let Ok(relay) = u32::try_from(l.row.tick.relay) else {
                continue;
            };
            let counts = of(&l.row.tick);
            if !counts.is_empty() && unix_ms(l.row.at).div_euclid(DAY_MS) == day {
                self.add(RelayId(relay), day, counts);
            }
        }
    }
}

/// The counts of one level of a JSON object of a row; a value that is no count is not taken.
fn counts_of(v: &serde_json::Value) -> impl Iterator<Item = (&String, u64)> {
    v.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, n)| Some((key, n.as_u64()?)))
}

/// The hosts that get no new connection of collect beside the daily check of the census.
#[derive(Default)]
struct Barred {
    /// By host: the end of the pause that the rule set last, in Unix ms.
    hosts: HashMap<String, i64>,
    out: BTreeSet<RelayId>,
}

/// The end of a pause alone gives no actor back for this long: the census checks the host again in that time, and
/// either renews the pause or ends it.
const BARRED_REST_MS: i64 = 3_600_000;

/// A key of a session's `rejected` map that is a reject reason: `skipped` and `out_of_filter` are counted and
/// dropped, never errors.
fn is_reject(key: &str) -> bool {
    key != Reject::SKIPPED && key != OUT_OF_FILTER
}

impl Board {
    pub(super) fn url(&self, relay: RelayId) -> Option<RelayUrl> {
        self.urls
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&relay)
            .cloned()
    }

    /// The relays that collect reads or asks.
    pub(super) fn relays(&self) -> Vec<RelayId> {
        let asked = self.asked.read().unwrap_or_else(PoisonError::into_inner);
        asked.iter().copied().collect()
    }

    /// The runner read the registry: collect asks these relays, and no other one.
    pub(super) fn asks(&self, relays: BTreeSet<RelayId>) {
        *self.asked.write().unwrap_or_else(PoisonError::into_inner) = relays;
    }

    /// The registry host id of `relay`, when its row has one.
    pub(super) fn host(&self, relay: RelayId) -> Option<u32> {
        self.hosts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&relay)
            .copied()
    }

    pub(super) fn standings(&self) -> MutexGuard<'_, BTreeMap<RelayId, Standing>> {
        (self.standings.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// Where `relay` is asked, when its row has a host.
    pub(super) fn place(&self, relay: RelayId) -> Option<(Network, u32)> {
        Some((self.url(relay)?.network(), self.host(relay)?))
    }

    /// `relay` runs with `url`, on the registry host `host` (0: its row has none).
    pub(super) fn add(&self, relay: RelayId, url: RelayUrl, host: u32) {
        self.urls
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(relay, url);
        let mut hosts = self.hosts.write().unwrap_or_else(PoisonError::into_inner);
        if host == 0 {
            hosts.remove(&relay);
        } else {
            hosts.insert(relay, host);
        }
    }

    /// A new live socket of `relay` reached `ip`; `None` behind a proxy.
    pub(super) fn reached(&self, relay: RelayId, ip: Option<IpAddr>) {
        let mut peers = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
        match ip {
            Some(ip) => peers.insert(relay, ip.to_canonical()),
            None => peers.remove(&relay),
        };
    }

    pub(super) fn peer(&self, relay: RelayId) -> Option<IpAddr> {
        self.peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&relay)
            .copied()
    }

    fn barred(&self) -> std::sync::MutexGuard<'_, Barred> {
        self.barred.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How relays stand now, for the next write of the rows and for who is read.
    pub(super) fn stand(&self, now_ms: i64, changed: Vec<(RelayId, Standing)>) {
        let mut silent = self.silent.lock().unwrap_or_else(PoisonError::into_inner);
        for (relay, standing) in &changed {
            match standing.at(now_ms).state {
                State::NoAnswer | State::Error => silent.insert(*relay),
                _ => silent.remove(relay),
            };
        }
        drop(silent);
        self.standings().extend(changed);
    }

    pub(super) fn is_silent(&self, relay: RelayId) -> bool {
        let silent = self.silent.lock().unwrap_or_else(PoisonError::into_inner);
        silent.contains(&relay)
    }

    /// Whether the 403 rule holds the host of `url`.
    pub(super) fn bars(&self, url: &RelayUrl) -> bool {
        self.barred().hosts.contains_key(url.host())
    }

    /// The relays that have no actor because of the 403 rule: the summary counts them beside the actors.
    pub(super) fn out(&self, relays: BTreeSet<RelayId>) {
        self.barred().out = relays;
    }

    fn revisit_of(&self) -> MutexGuard<'_, BTreeMap<RelayId, relays::Reason>> {
        self.revisit.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The runner gave `placed` no live place.
    pub(super) fn revisit(&self, placed: &BTreeMap<RelayId, relays::Reason>) {
        self.revisit_of().clone_from(placed);
    }

    pub(super) fn history_of(&self) -> MutexGuard<'_, BTreeMap<RelayId, HistoryState>> {
        self.history.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// What the plan says of the history of each relay that it knows.
    pub(super) fn history(&self, states: BTreeMap<RelayId, HistoryState>) {
        *self.history_of() = states;
    }

    /// The actor of `relay` ended with `last`: the next tick writes it, so the row of a removed relay shows how it
    /// ended.
    pub(super) fn ended(&self, relay: RelayId, last: Status) {
        self.ended
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((relay, last));
    }

    /// A session of `relay` ended at `ended_ms` with `rejected`, the counts of its final row: its reject reasons count
    /// in the UTC day of its end.
    pub(super) fn rejected(&self, relay: RelayId, ended_ms: i64, rejected: &BTreeMap<String, u32>) {
        let counts: Vec<(String, u64)> = rejected
            .iter()
            .filter(|(key, n)| is_reject(key) && **n > 0)
            .map(|(key, n)| (key.clone(), u64::from(*n)))
            .collect();
        if !counts.is_empty() {
            self.invalid()
                .add(relay, ended_ms.div_euclid(DAY_MS), counts);
        }
    }

    /// The `invalid` value of each relay with a count on the UTC day of `at`.
    pub(super) fn invalid_on(&self, at: SystemTime) -> HashMap<RelayId, serde_json::Value> {
        self.invalid()
            .on(at)
            .map(|(relay, counts)| (relay, serde_json::json!(counts)))
            .collect()
    }

    /// Once per process, at the first read of the rows by a write of the tick columns, at `at`: the counts of that
    /// UTC day that an earlier process wrote. No row holds a count of this process then, as that write is its first.
    fn seed(&self, rows: &[Listed], at: SystemTime) {
        self.invalid().seed(rows, at, |t| {
            let counts = t.invalid.iter().flat_map(counts_of);
            counts.map(|(key, n)| (key.clone(), n)).collect()
        });
    }

    fn invalid(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.invalid.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lock of a write of the tick columns outside the tick: the probe of the runner.
    pub(super) async fn write(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.writes.lock().await
    }

    fn take_ended(&self) -> Vec<(RelayId, Status)> {
        std::mem::take(&mut *self.ended.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Puts back the snapshots of a write that failed, before any that came during it: the later one of a relay wins.
    fn put_back(&self, earlier: Vec<(RelayId, Status)>) {
        let mut ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        let later = std::mem::replace(&mut *ended, earlier);
        ended.extend(later);
    }
}

/// What a tick saw of the running relays, for the stage summary of the same instant.
#[derive(Debug, Default)]
pub(super) struct Seen {
    /// The relays by socket state, as the rows of the tick hold them.
    pub(super) states: States,
    /// Of the live sockets those on the path of the network (`Table::on_path`), which a full network counts.
    pub(super) on_path: u32,
    /// The hosts of the relays, and those of them whose refusal pause runs.
    pub(super) hosts: BTreeSet<String>,
    pub(super) paused: BTreeSet<String>,
    /// The relays with a history request that waits for their host now, with the host (`Status::host_wait`).
    pub(super) host_waits: BTreeMap<RelayId, String>,
    /// Those of them whose request waits for a new connection, not for the pace of the host.
    pub(super) dial_waits: BTreeSet<RelayId>,
    /// The relays whose cold rows of history are at their part (`Acting::is_history_held`).
    pub(super) cold_full: BTreeSet<RelayId>,
    /// The relays whose actor holds history permits: a history request in flight.
    pub(super) requests: u32,
    /// The flow fills it in.
    pub(super) no_other: Option<NoOther>,
}

/// The writer of the rows, on a PostgreSQL connection of its own that opens again after it ended.
pub(super) struct Rows {
    coordination: Coordination,
    table: Table,
    asks: Asks,
    board: Board,
    actors: Actors,
    shares: Shares,
    cold: Lanes<watch::Receiver<ColdBytes>>,
    /// The start of the run of refused rounds of each relay, Unix ms, at the last read of the rows.
    refused_since: Mutex<HashMap<i32, i64>>,
    /// By host, one relay of each host whose pause was that of the 403 rule at the last read of the rows.
    daily: Mutex<HashMap<String, RelayUrl>>,
}

impl Rows {
    /// The rows of the role, started before any actor dials: the pauses in force in the rows go into the table, so
    /// no actor dials a paused host, also after a restart. Not read: the first tick takes them.
    pub(super) async fn start(
        coordination: Coordination,
        (table, asks): (Table, Asks),
        board: Board,
        actors: Actors,
        shares: Shares,
        cold: Lanes<watch::Receiver<ColdBytes>>,
    ) -> Rows {
        let rows = Rows {
            coordination,
            table,
            asks,
            board,
            actors,
            shares,
            cold,
            refused_since: Mutex::default(),
            daily: Mutex::default(),
        };
        match rows.coordination.relay_statuses().await {
            Ok(listed) => rows.read_pauses(&listed, clock::now()),
            Err(e) => {
                tracing::warn!(error = %e, "host pauses not read at the start; the first tick reads them")
            }
        }
        rows
    }

    /// The actors of `relays` were refused: the pause of each host goes into the rows of all its relays, once per
    /// host. A write that fails is written again at the next tick. `tally` counts the hosts whose pause runs, before the
    /// write: a PostgreSQL that is slow holds up no count.
    async fn refused(&self, relays: impl IntoIterator<Item = RelayId>, tally: &Tally) {
        let at = clock::now();
        let mut hosts = HashSet::new();
        for relay in relays {
            let Some(url) = self.board.url(relay) else {
                continue;
            };
            let Some(pause) = self.table.paused(&url) else {
                continue;
            };
            if hosts.insert(url.host().to_owned()) {
                tally.refused(unix_ms(at), [url.host().to_owned()]);
                self.pause_host(relay, at, pause).await;
            }
        }
    }

    /// The snapshot of each running actor.
    fn running(&self) -> Snapshots {
        read_actors(&self.actors)
            .iter()
            .map(|(relay, a)| (*relay, a.status()))
            .collect()
    }

    /// Puts the rows to work in a task of their own (`Writing`), with the relays of `refused` that the stage saw
    /// refused; `tally` gets their hosts.
    pub(super) fn begin(self, refused: mpsc::UnboundedReceiver<RelayId>, tally: Tally) -> Writing {
        let rows = Arc::new(self);
        let (due, due_rx) = watch::channel(None);
        let (done, done_rx) = watch::channel(None);
        let mut task = JoinSet::new();
        task.spawn(Arc::clone(&rows).run(due_rx, done, refused, tally));
        Writing {
            rows,
            due,
            done: done_rx,
            task,
        }
    }

    /// Writes the rows of each tick of `due`, then says its time on `done`, and between two ticks the pause of each
    /// relay of `refused`, until `due` closes.
    async fn run(
        self: Arc<Self>,
        mut due: watch::Receiver<Option<Due>>,
        done: watch::Sender<Option<SystemTime>>,
        mut refused: mpsc::UnboundedReceiver<RelayId>,
        tally: Tally,
    ) {
        loop {
            tokio::select! {
                Some(relay) = refused.recv() => {
                    // The refusals that came meanwhile go with it: a host refused many times is written once.
                    let mut relays = BTreeSet::from([relay]);
                    while let Ok(r) = refused.try_recv() {
                        relays.insert(r);
                    }
                    self.refused(relays, &tally).await;
                }
                changed = due.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    let tick = due.borrow_and_update().clone();
                    if let Some((at, snapshots)) = tick {
                        self.write(at, snapshots).await;
                        done.send_replace(Some(at));
                    }
                }
            }
        }
    }

    /// A newer check that came while the write failed wins.
    async fn write_standings(&self) {
        let rows: Vec<_> = std::mem::take(&mut *self.board.standings())
            .into_iter()
            .collect();
        if let Err(e) = self.coordination.keep_relay_standings(&rows).await {
            tracing::warn!(error = %e, "how the relays stand is not written; the next tick writes it");
            let mut waits = self.board.standings();
            for (relay, standing) in rows {
                waits.entry(relay).or_insert(standing);
            }
        }
    }

    /// Writes the rows of `snapshots`, and what the actors asked since the last write.
    pub(super) async fn write(&self, at: SystemTime, snapshots: Snapshots) {
        let _writes = self.board.writes.lock().await;
        self.write_standings().await;
        let ended = self.board.take_ended();
        let rows = match self.coordination.relay_statuses().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "relay status rows not read; the next tick writes them");
                self.board.put_back(ended);
                return;
            }
        };
        self.read_pauses(&rows, at);
        self.board.seed(&rows, at);
        // A running actor of a relay wins over the last snapshot of an earlier actor of it. The others wait for the
        // next tick if this write fails: no actor of theirs gives a later snapshot.
        let running: HashSet<RelayId> = snapshots.iter().map(|(relay, _)| *relay).collect();
        let removed: Vec<(RelayId, Status)> = ended
            .iter()
            .filter(|(relay, _)| !running.contains(relay))
            .cloned()
            .collect();
        let snapshots: BTreeMap<RelayId, Status> = ended.into_iter().chain(snapshots).collect();
        let rows: HashMap<i32, &Listed> = rows.iter().map(|l| (l.row.tick.relay, l)).collect();
        self.write_pauses(at, &rows, snapshots.keys().copied())
            .await;
        let cold = Lanes::each(|lane| self.cold.of(lane).borrow().clone());
        let cold_of = |relay| cold.both().iter().filter_map(|c| c.relays.get(relay)).sum();
        let shares = self.shares.of(unix_ms(at));
        let revisit = self.board.revisit_of().clone();
        let history = self.board.history_of().clone();
        let mut invalid = self.board.invalid_on(at);
        let ticks: Vec<Tick> = snapshots
            .iter()
            .filter_map(|(relay, s)| {
                let key = i32::try_from(relay.0).ok()?;
                let ours = Ours {
                    cold: cold_of(relay),
                    invalid: invalid.remove(relay),
                    revisit: revisit.get(relay).copied(),
                    history: history.get(relay).copied(),
                    no_other: shares
                        .as_ref()
                        .filter(|_| running.contains(relay))
                        .map(|m| m.get(relay).copied().unwrap_or(0.0)),
                };
                Some(tick(key, rows.get(&key).map(|l| &l.row.tick), s, ours))
            })
            .collect();
        // The counts since the last tick. Those of a relay with no snapshot here wait for the tick that has one.
        let (asked, later) = (self.asks.take().into_iter())
            .partition::<HashMap<_, _>, _>(|(relay, _)| snapshots.contains_key(relay));
        self.asks.give_back(later);
        let left = values_left(&rows, &snapshots);
        let written = (self.coordination).tick_relay_status(at, &ticks, &left, &asked);
        if let Err(e) = written.await {
            tracing::warn!(error = %e, "relay status rows not written; the next tick writes them");
            self.board.put_back(removed);
            // A write whose answer was lost can be in the rows: then they count this tick twice, never not at all.
            self.asks.give_back(asked);
        }
    }

    /// The socket state of each of `snapshots` with the run of refused rounds of its row, and the hosts of the relays
    /// with their pauses. It reads no row, so no statement holds it.
    fn seen(&self, at: SystemTime, snapshots: &[(RelayId, Status)]) -> Seen {
        let at_ms = unix_ms(at);
        let mut seen = Seen {
            no_other: Some(self.shares.sample(at_ms)),
            cold_full: (read_actors(&self.actors).iter())
                .filter(|(_, actor)| actor.is_history_held())
                .map(|(relay, _)| *relay)
                .collect(),
            ..Seen::default()
        };
        // One with no live connection by rule waits for its next probe, up to a week, and for no turn.
        let undialled =
            |s: &Status| s.socket == Socket::Probe && s.outcome.is_none() && s.no_live.is_none();
        let undialled = snapshots.iter().filter(|(_, s)| undialled(s)).count();
        seen.states.first_dial = u32::try_from(undialled).unwrap_or(u32::MAX);
        let since = (self.refused_since.lock()).unwrap_or_else(PoisonError::into_inner);
        // A relay with no actor because of the 403 rule still refuses this installation.
        let out = self.board.barred().out.clone();
        let places = self.board.revisit_of().clone();
        let of = |(relay, s): &(RelayId, Status)| {
            let why = no_live(s, places.get(relay).copied());
            (*relay, s.socket, why, s.history_bytes, s.host_wait)
        };
        let refused = |relay: &RelayId| (*relay, Socket::Refused, None, 0, false);
        let relays = snapshots.iter().map(of).chain(out.iter().map(refused));
        for (relay, socket, why, history_bytes, host_wait) in relays {
            let run = i32::try_from(relay.0)
                .ok()
                .and_then(|k| since.get(&k).copied());
            seen.states.count(socket, why, run, at_ms);
            if history_bytes > 0 {
                seen.requests += 1;
            }
            if let Some(url) = self.board.url(relay) {
                if socket == Socket::Connected && self.table.on_path(&url) {
                    seen.on_path += 1;
                }
                if self.table.paused(&url).is_some() {
                    seen.paused.insert(url.host().to_owned());
                }
                if host_wait {
                    seen.host_waits.insert(relay, url.host().to_owned());
                    if self.table.dial_waits(&url) {
                        seen.dial_waits.insert(relay);
                    }
                }
                seen.hosts.insert(url.host().to_owned());
            }
        }
        seen
    }

    /// The pauses of `rows`, read at `at`, go into the table: first the ends of the 403 rule, then the pauses in force.
    /// The board gets the hosts that the rule holds. The runs of refused rounds are kept for the summary (`seen`).
    fn read_pauses(&self, rows: &[Listed], at: SystemTime) {
        let since = rows
            .iter()
            .filter_map(|l| Some((l.row.tick.relay, unix_ms(l.row.refused_since?))));
        *(self.refused_since.lock()).unwrap_or_else(PoisonError::into_inner) = since.collect();
        self.end_403(rows);
        self.take_pauses(rows, at);
        self.bar(rows, at);
    }

    /// Ends the run of refusals in the table of each host whose pause is no longer that of the 403 rule since the last
    /// read of the rows: the census took it out at the first answer that is no 403, and the table would write the old
    /// pause back (`write_pauses`) and double its wait. A pause that took its
    /// place comes back with `take_pauses`; so does the one of the next daily 403, which the census has not judged yet.
    fn end_403(&self, rows: &[Listed]) {
        let daily: HashMap<String, RelayUrl> = rows
            .iter()
            .filter(|l| l.row.refused_daily)
            .filter_map(|l| canonical(&l.url).ok())
            .map(|url| (url.host().to_owned(), url))
            .collect();
        let mut last = self.daily.lock().unwrap_or_else(PoisonError::into_inner);
        for (host, url) in last.iter() {
            if !daily.contains_key(host) {
                self.table.end_refusals(url);
            }
        }
        *last = daily;
    }

    /// Each pause of `rows` in force at `at` that ends later than the table's pause of its host goes into the table.
    fn take_pauses(&self, rows: &[Listed], at: SystemTime) {
        let now = unix_ms(at);
        for l in rows {
            let Some(until_ms) = l.row.refused_until.map(unix_ms).filter(|&u| u > now) else {
                continue;
            };
            let Ok(url) = canonical(&l.url) else {
                continue;
            };
            if self
                .table
                .paused(&url)
                .is_some_and(|p| p.until_ms >= until_ms)
            {
                continue;
            }
            let wait_s = l
                .row
                .refused_wait
                .and_then(|w| u32::try_from(w).ok())
                .unwrap_or(0);
            self.table.pause(&url, Pause { until_ms, wait_s });
        }
    }

    /// The hosts that the 403 rule holds at `at`: those of a pause of the rule in `rows`, until `BARRED_REST_MS` after
    /// its end. Also when another pause has taken its place since that end: it can be of the next daily 403, which the
    /// census writes at the answer and makes a pause of the rule only when it judges the round.
    fn bar(&self, rows: &[Listed], at: SystemTime) {
        let now = unix_ms(at);
        let mut barred = self.board.barred();
        let before = std::mem::take(&mut barred.hosts);
        for l in rows {
            let (Some(until), Ok(url)) = (l.row.refused_until.map(unix_ms), canonical(&l.url))
            else {
                continue;
            };
            let last = before.get(url.host()).copied().filter(|&u| u <= now);
            let end = if l.row.refused_daily {
                Some(until)
            } else {
                last
            };
            if let Some(end) = end.filter(|&u| now < u + BARRED_REST_MS) {
                let host = barred.hosts.entry(url.host().to_owned()).or_insert(end);
                *host = end.max(*host);
            }
        }
    }

    /// Each pause of the table in force for a relay of `relays` that its row does not hold yet is written, once per
    /// host: a pause whose write failed, or one that a refusal set between two reads.
    async fn write_pauses(
        &self,
        at: SystemTime,
        rows: &HashMap<i32, &Listed>,
        relays: impl Iterator<Item = RelayId>,
    ) {
        let mut hosts = HashSet::new();
        for relay in relays {
            let Some(url) = self.board.url(relay) else {
                continue;
            };
            let Some(pause) = self.table.paused(&url) else {
                continue;
            };
            let held = i32::try_from(relay.0)
                .ok()
                .and_then(|k| rows.get(&k))
                .and_then(|l| l.row.refused_until)
                .is_some_and(|u| unix_ms(u) >= pause.until_ms);
            if !held && hosts.insert(url.host().to_owned()) {
                self.pause_host(relay, at, pause).await;
            }
        }
    }

    async fn pause_host(&self, relay: RelayId, at: SystemTime, pause: Pause) {
        let until = time(pause.until_ms).unwrap_or(at);
        let wait = i32::try_from(pause.wait_s).unwrap_or(i32::MAX);
        if let Err(e) = self.coordination.pause_host(relay, at, until, wait).await {
            tracing::warn!(error = %e, relay_id = relay.0, "host pause not written; the next tick writes it");
        }
    }
}

/// The snapshots of the actors.
type Snapshots = Vec<(RelayId, Status)>;

/// A tick to write: its time and the snapshots of that time.
type Due = (SystemTime, Snapshots);

/// The rows at work in their task, which ends with this value.
pub(super) struct Writing {
    rows: Arc<Rows>,
    /// The newest tick.
    due: watch::Sender<Option<Due>>,
    /// The time of the last tick whose write ended.
    done: watch::Receiver<Option<SystemTime>>,
    task: JoinSet<()>,
}

impl Writing {
    /// The 10 s tick at `at`: what it saw of the running relays. The write of their rows begins, after the one that
    /// still runs; the tick waits for neither.
    pub(super) fn tick(&self, at: SystemTime) -> Seen {
        let before = self.due.borrow().as_ref().map(|(at, _)| *at);
        if before != *self.done.borrow() {
            tracing::warn!(
                "the relay status rows are late: PostgreSQL still holds the write of an earlier tick"
            );
        }
        let running = self.rows.running();
        let seen = self.rows.seen(at, &running);
        self.due.send_replace(Some((at, running)));
        seen
    }

    /// The stop: ends the task after the write that runs, then writes the last snapshot of each actor of the role, as
    /// `Handle::join` gave it, with every count that memory still holds.
    pub(super) async fn last(mut self, at: SystemTime, joined: Snapshots) {
        drop(self.due);
        while self.task.join_next().await.is_some() {}
        self.rows.write(at, joined).await;
    }
}

/// Only a running actor has a share and a history that goes on: nothing renews those of another relay, which would count
/// as the ones of now once the relay is `active` again. A relay that left while collect was down has a row and no
/// snapshot: both values go, and the row keeps its `at`, the time that its other values are of (`Board::seed`).
fn values_left(
    rows: &HashMap<i32, &Listed>,
    snapshots: &BTreeMap<RelayId, Status>,
) -> Vec<(SystemTime, Tick)> {
    let left = rows.values().filter(|l| {
        let relay = u32::try_from(l.row.tick.relay);
        let tick = &l.row.tick;
        (tick.seen_on_no_other.is_some() || tick.history.is_some())
            && !relay.is_ok_and(|r| snapshots.contains_key(&RelayId(r)))
    });
    left.map(|l| {
        let tick = Tick {
            seen_on_no_other: None,
            history: None,
            ..l.row.tick.clone()
        };
        (l.row.at, tick)
    })
    .collect()
}

/// The values of a row that collect knows beside the actor; `None` clears a column, but for `history`, where it says that no
/// plan has said it and the row keeps its value.
struct Ours {
    cold: u64,
    invalid: Option<serde_json::Value>,
    revisit: Option<relays::Reason>,
    history: Option<HistoryState>,
    no_other: Option<f64>,
}

/// The tick columns of `relay`: the row's own `base` with the snapshot `s` and `ours` over it.
fn tick(relay: i32, base: Option<&Tick>, s: &Status, ours: Ours) -> Tick {
    let mut t = base.cloned().unwrap_or_else(|| Tick::new(relay));
    t.socket = match s.socket {
        Socket::Probe => relay_status::Socket::Probe,
        Socket::Connected => relay_status::Socket::Connected,
        Socket::Backoff => relay_status::Socket::Backoff,
        Socket::Refused => relay_status::Socket::Refused,
        Socket::Spent => relay_status::Socket::Spent,
        Socket::Revisit => relay_status::Socket::Revisit,
    };
    (t.outcome, t.outcome_reason) = match s.outcome {
        None => (None, None),
        Some(Outcome::Answered) => (Some(relay_status::Outcome::Answered), None),
        Some(Outcome::Failed(r)) => (Some(relay_status::Outcome::Failed), reason(r)),
        Some(Outcome::Refused(r)) => (
            Some(relay_status::Outcome::Refused),
            Some(r.key().to_owned()),
        ),
    };
    t.outcome_at = s.outcome_at_ms.and_then(time);
    t.failed_run = i16::try_from(s.failed_run).unwrap_or(i16::MAX);
    t.attempts = i32::try_from(s.attempts).unwrap_or(i32::MAX);
    t.next_attempt = s.next_attempt_ms.and_then(time);
    t.last_error = s.last_error.and_then(|fault| match fault {
        Fault::Check(r) => reason(r),
        Fault::Proxy => Some(DialError::ProxyUnreachable.to_string()),
        Fault::Path => Some(NO_CONNECTION.to_owned()),
    });
    t.live_rate = Some(real(s.live_rate));
    t.live_event_at = s.live_event_at_ms.and_then(time);
    // The row keeps the answer of the relay across a restart: the actor knows none until its first subscription.
    if let Some(f) = s.live_filter {
        t.live_filter = Some(check::filter_column(f));
    }
    if s.auth_required.is_some() {
        t.auth_required = s.auth_required;
    }
    t.bucket = Some(real(s.bucket));
    t.read_pause_ms = Some(i64::try_from(s.read_pause.as_millis()).unwrap_or(i64::MAX));
    t.history_bytes = Some(int(s.history_bytes));
    t.served_today = Some(int(s.served_today));
    t.silence_closes = Some(i32::try_from(s.silence_closes).unwrap_or(i32::MAX));
    t.cold_bytes = Some(int(ours.cold));
    t.invalid = ours.invalid;
    if ours.history.is_some() {
        t.history = ours.history;
    }
    t.seen_on_no_other = ours.no_other.map(real);
    t.no_live = no_live(s, ours.revisit);
    t
}

/// Why the relay of `s` has no live connection, by rule: the one place that says it, for its row and for the counts.
/// `place`: why the runner gave it no live place. One that refuses live has its place until the next read of the registry.
fn no_live(s: &Status, place: Option<relays::Reason>) -> Option<NoLive> {
    let why = match s.socket {
        Socket::Revisit => place,
        Socket::Probe => s.no_live.map(relays::Reason::Refuses),
        _ => None,
    };
    why.map(|why| match why {
        relays::Reason::LiveBudget => NoLive::LiveBudget,
        relays::Reason::AddressCap => NoLive::AddressCap,
        relays::Reason::TrafficLimit => NoLive::TrafficLimit,
        relays::Reason::Refuses(net_status::NoLive::AuthRequired) => NoLive::AuthRequired,
        relays::Reason::Refuses(net_status::NoLive::Blocked) => NoLive::Blocked,
    })
}

/// The name of a check reason, as the `checks` rows store it.
fn reason(r: CheckReason) -> Option<String> {
    serde_json::to_value(r)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
}

fn time(unix_ms: i64) -> Option<SystemTime> {
    u64::try_from(unix_ms)
        .ok()
        .map(|ms| UNIX_EPOCH + Duration::from_millis(ms))
}

fn int(x: u64) -> i64 {
    i64::try_from(x).unwrap_or(i64::MAX)
}

// The column is a `real`: its last bits change no reading of a rate, a level or a share.
#[allow(clippy::as_conversions, clippy::cast_possible_truncation)]
fn real(x: f64) -> f32 {
    x as f32
}

#[cfg(test)]
pub(super) mod tests;
