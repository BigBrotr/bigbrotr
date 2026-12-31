//! The relay status rows of collect (docs/spec/flow.md#status, docs/spec/data.md#postgresql, `relay_status`) and the
//! host pauses that they share (docs/spec/collect.md#backoff, rule 1).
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
//! - `pinned` is the writer's (`ColdBytes::pinned`); `invalid` counts the reject reasons of the session ends of the
//!   UTC day (`Board::rejected`), and `spot_checks_day` the spot checks by claim and result (`Board::spot`). The counts
//!   of the day that an earlier process wrote into a row are added once, at the first write, so a restart keeps them.
//! - `class` and `depth_limit` get what the failed sessions of a relay changed since its probe (`Board::judged`).
//!
//! The columns that other writers own keep the values of the row: the other probe fields, the run of refused rounds,
//! the pause and the counters. The runner's probe write and the tick hold one lock (`Board::writes`), so a tick never
//! writes back a probe field that it read before that probe was written.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::asks::Asks;
use bigbrotr_core::doc::HistoryState;
use bigbrotr_core::refusal::Pause;
use bigbrotr_core::relay_state::CheckReason;
use bigbrotr_core::url::{RelayUrl, canonical};
use bigbrotr_core::verify::Reject;
use bigbrotr_core::{Class, RelayId};
use bigbrotr_net::actor::status::{self as net_status, Fault, Outcome, Socket, Status};
use bigbrotr_net::addr::Table;
use bigbrotr_net::dial::DialError;
use bigbrotr_store::coordination::Coordination;
use bigbrotr_store::pg::rows::relay_status::{self, Listed, NoLive, Tick};
use bigbrotr_store::writer::{ColdBytes, Lanes};
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;

use super::admit::OUT_OF_FILTER;
use super::flow::{Actors, Shares, read_actors};
use super::relays;
use super::scheduler::samples::After;
use super::stages::{States, Tally};
use crate::config::REQUESTS_MAX;
use crate::date::unix_ms;
use crate::metrics::{SpotKind, SpotLabel, SpotResult};
use crate::probe;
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
    /// The ids that wait for a body (`relay_status.wanted`).
    wanted: Arc<Mutex<Wanted>>,
    /// The copies so far of each open session of each relay (`relay_status.open_found`).
    found: Arc<Mutex<HashMap<RelayId, BTreeMap<u64, u64>>>>,
    /// The relays with no live place and why, as the runner last placed them.
    revisit: Arc<Mutex<BTreeMap<RelayId, relays::Reason>>>,
    /// The start of the oldest live gap of each relay that no recovery answered, as its actors reported it, else as the
    /// start read it (docs/spec/collect.md#live, "Recovery after a gap"): where the next actor of the relay starts.
    gaps: Arc<Mutex<HashMap<RelayId, Option<i64>>>>,
    /// The address that the last live socket of each relay reached; none behind a proxy.
    peers: Arc<Mutex<HashMap<RelayId, IpAddr>>>,
    /// The hosts whose pause the 403 rule holds (`Barred`), as the last read of the rows left them, and the relays
    /// that have no actor for it.
    barred: Arc<Mutex<Barred>>,
    /// The last snapshot of each actor that the runner stopped, for the next tick.
    ended: Arc<Mutex<Vec<(RelayId, Status)>>>,
    invalid: Arc<Mutex<Counts>>,
    /// The spot checks, keyed `<claim>/<result>`.
    spots: Arc<Mutex<Counts>>,
    /// `bb_collect_spot_checks_total`.
    spot_checks: Family<SpotLabel, Counter>,
    /// The class and the depth limit that the runner found and no tick has written yet.
    judged: Arc<Mutex<HashMap<RelayId, After>>>,
    /// The second of an event that each relay gave (`relay_status.given_at`), as the stage kept it last.
    given: Arc<Mutex<HashMap<RelayId, u64>>>,
    /// Whether history goes on with each relay, as the runner's last plan said it.
    history: Arc<Mutex<BTreeMap<RelayId, HistoryState>>>,
    /// Held by each write of the tick columns.
    writes: Arc<tokio::sync::Mutex<()>>,
}

/// The ids that wait for a body, by relay.
#[derive(Clone, Default)]
struct Wanted {
    /// Those of the open pieces of NIP-77 sessions, which the stage holds.
    pieces: HashMap<RelayId, u64>,
    /// The rows of `refetch`, as the runner read them at its last plan step.
    refetches: HashMap<RelayId, u64>,
}

impl Wanted {
    fn of(&self, relay: &RelayId) -> u64 {
        let of = |m: &HashMap<RelayId, u64>| m.get(relay).copied().unwrap_or(0);
        of(&self.pieces) + of(&self.refetches)
    }
}

/// The counts of each relay in its latest UTC day: the columns `invalid` and `spot_checks_day`
/// (docs/spec/data.md#postgresql).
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

/// The hosts that get no new connection of collect beside the daily check of the census (docs/spec/collect.md#backoff,
/// rule 7).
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
/// dropped, never errors (docs/spec/collect.md#verification).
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

    /// The registry host id of `relay`, when its row has one.
    pub(super) fn host(&self, relay: RelayId) -> Option<u32> {
        self.hosts
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&relay)
            .copied()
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

    /// The live gap of `relay` starts at `from`, or it has none.
    pub(super) fn gap(&self, relay: RelayId, from: Option<i64>) {
        self.gaps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(relay, from);
    }

    /// What `gap` said last of `relay`; `None`: nothing in this run.
    pub(super) fn gap_of(&self, relay: RelayId) -> Option<Option<i64>> {
        self.gaps
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&relay)
            .copied()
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

    /// Whether the 403 rule holds the host of `url` (docs/spec/collect.md#backoff, rule 7).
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

    fn wanted(&self) -> MutexGuard<'_, Wanted> {
        self.wanted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn found_of(&self) -> MutexGuard<'_, HashMap<RelayId, BTreeMap<u64, u64>>> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The copies so far of each open session, by its id, of each relay.
    pub(super) fn found(&self, open: HashMap<RelayId, BTreeMap<u64, u64>>) {
        *self.found_of() = open;
    }

    pub(super) fn given_of(&self) -> MutexGuard<'_, HashMap<RelayId, u64>> {
        self.given.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `relay` gave an event of the second `created_at` to a reader with no login.
    pub(super) fn gave(&self, relay: RelayId, created_at: u64) {
        self.given_of().insert(relay, created_at);
    }

    /// The ids in the open pieces of each relay.
    pub(super) fn waiting(&self, pieces: HashMap<RelayId, u64>) {
        self.wanted().pieces = pieces;
    }

    /// The rows of `refetch` of each relay.
    pub(super) fn refetches(&self, rows: HashMap<RelayId, u64>) {
        self.wanted().refetches = rows;
    }

    /// The ids in the open pieces of all relays.
    pub(super) fn all_waiting(&self) -> u64 {
        self.wanted().pieces.values().sum()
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

    /// The board of the role: its spot checks count into `spot_checks`.
    pub(super) fn counting(spot_checks: Family<SpotLabel, Counter>) -> Board {
        Board {
            spot_checks,
            ..Board::default()
        }
    }

    /// One spot check of `relay` ended with `result` at `at_ms`: it counts in the UTC day of its end, and in the metric
    /// (docs/spec/collect.md#spot-checks). One of a deleted target tests no claim of the relay, so its day does not count it.
    pub(super) fn spot(&self, relay: RelayId, at_ms: i64, kind: SpotKind, result: SpotResult) {
        self.spot_checks
            .get_or_create(&SpotLabel { kind, result })
            .inc();
        if kind == SpotKind::DeletedTarget {
            return;
        }
        let key = format!("{}/{}", kind.word(), result.word());
        self.spots()
            .add(relay, at_ms.div_euclid(DAY_MS), [(key, 1)]);
    }

    /// The `spot_checks_day` value of each relay with a check on the UTC day of `at`: by claim, then by result.
    pub(super) fn spots_on(&self, at: SystemTime) -> HashMap<RelayId, serde_json::Value> {
        self.spots()
            .on(at)
            .map(|(relay, counts)| {
                let mut claims: BTreeMap<&str, BTreeMap<&str, u64>> = BTreeMap::new();
                for (key, n) in counts {
                    if let Some((claim, result)) = key.split_once('/') {
                        claims.entry(claim).or_default().insert(result, *n);
                    }
                }
                (relay, serde_json::json!(claims))
            })
            .collect()
    }

    /// The failed sessions of `relay` left it with `after` (docs/spec/collect.md#spot-checks): the next tick writes it.
    pub(super) fn judged(&self, relay: RelayId, after: After) {
        self.judgements().insert(relay, after);
    }

    /// What `judged` said of `relay`, while no tick has written it.
    pub(super) fn judged_of(&self, relay: RelayId) -> Option<After> {
        self.judgements().get(&relay).copied()
    }

    /// A probe of `relay` wrote its class and cleared its depth limit; under the lock of `write`.
    pub(super) fn unjudged(&self, relay: RelayId) {
        self.judgements().remove(&relay);
    }

    fn judgements(&self) -> std::sync::MutexGuard<'_, HashMap<RelayId, After>> {
        self.judged.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Once per process, at the first read of the rows by a write of the tick columns, at `at`: the counts of that
    /// UTC day that an earlier process wrote. No row holds a count of this process then, as that write is its first.
    fn seed(&self, rows: &[Listed], at: SystemTime) {
        self.invalid().seed(rows, at, |t| {
            let counts = t.invalid.iter().flat_map(counts_of);
            counts.map(|(key, n)| (key.clone(), n)).collect()
        });
        self.spots().seed(rows, at, |t| {
            let claims = t.spot_checks_day.iter().filter_map(|v| v.as_object());
            claims
                .flatten()
                .flat_map(|(claim, results)| {
                    counts_of(results).map(move |(result, n)| (format!("{claim}/{result}"), n))
                })
                .collect()
        });
    }

    fn invalid(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.invalid.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spots(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.spots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The reject counts of each relay whose latest day is a UTC day from `from_ms` to `to_ms`: a test whose counts
    /// come at times it does not know reads them so also across a midnight.
    #[cfg(test)]
    pub(super) fn invalid_between(
        &self,
        from_ms: i64,
        to_ms: i64,
    ) -> HashMap<RelayId, BTreeMap<String, u64>> {
        let days = from_ms.div_euclid(DAY_MS)..=to_ms.div_euclid(DAY_MS);
        self.invalid()
            .days
            .iter()
            .filter(|(_, d)| days.contains(&d.day))
            .map(|(relay, d)| (*relay, d.counts.clone()))
            .collect()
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
    /// The relays whose host a higher `requests_per_minute` gives more pace.
    pub(super) at_key: BTreeSet<RelayId>,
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
            Ok(listed) => rows.read_pauses(&listed, SystemTime::now()),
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
        let at = SystemTime::now();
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

    /// One tick at `at` to the end of its write.
    #[cfg(test)]
    pub(super) async fn tick(&self, at: SystemTime) -> Seen {
        let running = self.running();
        self.write(at, running.clone()).await;
        self.seen(at, &running)
    }

    /// Writes the rows of `snapshots`, and what the actors asked since the last write.
    pub(super) async fn write(&self, at: SystemTime, snapshots: Snapshots) {
        let _writes = self.board.writes.lock().await;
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
        let wanted = self.board.wanted().clone();
        let revisit = self.board.revisit_of().clone();
        let history = self.board.history_of().clone();
        let found = self.board.found_of().clone();
        let given = self.board.given_of().clone();
        let mut invalid = self.board.invalid_on(at);
        let mut spots = self.board.spots_on(at);
        let judged = self.board.judgements().clone();
        let ticks: Vec<Tick> = snapshots
            .iter()
            .filter_map(|(relay, s)| {
                let key = i32::try_from(relay.0).ok()?;
                let ours = Ours {
                    cold: cold_of(relay),
                    pinned: cold.live.pinned.get(relay).copied(),
                    invalid: invalid.remove(relay),
                    spots: spots.remove(relay),
                    judged: judged.get(relay).copied(),
                    wanted: wanted.of(relay),
                    revisit: revisit.get(relay).copied(),
                    history: history.get(relay).copied(),
                    found: found.get(relay).map(|open| serde_json::json!(open)),
                    given: given.get(relay).copied(),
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
        } else {
            // What the runner found while this write ran stays for the next tick.
            self.board.judgements().retain(|relay, after| {
                !snapshots.contains_key(relay) || judged.get(relay) != Some(after)
            });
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
            (*relay, s.socket, why, s.credit_bytes, s.host_wait)
        };
        let refused = |relay: &RelayId| (*relay, Socket::Refused, None, 0, false);
        let relays = snapshots.iter().map(of).chain(out.iter().map(refused));
        for (relay, socket, why, credit_bytes, host_wait) in relays {
            let run = i32::try_from(relay.0)
                .ok()
                .and_then(|k| since.get(&k).copied());
            seen.states.count(socket, why, run, at_ms);
            if credit_bytes > 0 {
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
                if self.table.held_by_key(&url, REQUESTS_MAX) {
                    seen.at_key.insert(relay);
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
    /// pause back (`write_pauses`) and double its wait (docs/spec/collect.md#backoff, rule 7). A pause that took its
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

    #[cfg(test)]
    pub(super) fn done(&self) -> watch::Receiver<Option<SystemTime>> {
        self.done.clone()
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

/// The values of a row that collect knows beside the actor: the cold bytes and the `pinned` time of the writer
/// (`None`: no cold row, NULL), the reject counts and the spot checks of the day (`None`: none, NULL), the class and
/// the depth limit after failed sessions (`None`: no change, the row keeps its values), the ids that
/// wait for a body, why it has no live place (`None`: it has one, NULL), whether history goes on (`None`: no plan has
/// said it, the row keeps its value), the copies so far of its open sessions (`None`: none is open, NULL), the second of an
/// event that it gave (`None`: none since the start, the row keeps its value) and the seen-on-no-other share (`None`: no
/// running actor, or under the floor of the sample, NULL).
struct Ours {
    cold: u64,
    pinned: Option<i64>,
    invalid: Option<serde_json::Value>,
    spots: Option<serde_json::Value>,
    judged: Option<After>,
    wanted: u64,
    revisit: Option<relays::Reason>,
    history: Option<HistoryState>,
    found: Option<serde_json::Value>,
    given: Option<u64>,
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
        t.live_filter = Some(probe::filter_column(f));
    }
    if s.auth_required.is_some() {
        t.auth_required = s.auth_required;
    }
    t.bucket = Some(real(s.bucket));
    t.read_pause_ms = Some(i64::try_from(s.read_pause.as_millis()).unwrap_or(i64::MAX));
    t.credit_bytes = Some(int(s.credit_bytes));
    t.served_today = Some(int(s.served_today));
    t.silence_closes = Some(i32::try_from(s.silence_closes).unwrap_or(i32::MAX));
    t.page = s.page.map(|n| i32::try_from(n).unwrap_or(i32::MAX));
    t.leaves_out_at = s.leaves_out_ms.and_then(time);
    t.cold_bytes = Some(int(ours.cold));
    t.pinned = ours.pinned;
    t.invalid = ours.invalid;
    t.spot_checks_day = ours.spots;
    if let Some(after) = ours.judged {
        t.class = Some(match after.class {
            Class::Nip77 => relay_status::Class::Nip77,
            Class::Paged => relay_status::Class::Paged,
            Class::Live => relay_status::Class::Live,
        });
        t.depth_limit = after.depth_limit.map(int);
    }
    // Empty for a relay that no NIP-77 session and no refetch asked.
    if ours.wanted > 0 || t.wanted.is_some() || t.class == Some(relay_status::Class::Nip77) {
        t.wanted = Some(i32::try_from(ours.wanted).unwrap_or(i32::MAX));
    }
    if ours.history.is_some() {
        t.history = ours.history;
    }
    t.seen_on_no_other = ours.no_other.map(real);
    t.no_live = no_live(s, ours.revisit);
    t.open_found = ours.found;
    // The row keeps it over a restart.
    t.given_at = ours.given.map(int).or(t.given_at);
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
        relays::Reason::Refuses(net_status::NoLive::BroadFiltersRefused) => {
            NoLive::BroadFiltersRefused
        }
    })
}

/// The name of a check reason, as the `checks` rows store it (docs/spec/census.md#check-result).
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
pub(super) mod tests {
    #![allow(clippy::unwrap_used)]

    use bigbrotr_core::asks::Asked;
    use bigbrotr_core::refusal::{RateWord, Refusal};
    use bigbrotr_core::{EventId, Method};
    use bigbrotr_net::addr::TokioClock;
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_store::testkit::TempDb;

    use super::*;
    use crate::collect::flow::New;

    /// The rows of one collect from its start, with the sample of the role and no live socket.
    pub(crate) struct Collecting(Rows);

    impl Collecting {
        pub(crate) async fn start(db: &TempDb) -> Collecting {
            let rows = Rows::start(
                Coordination::connect(&db.postgres_url()).await.unwrap(),
                (
                    Table::new(Arc::new(TokioClock::default()), &NetMetrics::default()),
                    Asks::default(),
                ),
                Board::default(),
                Actors::default(),
                Shares::default(),
                Lanes::each(|_| watch::channel(ColdBytes::default()).1),
            )
            .await;
            Collecting(rows)
        }

        /// Live makes `bodies` bodies new at `at`, each first on the first of `relays`, then on the others.
        pub(crate) fn live(&self, relays: &[i32], bodies: u64, at: SystemTime) {
            let created_s = u64::try_from(unix_ms(at) / 1_000).unwrap();
            for n in 0..bodies {
                let mut id = [0; 32];
                id[..8].copy_from_slice(&n.to_le_bytes());
                for (i, relay) in relays.iter().enumerate() {
                    let first = New {
                        created_at: created_s,
                        unsure: false,
                    };
                    let (relay, new) = (id_of(*relay), (i == 0).then_some(first));
                    let shares = &self.0.shares;
                    shares.copy(relay, &EventId(id), Method::Live, new, unix_ms(at));
                }
            }
        }

        /// The runner stopped the actor of `relay`: it left the registry.
        pub(crate) fn stopped(&self, relay: i32) {
            self.0.board.ended(id_of(relay), backoff());
        }

        /// The rows as the tick at `at` writes them, with a running actor for each of `relays`; what the part of
        /// collect says of the sample then.
        pub(crate) async fn tick(&self, relays: &[i32], at: SystemTime) -> NoOther {
            let running = relays.iter().map(|&r| (id_of(r), backoff())).collect();
            self.0.write(at, running).await;
            self.0.shares.sample(unix_ms(at))
        }
    }

    fn id_of(relay: i32) -> RelayId {
        RelayId(u32::try_from(relay).unwrap())
    }

    fn backoff() -> Status {
        snapshot(Socket::Backoff, Outcome::Failed(CheckReason::Timeout))
    }

    /// A snapshot of an actor whose socket is in `socket` and whose last attempt gave `outcome`.
    fn snapshot(socket: Socket, outcome: Outcome) -> Status {
        Status {
            socket,
            outcome: Some(outcome),
            outcome_at_ms: Some(1_700_000_000_000),
            failed_run: 70_000,
            attempts: 0,
            next_attempt_ms: None,
            last_error: None,
            live_rate: 0.0,
            live_event_at_ms: None,
            live_since_ms: None,
            live_filter: None,
            live_list: None,
            bucket: 0.0,
            credit_bytes: 0,
            broad_filters_refused: None,
            auth_required: None,
            no_live: None,
            page: None,
            leaves_out_ms: None,
            limit_zero_ignored: false,
            day: 0,
            served_today: 0,
            silence_closes: 0,
            read_pause: Duration::ZERO,
            host_wait: false,
        }
    }

    // Property: the 24 h pause that the census wrote for the 403 rule of a host holds in collect from the next tick, and
    // once the census took it out of the rows at an answer that is no 403, the next tick frees the host and leaves the
    // rows with no pause; the next refusal of the host pauses it 60 s, not 6 h. When a refusal ended the rule, its
    // shorter pause is the one that holds. A pause of 12 h or 24 h that the relay asked for is not of the rule: once it
    // is over, a pause of 60 s of the census holds the host, and the run of collect keeps its wait. Source of truth:
    // docs/spec/collect.md#backoff, rule 7 ("ends the rule, and with it the run of refusals of the host in both roles,
    // with no quiet time (the one exception)") and the refusal wait ("can raise its wait and never lowers it"); the rows
    // read with SQL.
    #[tokio::test]
    async fn end_of_the_403_rule() {
        let db = TempDb::new().await;
        let url = canonical("wss://shut.example.com").unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        let host: i32 = db
            .postgres()
            .query_one("SELECT host FROM relay", &[])
            .await
            .unwrap()
            .get(0);
        let host = u32::try_from(host).unwrap();
        let census = Coordination::connect(&db.postgres_url()).await.unwrap();
        let lock = db.store().census_lock().await.unwrap();
        let table = Table::new(Arc::new(TokioClock::default()), &NetMetrics::default());
        let board = Board::default();
        board.add(relay, url.clone(), 1);
        let rows = Rows::start(
            Coordination::connect(&db.postgres_url()).await.unwrap(),
            (table.clone(), Asks::default()),
            board,
            Actors::default(),
            Shares::default(),
            Lanes::each(|_| watch::channel(ColdBytes::default()).1),
        )
        .await;
        let shut = snapshot(Socket::Refused, Outcome::Refused(Refusal::Http(403)));
        let tick = async || {
            let now = SystemTime::now();
            rows.write(now, vec![(relay, shut.clone())]).await;
            now
        };
        let stored = async || -> Option<i32> {
            let sql = "SELECT refused_wait FROM relay_status WHERE refused_until IS NOT NULL";
            let row = db.postgres().query_opt(sql, &[]).await.unwrap();
            row.map(|r| r.get(0))
        };
        let wait = || table.paused(&url).map(|p| p.wait_s);
        let day = Duration::from_secs(86_400);

        for shorter in [None, Some(60)] {
            let now = tick().await;
            assert_eq!(wait(), None);
            lock.pause_403(host, now).await.unwrap();
            tick().await;
            tick().await;
            assert_eq!((wait(), stored().await), (Some(86_400), Some(86_400)));
            match shorter {
                None => lock.end_403(host, now).await.map(drop).unwrap(),
                Some(s) => {
                    let over = now + day;
                    let until = over + Duration::from_secs(60);
                    census.pause_host(relay, over, until, s).await.unwrap();
                }
            }
            tick().await;
            assert_eq!(wait(), shorter.map(i32::unsigned_abs));
            assert_eq!(stored().await, shorter);
            if shorter.is_none() {
                let next = table.refused(&url, Refusal::Http(429), None, 0);
                assert_eq!(next.wait_s, 60);
                table.end_refusals(&url);
            }
        }

        for own in [43_200, 86_400] {
            table.end_refusals(&url);
            let clear = "UPDATE relay_status SET refused_until = NULL, refused_wait = NULL";
            db.postgres().batch_execute(clear).await.unwrap();
            let over = SystemTime::now() - Duration::from_secs(1);
            let began = over - Duration::from_secs(own);
            let wait_s = u32::try_from(own).unwrap();
            table.pause(
                &url,
                Pause {
                    until_ms: unix_ms(over),
                    wait_s,
                },
            );
            let written = i32::try_from(own).unwrap();
            census
                .pause_host(relay, began, over, written)
                .await
                .unwrap();
            let now = tick().await;
            assert_eq!((wait(), stored().await), (None, Some(written)));
            let until = now + Duration::from_secs(60);
            census.pause_host(relay, now, until, 60).await.unwrap();
            tick().await;
            assert_eq!((wait(), stored().await), (Some(wait_s), Some(60)));
        }
    }

    // Property: the second of an event that a relay gave stays in its row after a start of collect, until the stage has another
    // one. Source of truth: docs/spec/collect.md#probe-ids; the row read with SQL.
    #[tokio::test]
    async fn the_row_keeps_when_a_relay_gave_an_event() {
        let db = TempDb::new().await;
        let url = canonical("wss://gives.example.com").unwrap();
        let relay = db.store().relay_id(&url, "operator").await.unwrap();
        let key = i32::try_from(relay.0).unwrap();
        for (gave, want) in [
            (None, None),
            (Some(7), Some(7)),
            (None, Some(7)),
            (Some(5), Some(5)),
        ] {
            let collecting = Collecting::start(&db).await;
            if let Some(at) = gave {
                collecting.0.board.gave(relay, at);
            }
            collecting.tick(&[key], SystemTime::now()).await;
            let sql = "SELECT given_at FROM relay_status WHERE relay = $1";
            let row = db.postgres().query_one(sql, &[&key]).await.unwrap();
            assert_eq!(row.get::<_, Option<i64>>(0), want, "{gave:?}");
        }
    }

    // Property: the outcome of a snapshot goes into the row as its words: a failure by the name of its check reason, a
    // refusal by its answer, as `refusals_day` keys it; the columns of other writers keep the row's values. Source of
    // truth: docs/spec/data.md#postgresql (`outcome_reason`: the check reason of census.md#check-result or the
    // refused answer; `refusals_day` keys 429, 403, 503, rate-limited, notice_slow) and the reason list of
    // docs/spec/census.md#check-result, by hand.
    #[test]
    fn outcome_words_and_kept_columns() {
        let cases = [
            (Outcome::Answered, "answered", None),
            (Outcome::Failed(CheckReason::Tls), "failed", Some("tls")),
            (
                Outcome::Failed(CheckReason::BlockedAddress),
                "failed",
                Some("blocked-address"),
            ),
            (Outcome::Refused(Refusal::Http(429)), "refused", Some("429")),
            (Outcome::Refused(Refusal::Http(403)), "refused", Some("403")),
            (Outcome::Refused(Refusal::Http(503)), "refused", Some("503")),
            (
                Outcome::Refused(Refusal::ClosedRateLimited),
                "refused",
                Some("rate-limited"),
            ),
            (
                Outcome::Refused(Refusal::Notice(RateWord::Slow)),
                "refused",
                Some("notice_slow"),
            ),
        ];
        let mut base = Tick::new(7);
        base.class = Some(relay_status::Class::Nip77);
        base.depth_limit = Some(1_700_000_000);
        base.wanted = Some(12);
        for (outcome, word, reason) in cases {
            let s = snapshot(Socket::Connected, outcome);
            let ours = Ours {
                cold: 5,
                pinned: None,
                invalid: None,
                spots: None,
                judged: None,
                wanted: 0,
                revisit: None,
                history: None,
                found: None,
                given: None,
                no_other: None,
            };
            let t = tick(7, Some(&base), &s, ours);
            assert_eq!(t.outcome.map(relay_status::Outcome::as_str), Some(word));
            assert_eq!(t.outcome_reason.as_deref(), reason);
            assert_eq!(t.failed_run, i16::MAX, "a count past the column saturates");
            assert_eq!(
                (
                    t.class,
                    t.depth_limit,
                    t.wanted,
                    t.cold_bytes,
                    t.seen_on_no_other
                ),
                (
                    Some(relay_status::Class::Nip77),
                    Some(1_700_000_000),
                    Some(0),
                    Some(5),
                    None
                )
            );
        }
    }

    // Property: the counts of the actors are in the row once, whatever the tick does: a tick whose write PostgreSQL
    // refuses gives them back, one that cannot read the rows leaves them, and the next one that writes adds them with
    // the later ones; the counts of a relay with no snapshot wait for the tick that has one. Source of truth:
    // docs/spec/data.md#postgresql (the day counters), and the counts made here, summed by hand. Restricted: a trigger
    // that refuses the write; a PostgreSQL that takes no connection.
    #[tokio::test]
    async fn counts_wait_for_a_tick_that_writes() {
        let db = TempDb::new().await;
        let mut ids = Vec::new();
        for url in ["wss://a.example.net", "wss://b.example.net"] {
            let url = canonical(url).unwrap();
            ids.push(db.store().relay_id(&url, "operator").await.unwrap());
        }
        let collect = Collecting::start(&db).await;
        let asked = |requests: u32, refused: u32| Asked {
            day: 20_000,
            requests,
            refusals: BTreeMap::from([("429", refused)]),
        };
        let add = |requests, refused| {
            let counts = ids.iter().map(|id| (*id, asked(requests, refused)));
            collect.0.asks.give_back(counts.collect());
        };
        let rows = async || -> Vec<(i32, i32, Option<serde_json::Value>)> {
            relay_status::list(db.postgres())
                .await
                .unwrap()
                .into_iter()
                .map(|l| (l.row.tick.relay, l.row.requests_day, l.row.refusals_day))
                .collect()
        };
        let s = |n: i64| at(day_ms(20_000, n * 10_000));
        let relay = |i: usize| i32::try_from(ids[i].0).unwrap();

        add(2, 1);
        let refuse = "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
                        $$ BEGIN RAISE EXCEPTION 'refused'; END $$; \
                      CREATE TRIGGER refused BEFORE INSERT ON relay_status EXECUTE FUNCTION refuse()";
        db.postgres().batch_execute(refuse).await.unwrap();
        collect.tick(&[relay(0)], s(0)).await;
        let accept = "DROP TRIGGER refused ON relay_status";
        db.postgres().batch_execute(accept).await.unwrap();
        assert_eq!(rows().await, []);

        add(1, 0);
        db.allow_connections(false).await;
        db.postgres()
            .execute(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
                 WHERE datname = current_database() AND pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap();
        collect.tick(&[relay(0)], s(1)).await;
        assert_eq!(rows().await, []);

        db.allow_connections(true).await;
        add(2, 1);
        collect.tick(&[relay(0)], s(2)).await;
        let of = |i: usize| (relay(i), 5, Some(serde_json::json!({"429": 2})));
        assert_eq!(rows().await, [of(0)]);
        collect.tick(&[relay(0), relay(1)], s(3)).await;
        assert_eq!(rows().await, [of(0), of(1)]);
    }

    // Property: only a running actor has a share. The tick after the actor of a relay stopped writes its last snapshot
    // with no share. A relay that left while collect was down gives the next collect no snapshot: its first tick takes
    // the share of the earlier process away and keeps every other column and the time of the row. The share of 0 of a
    // relay that runs stays. Source of truth: docs/spec/flow.md#seen-on-no-other, the rows planted here.
    #[tokio::test]
    async fn only_a_running_actor_has_a_share() {
        let db = TempDb::new().await;
        let mut ids = Vec::new();
        for url in ["wss://a.example.net", "wss://b.example.net"] {
            let url = canonical(url).unwrap();
            let id = db.store().relay_id(&url, "operator").await.unwrap();
            ids.push(i32::try_from(id.0).unwrap());
        }
        let (left, runs) = (ids[0], ids[1]);
        let rows = async || relay_status::list(db.postgres()).await.unwrap();
        let shares = |rows: &[Listed]| -> Vec<Option<f32>> {
            rows.iter().map(|l| l.row.tick.seen_on_no_other).collect()
        };
        let s = |n: i64| at(day_ms(20_000, n * 10_000));

        let collect = Collecting::start(&db).await;
        collect.live(&[left], 100_000, s(0));
        collect.tick(&[left, runs], s(1)).await;
        let of_before = rows().await;
        assert_eq!(shares(&of_before), [Some(1.0), Some(0.0)]);

        collect.stopped(left);
        collect.tick(&[runs], s(2)).await;
        let ended = rows().await;
        assert_eq!(shares(&ended), [None, Some(0.0)]);
        assert_eq!(ended[0].row.tick.outcome_reason.as_deref(), Some("timeout"));

        // The row as the earlier process left it, with a probe field and the ids without a body.
        let mut row = of_before[0].row.tick.clone();
        (row.class, row.wanted) = (Some(relay_status::Class::Nip77), Some(12));
        relay_status::upsert_changed(db.postgres(), s(3), std::slice::from_ref(&row))
            .await
            .unwrap();
        let next = Collecting::start(&db).await;
        next.tick(&[runs], s(4)).await;
        row.seen_on_no_other = None;
        let taken = rows().await;
        assert_eq!((&taken[0].row.tick, taken[0].row.at), (&row, s(3)));
        assert_eq!(taken[1].row.at, s(4));
    }

    // Property: the row of a relay says of its history what the last plan said. A collect whose plan has said nothing yet
    // keeps the word of the earlier process. A relay whose actor stopped has none once its last snapshot is written, and
    // one that left while collect was down has none from the first tick of the next collect. Source of truth:
    // docs/spec/data.md#postgresql (`history`: NULL while collect does not read the relay), the words planted here.
    #[tokio::test]
    async fn only_a_running_actor_has_a_history_that_goes_on() {
        let db = TempDb::new().await;
        let mut ids = Vec::new();
        for url in ["wss://a.example.net", "wss://b.example.net"] {
            let url = canonical(url).unwrap();
            let id = db.store().relay_id(&url, "operator").await.unwrap();
            ids.push(i32::try_from(id.0).unwrap());
        }
        let (left, runs) = (ids[0], ids[1]);
        let said = async || -> Vec<Option<HistoryState>> {
            let rows = relay_status::list(db.postgres()).await.unwrap();
            rows.iter().map(|l| l.row.tick.history).collect()
        };
        let plan = |collect: &Collecting, states: &[(i32, HistoryState)]| {
            let states = states.iter().map(|(relay, state)| (id_of(*relay), *state));
            collect.0.board.history(states.collect());
        };
        let s = |n: i64| at(day_ms(20_000, n * 10_000));
        let (asking, done) = (HistoryState::Asking, HistoryState::Done);

        let collect = Collecting::start(&db).await;
        collect.tick(&[left, runs], s(1)).await;
        assert_eq!(said().await, [None, None]);
        plan(&collect, &[(left, asking), (runs, asking)]);
        collect.tick(&[left, runs], s(2)).await;
        assert_eq!(said().await, [Some(asking), Some(asking)]);
        plan(&collect, &[(left, asking), (runs, done)]);
        collect.tick(&[left, runs], s(3)).await;
        assert_eq!(said().await, [Some(asking), Some(done)]);

        let next = Collecting::start(&db).await;
        next.tick(&[left, runs], s(4)).await;
        assert_eq!(said().await, [Some(asking), Some(done)]);
        next.stopped(left);
        plan(&next, &[(runs, done)]);
        next.tick(&[runs], s(5)).await;
        next.tick(&[runs], s(6)).await;
        assert_eq!(said().await, [None, Some(done)]);

        let last = Collecting::start(&db).await;
        last.tick(&[left], s(7)).await;
        assert_eq!(said().await, [None, None]);
    }

    // Property: the reject counts of a day do not count in a later one, also when a collect of the later day took the
    // share out of the row: the relay had 8 false signatures on day d and left while collect was down; a collect of day
    // d + 1 starts without it, and a later one of that day has its actor again. Source of truth:
    // docs/spec/data.md#postgresql (`invalid`: counts by reject reason today), the counts planted here.
    #[tokio::test]
    async fn a_cleared_share_keeps_the_day_of_its_row() {
        let db = TempDb::new().await;
        let url = canonical("wss://a.example.net").unwrap();
        let id = db.store().relay_id(&url, "operator").await.unwrap();
        let relay = i32::try_from(id.0).unwrap();
        let invalid = async || {
            let rows = relay_status::list(db.postgres()).await.unwrap();
            let t = &rows[0].row.tick;
            (t.invalid.clone(), t.seen_on_no_other)
        };
        let (d, bad) = (20_000, serde_json::json!({"bad_sig": 8}));

        let collect = Collecting::start(&db).await;
        collect.live(&[relay], 100_000, at(day_ms(d, 0)));
        collect
            .0
            .board
            .rejected(id, day_ms(d, 1), &counts(&[("bad_sig", 8)]));
        collect.tick(&[relay], at(day_ms(d, 10_000))).await;
        assert_eq!(invalid().await, (Some(bad.clone()), Some(1.0)));

        let next = Collecting::start(&db).await;
        next.tick(&[], at(day_ms(d + 1, 10_000))).await;
        assert_eq!(invalid().await, (Some(bad), None));
        let last = Collecting::start(&db).await;
        last.tick(&[relay], at(day_ms(d + 1, 20_000))).await;
        assert_eq!(invalid().await, (None, None));
    }

    /// `n` whole days and `ms` more after 1970-01-01, UTC.
    fn day_ms(n: i64, ms: i64) -> i64 {
        n * DAY_MS + ms
    }

    fn at(ms: i64) -> SystemTime {
        time(ms).unwrap()
    }

    fn counts(pairs: &[(&str, u32)]) -> BTreeMap<String, u32> {
        pairs.iter().map(|(k, n)| ((*k).to_owned(), *n)).collect()
    }

    // Property: `invalid` counts the reject reasons of the session ends of one UTC day, by the day of each end:
    // `skipped` and `out_of_filter` are not counted, `too_large` keeps its kind as the session rows key it; a later
    // day starts again from its own counts and an end of an earlier day that comes late counts nowhere; a relay with
    // no reject has no value. Source of truth: docs/spec/data.md#postgresql (`invalid`: counts by reject reason
    // today), docs/spec/collect.md#verification (the reject reasons; `skipped` and `out_of_filter` are not errors;
    // `too_large:<kind>`), the sums by hand. Race: the late end of the day before, after the first end of a day.
    #[test]
    fn invalid_counts_reject_reasons_of_the_day() {
        let board = Board::default();
        let (a, b) = (RelayId(1), RelayId(2));
        let d = 20_000;
        board.rejected(
            a,
            day_ms(d, 1_000),
            &counts(&[
                ("bad_sig", 2),
                ("skipped", 5),
                ("out_of_filter", 3),
                ("too_large:30023", 1),
                ("bad_json", 0),
            ]),
        );
        board.rejected(
            a,
            day_ms(d, DAY_MS - 1),
            &counts(&[("bad_sig", 1), ("bad_id", 4)]),
        );
        board.rejected(
            b,
            day_ms(d, 5),
            &counts(&[("skipped", 9), ("out_of_filter", 1)]),
        );
        let want = serde_json::json!({"bad_sig": 3, "bad_id": 4, "too_large:30023": 1});
        let of_day = board.invalid_on(at(day_ms(d, 0)));
        assert_eq!(of_day, HashMap::from([(a, want.clone())]));
        assert_eq!(board.invalid_on(at(day_ms(d, DAY_MS - 1))), of_day);

        // The next day: nothing yet, then its own counts; the late end of the day before counts nowhere.
        assert!(board.invalid_on(at(day_ms(d + 1, 0))).is_empty());
        board.rejected(a, day_ms(d + 1, 10), &counts(&[("missing_field", 1)]));
        board.rejected(a, day_ms(d, 20), &counts(&[("bad_sig", 7)]));
        assert_eq!(
            board.invalid_on(at(day_ms(d + 1, 30))),
            HashMap::from([(a, serde_json::json!({"missing_field": 1}))])
        );
        assert!(board.invalid_on(at(day_ms(d, 30))).is_empty());
    }

    fn listed(relay: i32, at_ms: i64, invalid: Option<serde_json::Value>) -> Listed {
        let mut tick = Tick::new(relay);
        tick.invalid = invalid;
        Listed {
            host_conns_full: None,
            host_pace: None,
            url: format!("wss://r{relay}.example"),
            row: relay_status::RelayStatus {
                at: at(at_ms),
                tick,
                refused_until: None,
                refused_wait: None,
                refused_daily: false,
                refused_since: None,
                conns_full: None,
                day: None,
                conns_day: 0,
                requests_day: 0,
                refusals_day: None,
            },
        }
    }

    // Property: the first read of the rows takes the counts of its UTC day that an earlier process wrote, once: a row
    // written on an earlier day gives nothing, a count of this process that came before the read is added to the
    // row's, and a later read (after a write that failed) adds nothing again. Source of truth:
    // docs/spec/data.md#postgresql (`invalid`: counts by reject reason today; `at`: the time of the last tick that
    // wrote the row), the sums by hand. Race: a session end before the first read that succeeds. Hostile: a count that
    // is no integer is not taken.
    #[test]
    fn restart_takes_the_counts_of_the_day_once() {
        let board = Board::default();
        let d = 20_000;
        let (a, b, c) = (RelayId(1), RelayId(2), RelayId(3));
        board.rejected(c, day_ms(d, 50), &counts(&[("bad_sig", 1)]));
        let rows = [
            listed(
                1,
                day_ms(d, 10),
                Some(serde_json::json!({"bad_sig": 2, "bad_id": "x"})),
            ),
            listed(
                2,
                day_ms(d - 1, DAY_MS - 1),
                Some(serde_json::json!({"bad_sig": 8})),
            ),
            listed(3, day_ms(d, 20), Some(serde_json::json!({"bad_sig": 4}))),
            listed(4, day_ms(d, 20), None),
        ];
        board.seed(&rows, at(day_ms(d, 100)));
        let want = HashMap::from([
            (a, serde_json::json!({"bad_sig": 2})),
            (c, serde_json::json!({"bad_sig": 5})),
        ]);
        assert_eq!(board.invalid_on(at(day_ms(d, 200))), want);
        assert!(!board.invalid_on(at(day_ms(d, 200))).contains_key(&b));
        board.seed(&rows, at(day_ms(d, 300)));
        assert_eq!(board.invalid_on(at(day_ms(d, 300))), want);
    }

    // Property: each spot check counts once, by its claim and its result, in the row of its relay for the UTC day of
    // its end and in the metric for all relays and days; a check of the day before that ends late counts in no row; a
    // new process goes on from the counts that the row of the same day has, once, and never from those of an earlier
    // day; a relay with no check today has no value; the check of a deleted target counts in the metric alone. Source of
    // truth: docs/spec/collect.md#spot-checks ("Each result
    // counts"), docs/spec/data.md#postgresql (`spot_checks_day`), the sums by hand. Race: a check that ends before the
    // first read of the rows, and one of the day before that ends after midnight. Hostile: a row whose object has a
    // level that is no object and a count that is no integer.
    #[test]
    fn spot_checks_of_the_day() {
        let total = Family::<SpotLabel, Counter>::default();
        let board = Board::counting(total.clone());
        let (a, b, c) = (RelayId(1), RelayId(2), RelayId(3));
        let d = 20_000;
        board.spot(a, day_ms(d, 50), SpotKind::Need, SpotResult::Passed);
        let row = |relay, at_ms, spots| {
            let mut l = listed(relay, at_ms, None);
            l.row.tick.spot_checks_day = Some(spots);
            l
        };
        let rows = [
            row(
                1,
                day_ms(d, 10),
                serde_json::json!({"need": {"passed": 10, "failed": "x"}, "have": 3, "walk": {"passed": 2}}),
            ),
            row(
                2,
                day_ms(d - 1, DAY_MS - 1),
                serde_json::json!({"need": {"passed": 8}}),
            ),
        ];
        board.seed(&rows, at(day_ms(d, 100)));
        board.seed(&rows, at(day_ms(d, 200)));
        board.spot(a, day_ms(d, 300), SpotKind::Elsewhere, SpotResult::Failed);
        board.spot(
            b,
            day_ms(d, 300),
            SpotKind::DeletedTarget,
            SpotResult::Failed,
        );
        board.spot(
            c,
            day_ms(d, DAY_MS - 1),
            SpotKind::Probe,
            SpotResult::NotCheckable,
        );
        let want = HashMap::from([
            (
                a,
                serde_json::json!({"need": {"passed": 11}, "walk": {"passed": 2}, "elsewhere": {"failed": 1}}),
            ),
            (c, serde_json::json!({"probe": {"not_checkable": 1}})),
        ]);
        assert_eq!(board.spots_on(at(day_ms(d, 400))), want);
        assert!(!want.contains_key(&b), "a count of the day before");

        board.spot(a, day_ms(d + 1, 5), SpotKind::Need, SpotResult::Failed);
        board.spot(a, day_ms(d, DAY_MS - 1), SpotKind::Need, SpotResult::Passed);
        assert_eq!(
            board.spots_on(at(day_ms(d + 1, 10))),
            HashMap::from([(a, serde_json::json!({"need": {"failed": 1}}))])
        );
        let of = |kind, result| total.get_or_create(&SpotLabel { kind, result }).get();
        assert_eq!(
            of(SpotKind::Need, SpotResult::Passed),
            2,
            "this process alone"
        );
        assert_eq!(of(SpotKind::Need, SpotResult::Failed), 1);
        assert_eq!(of(SpotKind::Elsewhere, SpotResult::Failed), 1);
        assert_eq!(of(SpotKind::Probe, SpotResult::NotCheckable), 1);
        assert_eq!(of(SpotKind::DeletedTarget, SpotResult::Failed), 1);
    }

    // Property: the row of a relay with no live connection by rule says why: with no live place, live budget, address
    // cap or traffic limit, as the runner placed it, and in `probe` what its actor says. That of a relay in any other
    // socket state says nothing, also when an older placement names it. Source of truth: docs/spec/collect.md#no-live,
    // and the column in docs/spec/data.md#postgresql.
    #[test]
    fn no_live_says_its_reason() {
        let of = |socket, reason: Option<relays::Reason>, refuses: Option<net_status::NoLive>| {
            let ours = Ours {
                cold: 0,
                pinned: None,
                invalid: None,
                spots: None,
                judged: None,
                wanted: 0,
                revisit: reason,
                history: None,
                found: None,
                given: None,
                no_other: None,
            };
            let status = Status {
                no_live: refuses,
                ..snapshot(socket, Outcome::Answered)
            };
            tick(7, None, &status, ours).no_live
        };
        let (budget, cap) = (relays::Reason::LiveBudget, relays::Reason::AddressCap);
        let (auth, blocked) = (
            net_status::NoLive::AuthRequired,
            net_status::NoLive::Blocked,
        );
        let broad = net_status::NoLive::BroadFiltersRefused;
        let words = [
            (
                Socket::Revisit,
                Some(budget),
                None,
                Some(NoLive::LiveBudget),
            ),
            (Socket::Revisit, Some(cap), None, Some(NoLive::AddressCap)),
            (
                Socket::Revisit,
                Some(relays::Reason::TrafficLimit),
                None,
                Some(NoLive::TrafficLimit),
            ),
            (Socket::Revisit, None, None, None),
            (Socket::Connected, Some(cap), None, None),
            (Socket::Probe, None, Some(auth), Some(NoLive::AuthRequired)),
            (Socket::Probe, None, Some(blocked), Some(NoLive::Blocked)),
            (
                Socket::Probe,
                Some(cap),
                Some(broad),
                Some(NoLive::BroadFiltersRefused),
            ),
            (Socket::Probe, Some(cap), None, None),
            (Socket::Backoff, None, Some(broad), None),
        ];
        for (socket, reason, refuses, want) in words {
            let found = of(socket, reason, refuses);
            assert_eq!(found, want, "{socket:?} {reason:?} {refuses:?}");
        }
    }

    // Property: what the failed sessions of a relay changed goes into its row as the class and the depth limit, and a
    // change that lifts a depth limit clears it. Source of truth: docs/spec/data.md#postgresql (`class`,
    // `depth_limit`), docs/spec/collect.md#spot-checks ("What a failed check does").
    #[test]
    fn judged_class_and_depth_limit() {
        let mut base = Tick::new(7);
        base.class = Some(relay_status::Class::Nip77);
        base.depth_limit = Some(1_700_000_000);
        let no_attempt = Status {
            outcome: None,
            ..snapshot(Socket::Connected, Outcome::Answered)
        };
        for (class, depth_limit, want) in [
            (Class::Paged, None, relay_status::Class::Paged),
            (Class::Live, Some(5), relay_status::Class::Live),
            (Class::Nip77, Some(6), relay_status::Class::Nip77),
        ] {
            let ours = Ours {
                cold: 0,
                pinned: None,
                invalid: None,
                spots: Some(serde_json::json!({"walk": {"failed": 1}})),
                judged: Some(After { class, depth_limit }),
                wanted: 0,
                revisit: None,
                history: None,
                found: None,
                given: None,
                no_other: None,
            };
            let t = tick(7, Some(&base), &no_attempt, ours);
            assert_eq!((t.class, t.depth_limit), (Some(want), depth_limit.map(int)));
            assert_eq!(
                t.spot_checks_day,
                Some(serde_json::json!({"walk": {"failed": 1}}))
            );
        }
    }
}
