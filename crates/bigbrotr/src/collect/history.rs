//! The history runner of collect (docs/spec/collect.md#scheduler, #sessions, #nip77, #relays, #class, #backoff): one
//! task that runs the pure functions of `scheduler` on what the store and the actors say, and applies their result.
//!
//! Every `READ_EVERY` (`Setup::every`), and at once when history may start more than before (`flow::Steer::credit`), it
//! reads the registry, the probe fields and the coverage, stops the actor of each relay that is no longer `active`
//! (`registry::stops`), starts one for each listed relay that is `active` again, probes each relay with no class, and
//! runs `plan::next`. A window that the plan opens is loaded into the dedupe map with one scan, which gives the local
//! set of each NIP-77 session in it; each `Assign::History` becomes `Handle::history`.
//!
//! A window opens only when its ids fit the memory that the map has left (docs/spec/collect.md#dedupe-map, "The memory
//! left"), and a session starts only when its lists fit theirs. `memory::Account` counts both, also what history brings
//! into a window later; while it holds (`memory::Guard`), a step closes each idle window. The plan knows no density
//! before a range is read, so it opens the whole free range, `Runner::measure` counts it and the part that
//! `plan::fit_around` gives opens; the plan runs again after each window that opens, as its sessions depend on the cut.
//!
//! The spot checks of the walks (docs/spec/collect.md#spot-checks) are answered by `Checker`, on a task of its own: a
//! walk that waits for its ids holds what is left of a page reservation, and a step of the plan can load a window for
//! minutes (docs/spec/flow.md#idle-pools).
//!
//! The admission stage gives the runner the reports of its sessions (`admit::Toward`). A NEG session that
//! reconciled `ok` waits on its wanted ids: `fetch::Fetch` says which relay is asked for each, and `Handle::fetch`
//! asks it; its `unserved::Tally`, which the hub holds, gives its final row. The runner gives the hub the third failure
//! of each id, the stage each wanted id and each sighting. A session that a request that did not go out ends writes
//! `t_from = t_to`, `refused`, `no_credit` or `interrupted` by `Fetched.refused` and `Fetched.budget`. The runner writes
//! the final row through the stage, with the cursor move of its written window and the bodies that came: the stage
//! sends after the row the `neg` sighting of each other relay that announced a body, then the delete of the body's
//! `wanted` rows and the cursor move, so they commit in the epoch transaction that holds the row or a later one, never
//! before. The plan reads the cursor that the runner moved in RAM from the moment the row goes out, so no window is
//! asked twice while its epoch waits for its acknowledgement.
//!
//! A NEG session that failed a check has its `wanted` rows deleted before its final row goes, by `Store::unwant` on a
//! task of its own (docs/spec/collect.md#spot-checks, "What a failed check does"). Its relay gets no session
//! meanwhile, so the delete takes no row of a later session, and the stage gives the relay no `neg` sighting for a
//! body of one of those rows (`admit::Hub::void`).
//!
//! With `relays = "discovered"` the plan gets each path relay whose history the reference of its endpoint walks
//! (`plan::walked_by_reference`, docs/spec/collect.md#one-walk) as one that walks none; the read of the registry at the
//! start of the step says which, so a new `endpoint` row or a reference that left `active` counts in that step, and an
//! open session goes on to its end. A list walks every relay: the census tests no endpoint of it again, so a row there
//! is of an earlier run.
//!
//! A relay in its host pause (`net::addr::Table::paused`, docs/spec/collect.md#backoff, rule 1), in the wait of
//! `scheduler::ladder`, or with no class is not in the plan's relays; the ladder gets the end of each history session,
//! and puts a window that failed its check after the others of its relay (`Ladder::turn`).
//!
//! What history still asks a relay (`plan::left`, docs/spec/collect.md#history-asks, #recovery-windows) also reads its
//! history sessions that ended refused or covered a window and the asked windows of its closed live recoveries: from
//! the store at each step, and from each end before its epoch is acknowledged (the runner's own ends;
//! `Toward::Recovered` from the stage), so a refused window or a recovery window is never read late for one step. A
//! recovery window lies above the cursor, which does not hold it, so without the written windows of the runner's own
//! ends the plan would ask it again at each step until the epoch of its session is acknowledged. RAM keeps only the
//! ends that the last store read did not hold: the store read is the record, and a list that kept every window would
//! grow with each recovery and be compared pair by pair at each step.
//!
//! The months of the open windows go to the chain as its hot months of history (`Hot::History`,
//! docs/spec/flow.md#epoch, "Hot and cold months"): a window's month is hot before its first session starts and stays
//! hot until the window closes, so the rows of its sessions never wait in a cold buffer.
//!
//! At each step the stage summary gets the relays of the history classes and those that `plan::left` gives a window,
//! also a relay that this step gives no session (paused, in the wait of the ladder, probed); the months of the open
//! windows; and of the body fetch, the bodies that came and since when the oldest session waits on its wanted ids
//! (docs/spec/flow.md#status).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use bigbrotr_core::permit::Credit;
use bigbrotr_core::session::Status;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{Class, EventId, Kind, Method, RelayId, SessionId, Window, refusal};
use bigbrotr_net::actor::{Handle, Ids, LocalSet, Report, SessionEnd, Stop, Stored};
use bigbrotr_net::addr::Table;
use bigbrotr_net::probe::{End as StepEnd, Probed, Step};
use bigbrotr_store::Store;
use bigbrotr_store::dedupe::{self, WindowId};
use bigbrotr_store::disk::{self, PartitionSize};
use bigbrotr_store::governor::Neg;
use bigbrotr_store::pg::rows::wanted;
use bigbrotr_store::pg::{self, Probe};
use bigbrotr_store::writer::{Change, CursorMove, Hot, Stream, WantedKeys};
use prometheus_client::metrics::counter::Counter;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::MissedTickBehavior;

use super::admit::{Body, Hub, SharedMap, SpotCheck, Toward};
use super::flow::{Actors, read_actors};
use super::memory::{self, Charge, ENTRY};
use super::rows::Board;
use super::scheduler::fetch::{self, Fetch, Request, Wanted};
use super::scheduler::ladder::{self, Ladder};
use super::scheduler::plan::{self, Assign, Inputs};
use super::scheduler::registry;
use super::spot;
use super::stages;
use crate::config::{self, WantedRows};
use crate::date::{now_ms, unix_ms, unix_s};

/// The registry, the probe fields and the coverage are read, and the plan runs, this often
/// (docs/spec/collect.md#relays, start value).
pub(super) const READ_EVERY: Duration = Duration::from_secs(30);
/// The free connections of the body fetch (docs/spec/collect.md#nip77).
const FETCH_SLOTS: usize = 16;
/// The shortest span of one read of a relay's known ids (`relay_set`): one day of the record.
const KNOWN_READ_S: u64 = 86_400;
/// The reads of one `relay_set`, at most: a window longer than this many days is read in this many equal spans.
const KNOWN_READS: u64 = 32;
/// What an id of a loaded window takes in RAM: its entry in the map and its place in the list of the window; and what
/// each sighting of a local set takes (docs/spec/collect.md#dedupe-map).
const LISTED: u64 = 48;
const LOCAL: u64 = 4;
/// The fewest bytes of an id on disk: a SHA-256, which no codec makes shorter.
const ID_ON_DISK: u64 = 32;
/// The rows of one page of the sweep, and its open rows at which it reads no further page: one request of 500 ids for
/// each connection of the fetch (docs/spec/collect.md#sweep).
const SWEEP_PAGE: usize = FETCH_SLOTS * fetch::IDS_PER_REQUEST;
/// The pages that the sweep reads at most at one call, so the runner waits for at most this many reads: a pass goes on
/// past the rows that it leaves, and does not wait 30 s for each page of them.
const SWEEP_READS: usize = 16;
/// After a pass that gave the fetch no id, or of which none went out, the next pass starts this long after its end
/// (docs/spec/collect.md#sweep): the rows that every pass leaves (relays with a running NEG session, no actor or a host
/// pause) and the rows of a relay that takes no request (a failed dial) are not read again at each step.
const SWEEP_REST: Duration = Duration::from_secs(600);
/// NIP-77 sessions in a row that end `interrupted` by the relay: the relay is probed again
/// (docs/spec/collect.md#class).
const NEG_ERRORS: u32 = 3;
/// A relay is probed again this long after its last probe (docs/spec/collect.md#class).
const PROBE_AGAIN: Duration = Duration::from_secs(7 * 86_400);
/// Step 4 of the probe asks the newest known id with `created_at` at most this far before now: step 3 asked nothing
/// newer (docs/spec/collect.md#class).
const PROBE_BEFORE_S: u64 = 3_600;
/// The reads of the newest known id that run at once. The read of a relay with no sighting goes through all of
/// `sightings` below its `until` (`Store::newest_id`), and the first step probes every relay that has no class yet.
const PROBE_READS: usize = 4;

/// What the role starts a new actor with: the relay of a registry row that became `active`, and what collect stored of
/// it.
pub(super) type Spawn = Box<dyn Fn(RelayId, RelayUrl, Stored) -> Handle + Send + Sync>;

/// The clock of the plan, the ladder and the probes, read once at each step: the wall clock in the role. The rows
/// keep the wall clock.
pub(super) type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// What the runner reads beside the store: the relays of `[collect] relays`, the networks, `since` and provenance,
/// and how often it reads and plans, on which clock.
#[derive(Clone)]
pub(super) struct Setup {
    /// `None`: `"discovered"`, every relay of the registry.
    pub(super) listed: Option<BTreeSet<String>>,
    pub(super) networks: Vec<Network>,
    /// `since` as a `created_at`; `None`: `"none"`, history asks nothing.
    pub(super) since: Option<u64>,
    pub(super) provenance: bool,
    /// The kinds of the history sessions when they are listed (`core::policy::Kinds::history`), `None` for every kind: a
    /// NIP-77 session asks only them (docs/spec/config.md#filters), so its local set holds only them, else each local
    /// id of another kind would be a `have` id.
    pub(super) kinds: Option<Arc<[Kind]>>,
    /// `READ_EVERY` in the role.
    pub(super) every: Duration,
    pub(super) clock: Clock,
    pub(super) room: Room,
    pub(super) wanted: WantedRows,
}

/// What collect may hold for its ids, in bytes: the rows of the dedupe map and of history in the collector share
/// (docs/spec/flow.md#permits, "How the collector share is split").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Room {
    /// The entries of the ids of the last 48 h of arrival.
    pub(super) arrival: u64,
    /// Half of what is left, for the open windows.
    pub(super) windows: u64,
    /// The other half, for the lists of the running sessions (`memory::Account`).
    pub(super) sessions: u64,
}

impl Room {
    pub(super) fn of(share: &config::Collect) -> Room {
        let left = share
            .rest
            .saturating_sub(share.live_bytes)
            .saturating_sub(share.history_cap)
            .saturating_sub(share.cold_total);
        Room {
            arrival: share.map_bytes,
            windows: left - left / 2,
            sessions: left / 2,
        }
    }

    /// What history may hold beside its permits and the 48 h part of the map.
    pub(super) fn total(self) -> u64 {
        self.windows.saturating_add(self.sessions)
    }
}

/// The parts of the role that the runner drives.
pub(super) struct Parts {
    pub(super) store: Arc<Store>,
    pub(super) hub: Hub,
    pub(super) toward: mpsc::UnboundedReceiver<Toward>,
    /// The report channel of the stage: the final rows of the runner's sessions go there.
    pub(super) stage: mpsc::Sender<Report>,
    pub(super) actors: Actors,
    /// The URL of each actor; the runner also tells the relay status rows its `wanted` counts, the last snapshot of
    /// each actor it stops, and holds their lock for its probe writes.
    pub(super) board: Board,
    pub(super) spawn: Spawn,
    pub(super) ids: Arc<dyn Ids>,
    pub(super) map: SharedMap,
    /// The history credit of the pool: at 0 the plan starts no session, and the sweep reads no page.
    pub(super) credit: Credit,
    pub(super) table: Table,
    /// `bb_bigbrotr_unserved_ids_total`.
    pub(super) unserved: Counter,
    /// The hot months of the chain: the months of the open windows.
    pub(super) hot: watch::Sender<Hot>,
    /// The tally of the stage summary.
    pub(super) tally: stages::Tally,
    /// The governor's `neg` (docs/spec/flow.md#neg): at `hold` the plan starts no NIP-77 session. A change of it, or of
    /// the credit, that lets history start more wakes the runner (docs/spec/flow.md#history-start).
    pub(super) neg: watch::Receiver<Neg>,
    /// The `wanted` keys that wait in the writer (`Writer::wanted_keys`): while one waits, the sweep reads no page.
    pub(super) keys: watch::Receiver<WantedKeys>,
}

/// The sweep of `wanted` (docs/spec/collect.md#sweep): where its pass reads next, and the session of each relay under
/// which the fetch asks its rows.
#[derive(Default)]
struct Sweep {
    /// `None` while no pass runs; else the key after which the next page starts, `None` before the first row.
    at: Option<Option<wanted::Key>>,
    /// The pass that runs, or the last one, gave the fetch an id.
    gave: bool,
    /// A request of the sweep went out with an id since that pass began.
    sent: bool,
    /// That pass found rows of relays that collect does not read: the next one starts without a rest, as those rows
    /// go.
    left: bool,
    /// The end of the last pass on the plan clock, plus `SWEEP_REST`: unless that pass `gave` and a request was
    /// `sent`, or it `left` rows, no pass starts before.
    rest: Option<SystemTime>,
    /// One session for each relay, for the life of the runner: the stage deletes the rows of each body of it
    /// (`Hub::sweep`).
    sessions: HashMap<RelayId, SessionId>,
    /// The rows of relays that collect does not read, as the pages of this step found them.
    unread: BTreeMap<RelayId, Vec<EventId>>,
    /// The delete of such rows, on a task of its own, and its relays: none of them gets an actor before it ends, as it
    /// would take the rows of a new session (`Store::unwant`, "The order of the caller").
    delete: JoinSet<()>,
    deletes: BTreeSet<RelayId>,
}

impl Sweep {
    /// The delete of the rows of relays that collect does not read runs.
    fn deleting(&mut self) -> bool {
        while self.delete.try_join_next().is_some() {}
        !self.delete.is_empty()
    }
}

/// A window that the dedupe map holds for the plan.
struct Win {
    window: Window,
    map: WindowId,
    relays: BTreeSet<RelayId>,
    idle_since: u64,
    /// Its sessions that the runner ended and whose final row may not have gone yet (`Hub::ending`): the stage reads the
    /// ids of their bodies in the map then, so the window is not idle.
    ending: Vec<SessionId>,
    /// What it takes, as `measure` said before its load.
    load: u64,
    /// What `beside` says of it.
    beside: u64,
    /// The entries that its load added to the map: the others were there.
    added: u64,
}

/// What a needed second with no window needs, as `measure` said.
struct Wait {
    /// That second alone.
    second: u64,
    /// The whole free range around it, as far as it was counted: more than the memory left.
    range: u64,
}

impl Wait {
    /// No window opens there with `memory` left: the second alone does not fit, or the range does not and is not cut.
    fn holds(&self, memory: u64, floor: u64) -> bool {
        self.second > memory || (self.range > memory && memory < floor)
    }
}

/// A history session of the runner, from its start to its final row.
struct Run {
    relay: RelayId,
    class: Class,
    /// The asked window.
    window: Window,
    wanted: Vec<EventId>,
    /// Each body that came for this session: the relay that served it and when its request ended, in ms.
    arrived: BTreeMap<EventId, (RelayId, i64)>,
    /// Each asked id that came as a copy of a kind at `skip` and that the map holds as skipped, as `arrived`: no body
    /// to store, only its rows go (`admit::Stage::bodies`).
    skipped: BTreeMap<EventId, (RelayId, i64)>,
    /// The end the actor reported, once it did: the session then waits on its wanted ids, since `waits_ms`.
    ended: Option<SessionEnd>,
    waits_ms: i64,
    /// Its local set, or what a walk takes at its start (`memory::WALK`).
    _charge: Charge,
    /// A request of its own relay did not go out, or its actor reported its end `interrupted`.
    own_close: bool,
    /// The registry or the stop of collect ended it.
    stopped: bool,
    /// The delete of the void rows of a NEG session that failed a check: `ended` holds its end until the delete is
    /// done.
    delete: Option<JoinHandle<()>>,
}

pub(super) struct Runner {
    parts: Parts,
    setup: Setup,
    windows: Vec<Win>,
    /// The needed seconds where no window opened, so that no step reads and logs them again.
    waits: BTreeMap<u64, Wait>,
    /// The plan clock when a range was last cut (`plan::floor`).
    cut: u64,
    runs: BTreeMap<SessionId, Run>,
    fetch: Fetch,
    /// The open body request of each relay.
    asked: HashMap<RelayId, Request>,
    ladder: Ladder,
    neg_errors: HashMap<RelayId, u32>,
    probing: HashSet<RelayId>,
    /// Held by each read of a newest known id of a probe.
    probe_reads: Arc<Semaphore>,
    probed_tx: mpsc::UnboundedSender<(RelayId, Option<Probed>)>,
    probed_rx: mpsc::UnboundedReceiver<(RelayId, Option<Probed>)>,
    /// Each session whose void rows are deleted (`Run::delete`).
    deleted_tx: mpsc::UnboundedSender<SessionId>,
    deleted_rx: mpsc::UnboundedReceiver<SessionId>,
    /// The history cursor of each relay as the runner moved it, before the store reads it back. A written window
    /// always starts at the cursor that its session moved, and the plan asks only below the cursor, so this is how
    /// the plan reads a written window whose epoch waits for its acknowledgement.
    pos: HashMap<RelayId, u64>,
    /// The runner's own history ends that ended refused and that the last store read did not hold.
    refused: HashMap<RelayId, Vec<plan::Refused>>,
    /// The lowest top of the refused history windows of each relay at the last step, of the store and of RAM.
    refused_low: HashMap<RelayId, u64>,
    /// The asked windows of closed live recoveries that the stage sent and the last store read did not hold; none
    /// while `since` is none, when history asks nothing.
    recovered: HashMap<RelayId, Vec<Window>>,
    /// The written windows of the runner's own history ends that the last store read did not hold.
    written: HashMap<RelayId, Vec<Window>>,
    served: BTreeMap<RelayId, u64>,
    /// The relays that walk no history at the last read of the registry (`plan::walked_by_reference`).
    walked: HashSet<RelayId>,
    /// The relays that collect reads by the last read of the registry; `None` before the first.
    collected: Option<HashSet<RelayId>>,
    /// Sessions whose wanted ids are done: `drain` writes their final rows.
    ready: Vec<SessionId>,
    sweep: Sweep,
    /// The clock at the last step.
    now: SystemTime,
    spread: RandomState,
}

impl Runner {
    pub(super) fn new(parts: Parts, setup: Setup) -> Runner {
        let (probed_tx, probed_rx) = mpsc::unbounded_channel();
        let (deleted_tx, deleted_rx) = mpsc::unbounded_channel();
        Runner {
            parts,
            setup,
            windows: Vec::new(),
            waits: BTreeMap::new(),
            cut: 0,
            runs: BTreeMap::new(),
            fetch: Fetch::default(),
            asked: HashMap::new(),
            ladder: Ladder::default(),
            neg_errors: HashMap::new(),
            probing: HashSet::new(),
            probe_reads: Arc::new(Semaphore::new(PROBE_READS)),
            probed_tx,
            probed_rx,
            deleted_tx,
            deleted_rx,
            pos: HashMap::new(),
            refused: HashMap::new(),
            refused_low: HashMap::new(),
            recovered: HashMap::new(),
            written: HashMap::new(),
            served: BTreeMap::new(),
            walked: HashSet::new(),
            collected: None,
            ready: Vec::new(),
            sweep: Sweep::default(),
            now: SystemTime::UNIX_EPOCH,
            spread: RandomState::new(),
        }
    }

    /// Runs, with the `Checker` of `checks` beside it, until `stop` fires: then each session that waits on its wanted
    /// ids or on the delete of its void rows ends `interrupted` at that instant, and the stage writes the end of every
    /// other session as its actor reports it (`Hub::close`), also one that its actor reported before and the runner
    /// did not read. The role stops the actors after.
    pub(super) async fn run(
        mut self,
        mut stop: oneshot::Receiver<()>,
        checks: mpsc::UnboundedReceiver<SpotCheck>,
    ) {
        let checker = Checker {
            store: Arc::clone(&self.parts.store),
            hub: self.parts.hub.clone(),
            map: Arc::clone(&self.parts.map),
            actors: Arc::clone(&self.parts.actors),
            provenance: self.setup.provenance,
            spread: RandomState::new(),
        };
        // A set aborts its task when it is dropped: the checker never outlives the runner.
        let mut checking = JoinSet::new();
        checking.spawn(checker.run(checks));
        let mut tick = tokio::time::interval(self.setup.every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // With `since = "none"` a credit lets history start nothing.
        let history = self.setup.since.is_some();
        loop {
            tokio::select! {
                _ = &mut stop => break,
                // No step once the stop came: a step can load a window for minutes.
                _ = tick.tick(), if stop.is_empty() => self.step().await,
                Ok(()) = self.parts.neg.changed(), if history && stop.is_empty() => self.step().await,
                Some(t) = self.parts.toward.recv() => self.toward(t).await,
                Some((relay, probed)) = self.probed_rx.recv() => self.probed(relay, probed).await,
                Some(session) = self.deleted_rx.recv() => self.deleted(session).await,
            }
        }
        checking.shutdown().await;
        let at = now_ms();
        let held: Vec<SessionId> = self
            .runs
            .iter()
            .filter(|(_, r)| r.ended.is_some())
            .map(|(s, _)| *s)
            .collect();
        for session in held {
            self.interrupt(session, at).await;
        }
        self.parts.hub.close();
        // The ends that the stage gave before that and no loop read: the stage writes them as those that come now.
        while let Ok(t) = self.parts.toward.try_recv() {
            if let Toward::End(e) = t
                && self.parts.stage.send(Report::SessionEnd(e)).await.is_err()
            {
                tracing::warn!("the stage has ended: no final row");
            }
        }
    }

    /// One read of the registry, the probes and the coverage, then one step of the plan.
    async fn step(&mut self) {
        // Before the step reads the credit and `neg`: one that comes later gives the next step.
        self.parts.neg.mark_unchanged();
        let now = (self.setup.clock)();
        self.now = now;
        let at = now_ms();
        if let Err(e) = self.registry(at).await {
            tracing::warn!(error = %e, "registry not read; the actors stay until the next read");
        }
        let probes = match self.probes(now).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "probe fields not read; no history in this step");
                return;
            }
        };
        if let Some(since) = self.setup.since {
            if let Err(e) = self.plan(now, since, &probes).await {
                tracing::warn!(error = %e, "the plan did not run in this step");
            }
            // After the plan: a relay whose NEG session starts now keeps its rows for it.
            let sweep = &mut self.sweep;
            if sweep.at.is_none()
                && (sweep.left || (sweep.gave && sweep.sent) || sweep.rest.is_none_or(|t| now >= t))
            {
                sweep.at = Some(None);
                (sweep.gave, sweep.sent, sweep.left) = (false, false, false);
            }
            self.sweep().await;
        }
        self.pump();
        self.drain().await;
    }

    /// Stops the actor of each relay that the registry no longer holds `active`, and starts one for each listed
    /// `active` relay of the networks of the file that has none (docs/spec/collect.md#relays). Finds the relays that
    /// walk no history (`walked`).
    async fn registry(&mut self, at: i64) -> Result<(), bigbrotr_store::Error> {
        let rows = self.parts.store.relay_endpoints().await?;
        self.walked = match self.setup.listed {
            Some(_) => HashSet::new(),
            None => plan::walked_by_reference(&rows),
        };
        let mut states = Vec::with_capacity(rows.len());
        let mut start = Vec::new();
        for pg::RelayEndpoint { relay: r, .. } in &rows {
            let state = match r.state {
                pg::State::Active => bigbrotr_core::doc::RelayState::Active,
                pg::State::Dormant => bigbrotr_core::doc::RelayState::Dormant,
                pg::State::Alias => bigbrotr_core::doc::RelayState::Alias,
                pg::State::Blocked => bigbrotr_core::doc::RelayState::Blocked,
            };
            let url = canonical(&r.url).ok().filter(|u| {
                let listed = self.setup.listed.as_ref();
                listed.is_none_or(|l| l.contains(u.as_str()))
                    && self.setup.networks.contains(&u.network())
            });
            // A relay out of the list or of the networks is not collected, whatever its state.
            let state = if url.is_some() {
                state
            } else {
                bigbrotr_core::doc::RelayState::Blocked
            };
            states.push((r.id, state));
            if state == bigbrotr_core::doc::RelayState::Active
                && let Some(url) = url
            {
                start.push((r.id, url, r.host));
            }
        }
        let running: Vec<registry::Actor> = read_actors(&self.parts.actors)
            .keys()
            .map(|&relay| registry::Actor {
                relay,
                sessions: self
                    .runs
                    .iter()
                    .filter(|(_, r)| r.relay == relay)
                    .map(|(s, _)| *s)
                    .collect(),
            })
            .collect();
        let at_u = u64::try_from(at).unwrap_or(0);
        for stop in registry::stops(&running, &states, at_u) {
            self.stop_relay(stop).await;
        }
        self.collected = Some(start.iter().map(|(relay, ..)| *relay).collect());
        if self.sweep.deleting() {
            start.retain(|(relay, ..)| !self.sweep.deletes.contains(relay));
        }
        let new: Vec<RelayId> = {
            let actors = read_actors(&self.parts.actors);
            start
                .iter()
                .map(|(relay, ..)| *relay)
                .filter(|relay| !actors.contains_key(relay))
                .collect()
        };
        // A relay that becomes `active` starts with no gap of its own (docs/spec/collect.md#relays), and with the flag
        // of its last probe: a relay flagged `broad filters refused` gets no live subscription until a probe clears it
        // (docs/spec/collect.md#class).
        let flagged: HashSet<RelayId> = if new.is_empty() {
            HashSet::new()
        } else {
            self.parts
                .store
                .probes(&new)
                .await?
                .into_iter()
                .filter(|p| p.probe.broad_filters_refused == Some(true))
                .map(|p| p.relay)
                .collect()
        };
        for (relay, url, host) in start {
            let mut actors = self
                .parts
                .actors
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let std::collections::btree_map::Entry::Vacant(free) = actors.entry(relay) {
                tracing::info!(relay = relay.0, url = %url, "relay active: its actor starts");
                // The URL first: a refusal of the new actor finds the host of its pause.
                self.parts.board.add(relay, url.clone(), host);
                let stored = Stored {
                    gap_from_ms: None,
                    broad_filters_refused: flagged.contains(&relay),
                };
                free.insert((self.parts.spawn)(relay, url, stored));
            }
        }
        let active: HashSet<RelayId> = read_actors(&self.parts.actors).keys().copied().collect();
        self.ladder.retain(|r| active.contains(&r));
        Ok(())
    }

    /// The relay left the registry: its actor stops, and its open sessions end `interrupted` at the instant read.
    async fn stop_relay(&mut self, stop: registry::Stop) {
        let handle = self
            .parts
            .actors
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&stop.relay);
        tracing::info!(
            relay = stop.relay.0,
            "relay no longer active: its actor stops"
        );
        self.fetch.stop_relay(stop.relay);
        self.asked.remove(&stop.relay);
        self.probing.remove(&stop.relay);
        let at = i64::try_from(stop.at).unwrap_or(i64::MAX);
        for session in stop.interrupted {
            let Some(run) = self.runs.get_mut(&session) else {
                continue;
            };
            run.stopped = true;
            // A session that the actor ended waits on its wanted ids here: it ends now. Any other ends in the actor,
            // at the same instant, by its stop.
            if run.ended.is_some() {
                self.interrupt(session, at).await;
            }
        }
        for w in &mut self.windows {
            w.relays.remove(&stop.relay);
        }
        if let Some(h) = handle {
            h.stop(Stop::Removed);
            let (board, relay) = (self.parts.board.clone(), stop.relay);
            tokio::spawn(async move { board.ended(relay, h.join().await) });
        }
    }

    /// The probe fields of the running relays; probes each relay with no class, an old probe, or a run of NIP-77
    /// errors (docs/spec/collect.md#class).
    async fn probes(
        &mut self,
        now: SystemTime,
    ) -> Result<BTreeMap<RelayId, pg::Probed>, bigbrotr_store::Error> {
        let relays: Vec<RelayId> = read_actors(&self.parts.actors).keys().copied().collect();
        let probes: BTreeMap<RelayId, pg::Probed> = self
            .parts
            .store
            .probes(&relays)
            .await?
            .into_iter()
            .map(|p| (p.relay, p))
            .collect();
        for relay in relays {
            let p = probes.get(&relay);
            let old = p
                .and_then(|p| p.probe.probed_at)
                .is_none_or(|at| now.duration_since(at).is_ok_and(|d| d >= PROBE_AGAIN));
            let due = p.and_then(|p| p.probe.class).is_none()
                || old
                || self.neg_errors.get(&relay).copied().unwrap_or(0) >= NEG_ERRORS;
            if due && !self.probing.contains(&relay) {
                self.probe(relay, now);
            }
        }
        Ok(probes)
    }

    /// Probes `relay`. Step 4 asks the newest id that the relay gave here with `created_at` at or below `now` − 1 h,
    /// when it has one (`Store::newest_id`); the pool of ids held elsewhere for a relay with none comes with the spot
    /// checks (#586). A read that fails probes nothing: the next read of the probes tries again.
    fn probe(&mut self, relay: RelayId, now: SystemTime) {
        if !read_actors(&self.parts.actors).contains_key(&relay) {
            return;
        }
        self.probing.insert(relay);
        let until = unix_s(now).saturating_sub(PROBE_BEFORE_S);
        let (store, actors) = (
            Arc::clone(&self.parts.store),
            Arc::clone(&self.parts.actors),
        );
        let (reads, tx) = (Arc::clone(&self.probe_reads), self.probed_tx.clone());
        tokio::spawn(async move {
            let newest = {
                let _read = reads.acquire().await;
                store.newest_id(relay, until).await
            };
            let probed = match newest {
                Ok(id) => {
                    // The actor of now: a registry change can have stopped the one of the step.
                    let result = read_actors(&actors)
                        .get(&relay)
                        .map(|h| h.probe(id.into_iter().collect()));
                    match result {
                        Some(r) => r.await.ok(),
                        None => None,
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, relay = relay.0, "newest known id not read; probed at the next read");
                    None
                }
            };
            let _ = tx.send((relay, probed));
        });
    }

    /// The probe of `relay` ended: a result goes to its status row; none (a refusal, a pause, no credit, a failed
    /// dial) is tried again at the next read.
    async fn probed(&mut self, relay: RelayId, probed: Option<Probed>) {
        self.probing.remove(&relay);
        let Some(p) = probed else {
            return;
        };
        let now = self.now;
        let probe = Probe {
            class: Some(p.probe.class),
            probed_at: Some(now),
            page: Some(i32::try_from(p.probe.page).unwrap_or(i32::MAX)),
            auth_required: Some(p.probe.auth_required),
            broad_filters_refused: broad_filters(&p),
        };
        let written = {
            let _rows = self.parts.board.write().await;
            self.parts.store.write_probe(relay, now, &probe).await
        };
        match written {
            Ok(()) => {
                self.neg_errors.remove(&relay);
                tracing::info!(relay = relay.0, class = ?p.probe.class, "relay probed");
            }
            Err(e) => {
                tracing::warn!(error = %e, relay = relay.0, "probe not written; probed again")
            }
        }
    }

    /// One step of `plan::next` on the inputs of now, applied in order.
    async fn plan(
        &mut self,
        now: SystemTime,
        since: u64,
        probes: &BTreeMap<RelayId, pg::Probed>,
    ) -> Result<(), bigbrotr_store::Error> {
        let clock = unix_s(now);
        let now_ms = unix_ms(now);
        self.served = self.parts.store.served(now).await?;
        let holds = |s: &Window, w: &Window| s.t_from <= w.t_from && w.t_to <= s.t_to;
        let mut covered = self.parts.store.covered().await?;
        held_back(&mut self.written, &mut covered, holds);
        let mut recovered = self.parts.store.recoveries().await?;
        held_back(&mut self.recovered, &mut recovered, holds);
        let mut refused: BTreeMap<RelayId, Vec<plan::Refused>> = self
            .parts
            .store
            .refused()
            .await?
            .into_iter()
            .map(|(relay, rows)| {
                let rows = rows.into_iter().map(|r| plan::Refused {
                    status: r.status,
                    top: r.t_to,
                    started_ms: r.started_ms,
                });
                (relay, rows.collect())
            })
            .collect();
        held_back(&mut self.refused, &mut refused, |s, r| s == r);
        let actors: Vec<RelayId> = read_actors(&self.parts.actors).keys().copied().collect();
        self.written.retain(|r, _| actors.contains(r));
        self.recovered.retain(|r, _| actors.contains(r));
        self.refused.retain(|r, _| actors.contains(r));
        self.refused_low = actors
            .iter()
            .filter_map(|&r| Some((r, refused.get(&r)?.iter().map(|x| x.top).min()?)))
            .collect();
        let mut relays = Vec::new();
        // The relays that this step may give a session: none in its host pause, in the wait of the ladder or probed.
        // While the governor holds new NIP-77 sessions, the plan gives a NIP-77 relay only a walk that adds no `wanted`
        // row (`Inputs::nip77`; docs/spec/flow.md#neg).
        let mut asked = HashSet::new();
        let mut paused_hosts = HashMap::new();
        for relay in actors {
            let Some(p) = probes.get(&relay) else {
                continue;
            };
            let Some(class) = p.probe.class else {
                continue;
            };
            if class == Class::Live {
                continue;
            }
            let paused = self
                .parts
                .board
                .url(relay)
                .filter(|u| self.parts.table.paused(u).is_some());
            if let Some(u) = &paused {
                paused_hosts.insert(relay, u.host().to_owned());
            } else if !(self.probing.contains(&relay)
                || self.ladder.waits(relay, u64::try_from(now_ms).unwrap_or(0)))
            {
                asked.insert(relay);
            }
            let stored = self.parts.store.cursor(relay, Stream::History).await?;
            let cursor = stored
                .and_then(|p| u64::try_from(p).ok())
                .into_iter()
                .chain(self.pos.get(&relay).copied())
                .min()
                // A failed window held the cursor back before a restart (`Ladder::failed_above`): a session covered
                // seconds that no live recovery asked, and moved nothing. The range goes up to the clock again, also
                // when an older window was refused.
                .or_else(|| {
                    let asked = recovered.get(&relay).map_or(&[][..], Vec::as_slice);
                    plan::newest_gap(covered.get(&relay)?, asked).map(|_| clock)
                });
            if let Some(c) = cursor {
                self.pos.insert(relay, c);
            }
            let wanted = if class == Class::Nip77 {
                let n = self.parts.store.wanted_count(relay).await?;
                self.parts.board.wanted(relay, n);
                n
            } else {
                0
            };
            relays.push(plan::Relay {
                id: relay,
                class,
                cursor,
                served: self.served.get(&relay).copied().unwrap_or(0),
                wanted,
                depth_limit: p.depth_limit.and_then(|d| u64::try_from(d).ok()),
                covered: covered.remove(&relay).unwrap_or_default(),
                broad_filters: p.probe.broad_filters_refused == Some(true),
                probed_at: p.probe.probed_at.map(unix_ms),
                refused: refused.remove(&relay).unwrap_or_default(),
                recovered: recovered.remove(&relay).unwrap_or_default(),
                walks_history: !self.walked.contains(&relay),
            });
        }
        for w in &mut self.windows {
            w.ending.retain(|s| self.parts.hub.ending(*s));
            if !w.ending.is_empty() {
                w.idle_since = clock;
            }
        }
        let mut inputs = Inputs {
            clock,
            since,
            relays,
            open: self
                .windows
                .iter()
                .map(|w| plan::Open {
                    window: w.window,
                    relays: w.relays.iter().copied().collect(),
                    idle_since: w.idle_since,
                })
                .collect(),
            credit: self.parts.credit.get(),
            slots: read_actors(&self.parts.actors).len(),
            nip77: *self.parts.neg.borrow() == Neg::MayStart,
            // Half the cap: a session at the cap adds no row and covers nothing (`admit::Bounds`), so each one starts
            // with room for as many rows as its relay has.
            wanted_start: self.setup.wanted.per_relay.div_ceil(2),
            memory: self.memory_left(),
            floor: plan::floor(self.setup.room.windows, self.cut, clock),
            density: Vec::new(),
        };
        // One function says what is left, for the plan and for `relays.history_done` (docs/spec/collect.md#history-asks).
        let left: BTreeSet<RelayId> = inputs
            .relays
            .iter()
            .filter(|r| plan::left(r, &inputs).is_some())
            .map(|r| r.id)
            .collect();
        let holding = left
            .iter()
            .filter_map(|r| paused_hosts.get(r).cloned())
            .collect();
        self.parts
            .tally
            .history(inputs.relays.iter().map(|r| r.id).collect(), left, &holding);
        if self.parts.hub.account().held() {
            // The ids of an idle window are the last that history gives up (docs/spec/flow.md#history-memory).
            self.give_way(&mut inputs.open, &BTreeSet::new());
        }
        let mut relays = std::mem::take(&mut inputs.relays);
        relays.retain(|r| asked.contains(&r.id));
        for r in &mut relays {
            self.ladder
                .turn(r, &inputs, u64::try_from(now_ms).unwrap_or(0));
        }
        inputs.relays = relays;
        let mut full = false;
        for step in self.windows_of(&mut inputs).await? {
            if let Assign::History {
                relay,
                window,
                class,
            } = step
            {
                // The sets of the sessions come in the order of the plan: one that does not fit is not passed by a
                // smaller one, or a large relay would never have its turn. A walk takes the same bytes at each relay.
                if !(full && class == Class::Nip77) {
                    full |= !self.start(relay, window, class).await?;
                }
            }
        }
        Ok(())
    }

    /// Ends the wait of each idle window that holds no second of `needed`: the plan closes it in this step, and not
    /// `plan::CLOSE_AFTER_S` after its last session. A window whose session waits for its final row is not idle.
    fn give_way(&self, open: &mut [plan::Open], needed: &BTreeSet<u64>) {
        for o in open {
            let ends = |w: &Win| w.window == o.window && !w.ending.is_empty();
            if o.relays.is_empty()
                && !needed.iter().any(|&t| o.window.contains(t))
                && !self.windows.iter().any(ends)
            {
                o.idle_since = 0;
            }
        }
    }

    /// The steps of the plan on `inputs`, with its windows closed and opened: only the sessions are left to start.
    async fn windows_of(
        &mut self,
        inputs: &mut Inputs,
    ) -> Result<Vec<Assign>, bigbrotr_store::Error> {
        let mut on_disk = None;
        // A second that no relay needs any more leaves the list, so it holds one second for each relay at most.
        let needed: BTreeSet<u64> = inputs
            .relays
            .iter()
            .filter_map(|r| plan::left(r, inputs))
            .map(|gap| gap.t_to - 1)
            .collect();
        self.waits.retain(|t, _| needed.contains(t));
        loop {
            self.waits
                .retain(|_, w| w.holds(inputs.memory, inputs.floor));
            // A second that fits no window at all frees nothing by it.
            let room = self.setup.room.windows;
            if self.waits.values().any(|w| w.second <= room) {
                self.give_way(&mut inputs.open, &needed);
            }
            // A second that waits fits no window of the plan: only the line above ends its wait.
            inputs.density = self.waits.keys().map(|&t| (second(t), u64::MAX)).collect();
            let steps = plan::next(inputs);
            if self.close(&steps) {
                inputs.memory = self.memory_left();
                continue;
            }
            let Some(room) = steps.iter().find_map(|s| match s {
                Assign::Open(w) => Some(*w),
                _ => None,
            }) else {
                return Ok(steps);
            };
            // Each session of the range, with the newest second that it needs. The plan opens the range for the first.
            let sessions: Vec<(RelayId, u64)> = steps
                .iter()
                .filter_map(|s| match s {
                    Assign::History { relay, window, .. } if room.contains(window.t_from) => {
                        Some((*relay, window.t_to - 1))
                    }
                    _ => None,
                })
                .collect();
            let Some(&(relay, newest)) = sessions.first() else {
                return Ok(steps);
            };
            let relays: Vec<RelayId> = sessions.iter().map(|(r, _)| *r).collect();
            let on_disk = match &on_disk {
                Some(sizes) => sizes,
                None => on_disk.insert(disk::partitions(&self.parts.store).await?),
            };
            let left = inputs.memory;
            let density = self.measure(room, newest, left, on_disk, &relays).await?;
            let loads = |w: Window| (plan::load(&density, w), beside(&density, w));
            let held = self.beside();
            let needs = |w: Window| {
                let (load, beside) = loads(w);
                load.saturating_add(beside.saturating_sub(held))
            };
            if let Some(w) = plan::fit_around(room, newest, left, inputs.floor, needs) {
                self.open(w, loads(w), &relays, inputs.clock).await?;
                if w != plan::free(newest, inputs) {
                    self.cut = inputs.clock;
                }
                inputs.open.push(plan::Open {
                    window: w,
                    relays: Vec::new(),
                    idle_since: inputs.clock,
                });
                inputs.memory = self.memory_left();
                inputs.floor = plan::floor(self.setup.room.windows, self.cut, inputs.clock);
                continue;
            }
            let wait = Wait {
                second: needs(second(newest)),
                range: needs(room),
            };
            let windows = self.setup.room.windows;
            let (load, beside) = loads(second(newest));
            let alone = load.saturating_add(beside);
            if alone > windows {
                tracing::warn!(
                    relay = relay.0,
                    second = newest,
                    bytes = alone,
                    windows,
                    "one second has more ids than the dedupe map has memory for: no history window opens there"
                );
            } else {
                let bytes = if wait.second > left {
                    wait.second
                } else {
                    inputs.floor
                };
                tracing::info!(
                    relay = relay.0,
                    second = newest,
                    bytes,
                    left,
                    "history waits for memory of the dedupe map"
                );
            }
            self.waits.insert(newest, wait);
        }
    }

    /// The bytes that the account leaves for another window (`memory::Account`), less the reads beside the open ones.
    fn memory_left(&self) -> u64 {
        let entries = count(super::admit::read_map(&self.parts.map).len());
        let left = self.parts.hub.account().for_windows(entries);
        left.saturating_sub(self.beside())
    }

    /// The loads of the open windows to the account.
    fn weigh(&self) {
        self.parts.hub.account().windows(
            self.windows.iter().map(|w| w.load).sum(),
            self.windows.iter().map(|w| w.added).sum(),
        );
    }

    /// The most that the reads of sessions in the open windows hold at once.
    fn beside(&self) -> u64 {
        self.windows.iter().map(|w| w.beside).max().unwrap_or(0)
    }

    /// The density of `room`, exact out from `newest` until it passes `left`: no larger half fits then. Each read is in
    /// RAM until it is counted, so they grow from one second only while one loads at most an eighth of `left`. A month
    /// whose partition cannot hold ids for more than `left` is not read: that bound is its load, all in one second, as
    /// nothing says where its ids are.
    async fn measure(
        &self,
        room: Window,
        newest: u64,
        left: u64,
        on_disk: &[PartitionSize],
        relays: &[RelayId],
    ) -> Result<Vec<(Window, u64)>, bigbrotr_store::Error> {
        let table = if self.setup.provenance {
            "sightings"
        } else {
            "events"
        };
        let month = plan::partition(room.t_from).to_string();
        let bytes: u64 = on_disk
            .iter()
            .filter(|p| p.table == table && p.partition == month)
            .map(|p| p.bytes)
            .sum();
        // The other columns of a sighting take more on disk than its place in a local set takes in RAM.
        let most = (bytes / ID_ON_DISK).saturating_mul(ENTRY + LISTED);
        let bound = vec![(second(newest), most)];
        if most.saturating_add(beside(&bound, room)) <= left {
            return Ok(bound);
        }
        let mut density = Vec::new();
        let mut load = 0_u64;
        let mut read = Window {
            t_from: newest,
            t_to: newest,
        };
        let mut length = 1;
        let halves: Vec<Window> = plan::halves(room, newest).collect();
        for half in halves.into_iter().rev() {
            let longest = read_length(half);
            while read != half {
                let part = if read.t_from > half.t_from {
                    Window {
                        t_from: half.t_from.max(read.t_from.saturating_sub(length)),
                        t_to: read.t_from,
                    }
                } else {
                    Window {
                        t_from: read.t_to,
                        t_to: half.t_to.min(read.t_to.saturating_add(length)),
                    }
                };
                let bytes = self.load_of(part, relays).await?;
                density.push((part, bytes));
                load = load.saturating_add(bytes);
                if load > left {
                    return Ok(density);
                }
                read.t_from = read.t_from.min(part.t_from);
                read.t_to = read.t_to.max(part.t_to);
                length = if bytes > left / 8 {
                    (length / 2).max(1)
                } else {
                    length.saturating_mul(2).min(longest)
                };
            }
        }
        Ok(density)
    }

    /// What `part` loads with the local sets of `relays`: the read of its window, in a map of its own that is dropped.
    async fn load_of(
        &self,
        part: Window,
        relays: &[RelayId],
    ) -> Result<u64, bigbrotr_store::Error> {
        let (from, to, provenance) = (part.t_from, part.t_to, self.setup.provenance);
        let read = dedupe::Window::read(&self.parts.store, from, to, relays, provenance).await?;
        let mut map = dedupe::Map::new();
        let id = map.load_window(read);
        // With provenance `off` every session compares the list of the window: there is no local set.
        let local: usize = if provenance {
            let sets = relays.iter().filter_map(|&r| map.local_set(id, r));
            sets.map(|set| set.len()).sum()
        } else {
            0
        };
        Ok(count(map.len()) * (ENTRY + LISTED) + count(local) * LOCAL)
    }

    /// Loads `w` into the map, with the local sets of `relays`. `measure` said what it takes: its load and `beside`.
    async fn open(
        &mut self,
        w: Window,
        (load, beside): (u64, u64),
        relays: &[RelayId],
        clock: u64,
    ) -> Result<(), bigbrotr_store::Error> {
        let provenance = self.setup.provenance;
        let read =
            dedupe::Window::read(&self.parts.store, w.t_from, w.t_to, relays, provenance).await?;
        let (map, added) = {
            let mut map = super::admit::write_map(&self.parts.map);
            let before = map.len();
            let id = map.load_window(read);
            (id, count(map.len() - before))
        };
        self.windows.push(Win {
            window: w,
            map,
            relays: BTreeSet::new(),
            idle_since: clock,
            ending: Vec::new(),
            load,
            beside,
            added,
        });
        self.weigh();
        let left = self.memory_left();
        let (t_from, t_to) = (w.t_from, w.t_to);
        tracing::info!(t_from, t_to, bytes = load, left, "history window opens");
        self.publish_hot();
        Ok(())
    }

    /// Closes the open windows that `steps` close; returns whether one closed. Their ids leave the map now, not at the
    /// next expiry of the stage: a window that opens in the same step needs their memory. No body whose rows the stage
    /// still has to send is among them (`Win::ending`).
    fn close(&mut self, steps: &[Assign]) -> bool {
        let mut closed = Vec::new();
        self.windows.retain(|w| {
            let closes = steps.contains(&Assign::Close(w.window));
            if closes {
                closed.push((w.window, w.map));
            }
            !closes
        });
        if closed.is_empty() {
            return false;
        }
        self.weigh();
        {
            let mut map = super::admit::write_map(&self.parts.map);
            for (_, id) in &closed {
                map.close_window(*id);
            }
            map.expire(now_ms());
        }
        for (w, _) in &closed {
            tracing::info!(t_from = w.t_from, t_to = w.t_to, "history window closes");
        }
        self.publish_hot();
        true
    }

    /// The months of the open windows to the chain, when they changed, and the windows to the tally. Each window lies
    /// in one month.
    fn publish_hot(&self) {
        self.parts
            .tally
            .windows(self.windows.iter().map(|w| w.window).collect());
        let months = self
            .windows
            .iter()
            .map(|w| plan::partition(w.window.t_from))
            .collect();
        let hot = Hot::History(months);
        self.parts.hot.send_if_modified(|now| {
            let changed = *now != hot;
            *now = hot;
            changed
        });
    }

    /// Starts a history session of `relay` on `window`, by the method of `class`; `false` when the memory of the
    /// sessions has no room for it now: a later step starts it.
    async fn start(
        &mut self,
        relay: RelayId,
        window: Window,
        class: Class,
    ) -> Result<bool, bigbrotr_store::Error> {
        let Some(at) = self
            .windows
            .iter()
            .position(|o| o.window.contains(window.t_from))
        else {
            return Ok(true);
        };
        let map_id = self.windows[at].map;
        let local = if class == Class::Nip77 {
            let held = super::admit::read_map(&self.parts.map).local_set(map_id, relay);
            let mut set = match held {
                Some(set) => set,
                // The plan's window was loaded before this relay had a session in it.
                None => relay_set(&self.parts.store, window, relay).await?,
            };
            if let Some(kinds) = &self.setup.kinds {
                // The map holds the kind of each id of a loaded window; an id of no known kind stays, as before.
                let map = super::admit::read_map(&self.parts.map);
                set.retain(|(_, id)| map.known_id(id).is_none_or(|k| kinds.contains(&k.kind())));
            }
            Some(set)
        } else {
            None
        };
        let account = self.parts.hub.account();
        let bytes = match &local {
            Some(set) => count(set.len()).saturating_mul(memory::LOCAL_ID),
            None => memory::WALK,
        };
        if !account.starts(bytes) {
            tracing::debug!(relay = relay.0, bytes, "history session waits for memory");
            return Ok(false);
        }
        let mut charge = account.charge();
        charge.set(bytes);
        let session = self.parts.ids.next().await;
        self.parts.hub.run(session, relay, class == Class::Nip77);
        let sent = read_actors(&self.parts.actors).get(&relay).map(|h| {
            h.history(window, class, session, local.map(LocalSet));
        });
        if sent.is_none() {
            self.parts.hub.end(session, Vec::new(), Vec::new());
            return Ok(true);
        }
        self.windows[at].relays.insert(relay);
        tracing::info!(
            relay = relay.0,
            ?class,
            t_from = window.t_from,
            t_to = window.t_to,
            session = session.0,
            "history session starts"
        );
        self.runs.insert(
            session,
            Run {
                relay,
                class,
                window,
                wanted: Vec::new(),
                arrived: BTreeMap::new(),
                skipped: BTreeMap::new(),
                ended: None,
                waits_ms: 0,
                _charge: charge,
                own_close: false,
                stopped: false,
                delete: None,
            },
        );
        Ok(true)
    }

    async fn toward(&mut self, t: Toward) {
        match t {
            Toward::Needed { session, wanted } => {
                if let Some(run) = self.runs.get_mut(&session) {
                    run.wanted.extend(wanted);
                }
            }
            Toward::Fetched {
                session,
                relay,
                missed,
                unsent,
                refused,
                budget,
                violation,
            } => {
                if violation {
                    self.violated(session, relay);
                }
                self.fetched(session, relay, &missed, &unsent, refused, budget)
                    .await
            }
            Toward::End(e) => self.ended(e).await,
            // With `since = "none"` history asks nothing, so no recovery window either
            // (docs/spec/collect.md#recovery-windows).
            Toward::Recovered { relay, window } => {
                if self.setup.since.is_some() {
                    self.recovered.entry(relay).or_default().push(window);
                }
            }
        }
    }

    /// The actor ended a session. A NEG session that reconciled `ok` with wanted ids waits on them, and one that
    /// failed a check on the delete of its void rows; every other session writes its final row now.
    async fn ended(&mut self, e: SessionEnd) {
        let Some(run) = self.runs.get_mut(&e.session) else {
            return;
        };
        if e.status == Status::Interrupted && !run.stopped {
            run.own_close = true;
        }
        let session = e.session;
        let void = self.parts.hub.void_rows(session);
        if void.is_none()
            && (run.class != Class::Nip77 || e.status != Status::Ok || run.wanted.is_empty())
        {
            self.finish(session, e).await;
            return;
        }
        if run.stopped {
            // Its wanted ids are asked of no relay now, and no delete starts for a relay that the registry can give
            // an actor again: it covers nothing, and its rows stay.
            let mut e = e;
            e.status = Status::Interrupted;
            self.finish(session, e).await;
            return;
        }
        if let Some(rows) = void {
            run.ended = Some(e);
            self.unwant(session, rows);
            return;
        }
        let (relay, ids) = (run.relay, run.wanted.clone());
        run.ended = Some(e);
        run.waits_ms = now_ms();
        let wanted = match session_wanted(&self.parts.store, &self.parts.map, relay, &ids).await {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(error = %err, relay = relay.0, "wanted rows not read; the session ends interrupted");
                self.interrupt(session, now_ms()).await;
                return;
            }
        };
        self.fetch.add(session, relay, &wanted);
        self.pump();
        self.drain().await;
    }

    /// Starts the delete of the void rows `rows` of `session`, which waits with its end in hand: its final row goes
    /// when they are gone (`deleted`). The delete has no session in its key: one that ran after a later session of the
    /// relay kept a row would take that row. So the final row waits for it, and the relay, which the row frees, gets no
    /// session before (`Store::unwant`, "The order of the caller"). On a task of its own: 1,000,000 rows take about
    /// 1,000 s on the share of staging (docs/spec/flow.md#wanted-delete).
    fn unwant(&mut self, session: SessionId, rows: Arc<[EventId]>) {
        let Some(run) = self.runs.get_mut(&session) else {
            return;
        };
        let (store, relay, done) = (
            Arc::clone(&self.parts.store),
            run.relay,
            self.deleted_tx.clone(),
        );
        run.delete = Some(tokio::spawn(async move {
            let failed = "void wanted rows not deleted; deleted again after the wait";
            super::admit::retry(rows.len(), failed, || store.unwant(relay, &rows)).await;
            // A runner that has ended reads nothing.
            let _ = done.send(session);
        }));
    }

    /// The body requests that the free connections take, the ids that failed and the sessions that wait on nothing.
    /// A session that a request to its own relay ends `violation` has void rows, as one that failed a check: its
    /// final row waits for their delete (docs/spec/collect.md#sessions, the status `violation`).
    fn pump(&mut self) {
        let actors: BTreeSet<RelayId> = read_actors(&self.parts.actors).keys().copied().collect();
        let step = self.fetch.step(&self.served, &actors, FETCH_SLOTS);
        // Fetch fails an id also without a count of the store: a row at the last attempt when its session came, or
        // a count that the store did not write. `fetched` gives the hub the failures that the store counted.
        let failed: Vec<EventId> = step.failed.iter().map(|(_, id)| *id).collect();
        self.parts.hub.failed(&failed);
        for req in step.requests {
            if let Some(h) = read_actors(&self.parts.actors).get(&req.relay) {
                h.fetch(req.ids.clone(), req.session);
            }
            self.asked.insert(req.relay, req);
        }
        for (session, end) in step.ended {
            let Some(run) = self.runs.get_mut(&session) else {
                continue;
            };
            let Some(e) = run.ended.as_mut() else {
                continue;
            };
            e.status = match end {
                fetch::End::Done => e.status,
                fetch::End::Interrupted => Status::Interrupted,
                fetch::End::NoCredit => Status::NoCredit,
                fetch::End::Refused => Status::Refused,
                fetch::End::Violation => Status::Violation,
            };
            let void = if end == fetch::End::Violation {
                self.parts.hub.void(run.relay, session);
                self.parts.hub.void_rows(session)
            } else {
                None
            };
            match void {
                Some(rows) => self.unwant(session, rows),
                None => self.ready.push(session),
            }
        }
    }

    /// Writes the final row of each session that `pump` found done, then tells the tally since when the oldest
    /// session left waits on its wanted ids.
    async fn drain(&mut self) {
        for session in std::mem::take(&mut self.ready) {
            if let Some(e) = self.runs.get_mut(&session).and_then(|r| r.ended.take()) {
                self.finish(session, e).await;
            }
        }
        let waits = self
            .runs
            .values()
            .filter(|r| r.ended.is_some() && r.delete.is_none())
            .map(|r| r.waits_ms)
            .min();
        self.parts.tally.wanted_since(waits);
    }

    /// The void rows of `session` are deleted: its final row goes, with the status of its failed check.
    async fn deleted(&mut self, session: SessionId) {
        if let Some(e) = self.runs.get_mut(&session).and_then(|r| r.ended.take()) {
            self.finish(session, e).await;
        }
    }

    /// Ends a session that waits on its wanted ids `interrupted` at `at_ms`: its open ids keep their rows. So does a
    /// session that waits on the delete of its void rows: the delete stops first, as no statement of it may start
    /// after the final row, and the rows that it left stay, as those of any session that ends `interrupted`. A
    /// statement that the store had sent still ends; the relay has no actor then, and gets one at the earliest at the
    /// next read of the registry.
    async fn interrupt(&mut self, session: SessionId, at_ms: i64) {
        let Some(run) = self.runs.get_mut(&session) else {
            return;
        };
        let Some(mut e) = run.ended.take() else {
            return;
        };
        if let Some(delete) = run.delete.take() {
            delete.abort();
            // Until the task is gone: it sends no statement after this.
            let _ = delete.await;
        }
        e.status = Status::Interrupted;
        e.ended_ms = e.ended_ms.max(at_ms.min(now_ms()));
        self.finish(session, e).await;
    }

    /// The final row of a session, through the stage, with its cursor move and the bodies that came; then the ladder
    /// and the window get its end.
    async fn finish(&mut self, session: SessionId, mut e: SessionEnd) {
        let Some(run) = self.runs.remove(&session) else {
            return;
        };
        // Out of the hub first: no failure and no sighting reaches the Tally after its count.
        let tally = self.parts.hub.tally(session).unwrap_or_default();
        let mut moves = Vec::new();
        if e.method == Method::Neg {
            let end = tally.end(e.status, e.window, &self.parts.unserved);
            e.status = end.status;
            e.window = end.window;
            e.missing = end.missing;
            e.unserved = end.unserved;
            e.found = e
                .found
                .saturating_add(u64::try_from(run.arrived.len()).unwrap_or(u64::MAX));
            if !run.wanted.is_empty() {
                e.ended_ms = e.ended_ms.max(now_ms());
            }
        }
        let bodies: Vec<Body> = run
            .arrived
            .iter()
            .chain(&run.skipped)
            .map(|(id, &(server, at_ms))| Body {
                id: *id,
                server,
                at_ms,
            })
            .collect();
        self.parts.hub.cut_unproved(&mut e);
        let covered = !e.window.is_empty();
        if matches!(
            e.status,
            Status::RefusedAge | Status::RefusedAuth | Status::RefusedSize
        ) {
            self.refused
                .entry(run.relay)
                .or_default()
                .push(plan::Refused {
                    status: e.status,
                    top: e.window.t_to,
                    started_ms: e.started_ms,
                });
        }
        let low = self
            .refused
            .get(&run.relay)
            .into_iter()
            .flatten()
            .map(|r| r.top)
            .chain(self.refused_low.get(&run.relay).copied())
            .min();
        let top = plan::top(self.pos.get(&run.relay).copied(), low, unix_s(self.now));
        if covered {
            self.written.entry(run.relay).or_default().push(e.window);
            // The cursor moves only down, to the bottom of a written window that starts below the top of the range:
            // a session on a recovery window at or above it moves nothing (docs/spec/collect.md#recovery-windows).
            if e.window.t_from < top && !self.ladder.failed_above(run.relay, e.window, top) {
                self.pos.insert(run.relay, e.window.t_from);
                moves.push(CursorMove {
                    relay: run.relay,
                    stream: Stream::History,
                    pos: Change::Set(i64::try_from(e.window.t_from).unwrap_or(i64::MAX)),
                    pinned: Change::Keep,
                    wanted: Vec::new(),
                });
            }
        } else if matches!(e.status, Status::Violation | Status::Inconsistent)
            && run.window.t_to <= top
        {
            // The range of a relay with no cursor ends at its first session (docs/spec/collect.md#history-asks): with
            // no top in RAM, the seconds since would be a window to ask at each step, before the failed one.
            self.pos.entry(run.relay).or_insert(run.window.t_to);
        }
        tracing::info!(
            relay = run.relay.0,
            session = session.0,
            status = e.status.as_str(),
            t_from = e.window.t_from,
            t_to = e.window.t_to,
            missing = e.missing,
            "history session ends"
        );
        let status = e.status;
        self.parts.hub.end(session, moves, bodies);
        if self.parts.stage.send(Report::SessionEnd(e)).await.is_err() {
            tracing::warn!(session = session.0, "the stage has ended: no final row");
        }
        if e_is_neg(run.class) {
            let errors = self.neg_errors.entry(run.relay).or_default();
            match status {
                Status::Ok => *errors = 0,
                Status::Interrupted if run.own_close => *errors += 1,
                _ => {}
            }
        }
        let now = self.now;
        if !run.stopped {
            let at_ms = u64::try_from(unix_ms(now)).unwrap_or(0);
            let spread = self.spread(run.relay, at_ms);
            self.ladder.end(
                run.relay,
                ladder::End {
                    at_ms,
                    status,
                    asked: run.window,
                    covered,
                    own_close: run.own_close,
                    spread,
                },
            );
        }
        let clock = unix_s(now);
        for w in &mut self.windows {
            if w.window.contains(run.window.t_from) {
                w.ending.push(session);
                if w.relays.remove(&run.relay) {
                    w.idle_since = clock;
                }
            }
        }
    }

    /// The random part of a wait (`core::retry::spread`), in ±`refusal::SPREAD_PERMILLE`: a hash of the relay and
    /// the instant under the key of the process, so relays that fail together do not come back together.
    fn spread(&self, relay: RelayId, at_ms: u64) -> i32 {
        let span = u64::try_from(2 * refusal::SPREAD_PERMILLE + 1).unwrap_or(1);
        let h = self.spread.hash_one((relay.0, at_ms)) % span;
        i32::try_from(h).unwrap_or(0) - refusal::SPREAD_PERMILLE
    }

    /// A body request of `session` to `relay` broke the 1% rule (docs/spec/collect.md#verification). The NEG session
    /// of that relay ends `violation` once its other requests are back (`pump`, which deletes its `wanted` rows
    /// first), and its end gives the relay its violation wait (`finish`). A request of the sweep, or of a session of another relay, ends no session of this relay: the
    /// relay gets its violation wait here, as from a session (docs/spec/collect.md#history-wait).
    fn violated(&mut self, session: SessionId, relay: RelayId) {
        if self
            .runs
            .get(&session)
            .is_some_and(|run| run.relay == relay)
        {
            self.fetch.stop(session, fetch::End::Violation);
            return;
        }
        let at_ms = u64::try_from(unix_ms(self.now)).unwrap_or(0);
        let spread = self.spread(relay, at_ms);
        self.ladder.end(
            relay,
            ladder::End {
                at_ms,
                status: Status::Violation,
                asked: Window::EMPTY,
                covered: false,
                own_close: false,
                spread,
            },
        );
    }

    /// The end of a body request: its counts go to `Fetch` and to the `wanted` rows. A request that credit 0 stopped
    /// ends its session `no_credit`, and its relay failed nothing (docs/spec/collect.md#scheduler, "Budget";
    /// docs/spec/collect.md#history-wait).
    async fn fetched(
        &mut self,
        session: SessionId,
        relay: RelayId,
        missed: &[EventId],
        unsent: &[EventId],
        refused: bool,
        budget: bool,
    ) {
        let Some(req) = self.asked.remove(&relay) else {
            return;
        };
        // An id that came as a copy of a kind at `skip`, whose id the map holds now, is no failed attempt: for `Fetch`
        // it came, and only its rows go (docs/spec/collect.md#dedupe-map, fill rule 4). Its copy came before this end.
        let (skipped, missed): (Vec<EventId>, Vec<EventId>) = {
            let map = super::admit::read_map(&self.parts.map);
            missed.iter().partition(|id| map.skipped(id))
        };
        let missed = &missed[..];
        self.fetch.report(req.no, missed, unsent, refused);
        if budget && !unsent.is_empty() {
            self.fetch.stop(req.session, fetch::End::NoCredit);
        }
        let not_come: HashSet<&EventId> = missed.iter().chain(unsent).chain(&skipped).collect();
        let at_ms = now_ms();
        let came = req
            .ids
            .iter()
            .filter(|id| !not_come.contains(id))
            .map(|id| (*id, (relay, at_ms)));
        // A body of the sweep needs no session: the stage deletes its rows as it comes.
        let fetched = if let Some(run) = self.runs.get_mut(&session) {
            let before = run.arrived.len();
            run.arrived.extend(came);
            run.skipped
                .extend(skipped.iter().map(|id| (*id, (relay, at_ms))));
            if !unsent.is_empty() && relay == run.relay && !refused && !budget {
                run.own_close = true;
            }
            run.arrived.len().saturating_sub(before)
        } else {
            came.count()
        };
        self.parts
            .tally
            .fetched(at_ms, u64::try_from(fetched).unwrap_or(u64::MAX));
        if !missed.is_empty() {
            match self.parts.store.fetch_failed(missed).await {
                // The third failure deleted every row of these ids: it fails in each session that holds one open,
                // also one whose actor still reconciles (docs/spec/collect.md#nip77, "Unserved ids").
                Ok(gone) => self.parts.hub.failed(&gone),
                Err(e) => {
                    tracing::warn!(error = %e, ids = missed.len(), "failed fetches not counted in the wanted rows")
                }
            }
        }
        // A sweep session that a report stopped, with no other request open, leaves the fetch first: an id that the
        // sweep gave it would wait for its end only. Only the end of a request of the sweep that went out whole reads
        // pages. After any other end the sweep reads at the next plan step: the reports of NEG sessions never wait for
        // its pages, and a request of its own that did not go out (credit 0, a host pause, a failed dial) fetched
        // nothing and frees all rows of its session, so a read at each such end would walk the whole table at the
        // speed of those ends.
        self.pump();
        if self.sweep.sessions.values().any(|s| *s == req.session) {
            self.sweep.sent |= req.ids.len() > unsent.len();
            if unsent.is_empty() {
                self.sweep().await;
            }
        }
        self.pump();
        self.drain().await;
    }

    /// The sweep of `wanted` (docs/spec/collect.md#sweep): pages, at most `SWEEP_READS`, while `sweep_page` reads one.
    async fn sweep(&mut self) {
        for _ in 0..SWEEP_READS {
            if !self.sweep_page().await {
                break;
            }
        }
        if !self.sweep.unread.is_empty() {
            self.delete_unread();
        }
    }

    /// Deletes the rows of relays that collect does not read, which the pages of this step found: nobody asks their
    /// bodies, and `wanted` at its bound holds the NIP-77 sessions of every other relay (docs/spec/flow.md#wanted-share).
    /// No session that they came from covered its window, so a session of the relay, active again, names their ids
    /// again. One delete at a time: the rows that a page finds meanwhile stay for the next pass.
    fn delete_unread(&mut self) {
        let unread = std::mem::take(&mut self.sweep.unread);
        let store = Arc::clone(&self.parts.store);
        self.sweep.deletes = unread.keys().copied().collect();
        self.sweep.delete.spawn(async move {
            for (relay, ids) in unread {
                match store.unwant(relay, &ids).await {
                    Ok(rows) => {
                        tracing::info!(relay = relay.0, rows, "wanted rows of a relay not collected deleted");
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, relay = relay.0, "wanted rows of a relay not collected stay for the next pass");
                    }
                }
            }
        });
    }

    /// One page of the sweep, when a pass runs, the history credit is above 0, its open rows are fewer than a page and
    /// no `wanted` key waits in the writer; returns whether it read one. At credit 0 no request goes out
    /// (docs/spec/collect.md#scheduler, "Budget"), so the pass goes on at the first plan step with credit, as the plan
    /// starts no session at 0. Each id goes to the fetch under the sweep session of each of its relays that has an
    /// actor and no host pause, one open row each, so the fetch asks them in its usual order. An id is left to a NEG
    /// session of one of its relays, which may want it; to the fetch that holds it; and to a delete on the way
    /// (`Hub::leave`): so the sweep asks no body twice for one row. A page ends before its last id, whose rows may go
    /// on in the next one; a short page ends the pass, and the next one may rest first (`SWEEP_REST`). The rows of an
    /// id that only relays announced which collect does not read go (`delete_unread`).
    async fn sweep_page(&mut self) -> bool {
        let Some(after) = self.sweep.at else {
            return false;
        };
        if self.parts.credit.get() == 0 {
            return false;
        }
        // `leave` before the waiting keys: the writer publishes its waiting keys before the Ack that takes a relay out
        // of `leave`, so a key that a delete left waiting is in one of the two reads.
        let leave = self.parts.hub.leave();
        if self.parts.keys.borrow().waiting > 0 {
            return false;
        }
        let open: usize = self
            .sweep
            .sessions
            .values()
            .map(|s| self.fetch.open(*s))
            .sum();
        if open >= SWEEP_PAGE {
            return false;
        }
        let limit = u32::try_from(SWEEP_PAGE).unwrap_or(u32::MAX);
        let mut page = match self.parts.store.wanted_after(after, limit).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "wanted not read; the sweep reads the page again");
                return false;
            }
        };
        let read = page.len();
        let ends = read < SWEEP_PAGE;
        if ends {
            self.sweep.at = None;
        } else {
            let last = page.last().map(|w| w.key.id);
            let cut = page.partition_point(|w| Some(w.key.id) != last);
            // A page of one id only (more relays than a page) is taken whole.
            if cut > 0 {
                page.truncate(cut);
            }
            self.sweep.at = page.last().map(|w| Some(w.key));
        }
        let actors: HashSet<RelayId> = read_actors(&self.parts.actors).keys().copied().collect();
        let busy: HashSet<RelayId> = self
            .runs
            .values()
            .filter(|r| r.class == Class::Nip77)
            .map(|r| r.relay)
            .collect();
        let askable = |relay: &RelayId| {
            actors.contains(relay)
                && self
                    .parts
                    .board
                    .url(*relay)
                    .is_some_and(|u| self.parts.table.paused(&u).is_none())
        };
        let mut by_relay: BTreeMap<RelayId, Vec<Wanted>> = BTreeMap::new();
        let deleting = self.sweep.deleting();
        let mut unread = std::mem::take(&mut self.sweep.unread);
        let mut left = false;
        let mut given = 0usize;
        for rows in page.chunk_by(|a, b| a.key.id == b.key.id) {
            let id = EventId(rows[0].key.id);
            let relays: Vec<RelayId> = rows
                .iter()
                .filter_map(|w| u32::try_from(w.key.relay).ok().map(RelayId))
                .collect();
            if self.fetch.holds(&id)
                || leave.ids.contains(&id)
                || relays
                    .iter()
                    .any(|r| busy.contains(r) || leave.relays.contains(r))
            {
                continue;
            }
            let collected = self.collected.as_ref();
            if collected.is_some_and(|c| !relays.iter().any(|r| c.contains(r))) {
                left = true;
                if !deleting {
                    for relay in relays {
                        unread.entry(relay).or_default().push(id);
                    }
                }
                continue;
            }
            let holders: Vec<RelayId> = relays.into_iter().filter(askable).collect();
            // A row past its last attempt, which no failure deleted, is asked once more: its next failure deletes it.
            let attempts = rows.iter().map(|w| w.attempts).max().unwrap_or(0);
            let w = Wanted {
                id,
                holders: holders.clone(),
                attempts: u8::try_from(attempts.clamp(0, i16::from(fetch::ATTEMPTS) - 1))
                    .unwrap_or(0),
            };
            given += usize::from(!holders.is_empty());
            for relay in holders {
                by_relay.entry(relay).or_default().push(w.clone());
            }
        }
        tracing::debug!(rows = read, given, "sweep page");
        self.sweep.unread = unread;
        self.sweep.left |= left;
        self.sweep.gave |= given > 0;
        if ends {
            self.sweep.rest = Some(self.now + SWEEP_REST);
        }
        for (relay, wanted) in by_relay {
            let session = match self.sweep.sessions.get(&relay) {
                Some(s) => *s,
                None => {
                    let s = self.parts.ids.next().await;
                    self.parts.hub.sweep(s);
                    self.sweep.sessions.insert(relay, s);
                    s
                }
            };
            self.fetch.add(session, relay, &wanted);
        }
        true
    }
}

/// Answers the spot checks of the walks (docs/spec/collect.md#spot-checks), one at a time in the order they come, on a
/// task beside the runner: a walk holds what is left of a page reservation until it has its answer, so the answer waits
/// for no plan step and no end of a session (docs/spec/flow.md#idle-pools).
struct Checker {
    store: Arc<Store>,
    hub: Hub,
    map: SharedMap,
    actors: Actors,
    provenance: bool,
    spread: RandomState,
}

impl Checker {
    /// Runs until the runner ends it.
    async fn run(self, mut checks: mpsc::UnboundedReceiver<SpotCheck>) {
        while let Some(check) = checks.recv().await {
            let ids = match self.ids(&check).await {
                Ok(ids) => ids,
                Err(e) => {
                    // Nothing tested proves nothing: the walk covers no part of this stretch or below it. The walk
                    // goes on, as no answer fails the check but a served id.
                    let top = check.stretch.window.t_to;
                    self.hub.unproved(check.session, top);
                    let why = "known ids not read; the walk covers nothing from here down";
                    tracing::warn!(error = %e, session = check.session.0, top, "{why}");
                    Vec::new()
                }
            };
            // No actor: its relay left the registry, and its stop ends the walk.
            if let Some(h) = read_actors(&self.actors).get(&check.relay) {
                h.check(check.session, ids);
            }
        }
    }

    /// The ids of a spot check: a sample of the missing known ids of its stretch, from a read of the known ids of the
    /// stretch at the check (`relay_set`), so a walk holds none of them between two checks. None with provenance
    /// `off`, which keeps no relay's ids.
    async fn ids(&self, check: &SpotCheck) -> Result<Vec<EventId>, bigbrotr_store::Error> {
        if !self.provenance {
            return Ok(Vec::new());
        }
        let window = check.stretch.window;
        let known = relay_set(&self.store, window, check.relay).await?;
        let map = super::admit::read_map(&self.map);
        let seed = self.spread.hash_one((check.session.0, window.t_from));
        Ok(spot::missing_known(
            &known,
            &check.stretch,
            |id| Some(map.known_id(id)?.kind()),
            seed,
        ))
    }
}

/// The spans that `relay_set` reads `window` in, in order: each `KNOWN_READ_S` long, or 1/`KNOWN_READS` of a longer
/// window, so the reads of a window are at most `KNOWN_READS`, whatever its length. Every month is read by days, so no
/// read is longer than one of a day; the window before 2020 (`plan::month`), 18,262 days that hold 1,026,522 ids in the
/// corpus, fewer than its worst day, is read in 32 spans: a read for each day kept the runner on empty reads for
/// most of a minute.
fn read_spans(window: Window) -> impl Iterator<Item = Window> {
    let span = read_length(window);
    let mut from = window.t_from;
    std::iter::from_fn(move || {
        (from < window.t_to).then(|| {
            let to = window.t_to.min(from.saturating_add(span));
            let read = Window {
                t_from: from,
                t_to: to,
            };
            from = to;
            read
        })
    })
}

/// The length of each of `read_spans`, but the last.
fn read_length(window: Window) -> u64 {
    let length = window.t_to.saturating_sub(window.t_from);
    KNOWN_READ_S.max(length.div_ceil(KNOWN_READS))
}

/// The most that sessions in the open window `w` read beside it at once: two reads of `relay_set`, one for the start of
/// a session and one for a spot check, each of the densest span of `density`, as if one relay gave every id of it.
fn beside(density: &[(Window, u64)], w: Window) -> u64 {
    let length = read_length(w);
    let starts = density
        .iter()
        .flat_map(|(d, _)| [d.t_from, d.t_to.saturating_sub(length)]);
    let densest = starts
        .map(|t| {
            let t_from = t.clamp(w.t_from, w.t_to);
            let t_to = w.t_to.min(t_from.saturating_add(length));
            plan::load(density, Window { t_from, t_to })
        })
        .max()
        .unwrap_or(0);
    (densest / (ENTRY + LISTED) * LISTED).saturating_mul(2)
}

/// The ids that `relay` gave this installation in `window`, with their `created_at`, in that order: its local set, from
/// one read of each span of `read_spans`, which gets the rows of this relay alone (`dedupe::relay_ids`), 40 B per id. At
/// most two run at once, one of the runner and one of its `Checker`. Only with provenance `all`: with `off` the set of
/// each relay is every id of the open window, which the map holds.
async fn relay_set(
    store: &Store,
    window: Window,
    relay: RelayId,
) -> Result<Vec<(u64, EventId)>, bigbrotr_store::Error> {
    let mut set = Vec::new();
    for span in read_spans(window) {
        set.extend(dedupe::relay_ids(store, span.t_from, span.t_to, relay).await?);
    }
    Ok(set)
}

/// The attempts of the `wanted` rows of `ids` and `relay`, by id: the rows of the ids of one NEG session only, never
/// every row of the relay, which can be 1,000,000 (docs/spec/collect.md#nip77; the memory kill of #1781).
async fn session_rows(
    store: &Store,
    relay: RelayId,
    ids: &[EventId],
) -> Result<HashMap<EventId, i16>, bigbrotr_store::Error> {
    Ok(store
        .wanted(relay, ids)
        .await?
        .into_iter()
        .map(|w| (EventId(w.key.id), w.attempts))
        .collect())
}

/// The wanted ids `ids` of a NEG session of `relay` at its end, with the attempts of their rows (`session_rows`) and
/// the relays that want each.
async fn session_wanted(
    store: &Store,
    map: &SharedMap,
    relay: RelayId,
    ids: &[EventId],
) -> Result<Vec<Wanted>, bigbrotr_store::Error> {
    let attempts = session_rows(store, relay, ids).await?;
    let mut holders: HashMap<EventId, Vec<RelayId>> = HashMap::new();
    for (id, r) in store.announcers(ids).await? {
        holders.entry(id).or_default().push(r);
    }
    let mut seen = HashSet::new();
    let map = super::admit::read_map(map);
    Ok(ids
        .iter()
        .filter(|id| seen.insert(**id))
        .filter_map(|id| {
            // Its body came since: nothing to fetch. Its row goes with its sighting, which can still wait for the
            // samples of the session (`spot::Claims::hold`), so the row can still be there. So does a copy of a kind
            // at `skip` with its id: present, as at the need split (docs/spec/collect.md#dedupe-map, fill rule 4).
            if map.known_id(id).is_some() || map.skipped(id) {
                return None;
            }
            let attempts = match attempts.get(id) {
                Some(&a) => u8::try_from(a).unwrap_or(fetch::ATTEMPTS),
                // Its third failure in another session deleted its rows: it failed here too.
                None => fetch::ATTEMPTS,
            };
            Some(Wanted {
                id: *id,
                holders: holders.remove(id).unwrap_or_default(),
                attempts,
            })
        })
        .collect())
}

/// The broad-filters flag as the probe measured it (docs/spec/collect.md#class): what step 4 found when it went out;
/// `false` when step 3 did not end with an empty `EOSE`, so the relay made no claim that step 4 tests; `None` when
/// step 3 was empty and step 4 had no id to ask, or step 3 did not go out.
fn broad_filters(p: &Probed) -> Option<bool> {
    let mut flag = None;
    for step in &p.steps {
        match *step {
            Step::History { end, events, .. } => {
                flag = (end != StepEnd::Eose || events > 0).then_some(false);
            }
            Step::Ids { .. } => flag = Some(p.probe.broad_filters_refused),
            Step::Live { .. } | Step::Nip77 { .. } => {}
        }
    }
    flag
}

/// Adds to the store read `stored` each of the runner's `pending` ends that no entry of its relay `holds`, and keeps in
/// `pending` only those: the ends whose epoch still waits for its acknowledgement.
fn held_back<T: Copy>(
    pending: &mut HashMap<RelayId, Vec<T>>,
    stored: &mut BTreeMap<RelayId, Vec<T>>,
    holds: impl Fn(&T, &T) -> bool,
) {
    for (relay, ends) in pending.iter_mut() {
        let stored = stored.entry(*relay).or_default();
        ends.retain(|e| !stored.iter().any(|s| holds(s, e)));
        stored.extend(ends.iter().copied());
    }
    pending.retain(|_, ends| !ends.is_empty());
}

/// The window of one second.
fn second(t: u64) -> Window {
    Window {
        t_from: t,
        t_to: t.saturating_add(1),
    }
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

fn e_is_neg(class: Class) -> bool {
    class == Class::Nip77
}

#[cfg(test)]
mod tests;
