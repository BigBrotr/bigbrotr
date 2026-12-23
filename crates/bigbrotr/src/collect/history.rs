//! The history runner of collect (docs/spec/collect.md#scheduler, #sessions, #nip77, #relays, #class, #backoff): one
//! task that runs the pure functions of `scheduler` on what the store and the actors say, and applies their result.
//!
//! Every `READ_EVERY` (`Setup::every`), and at once when history may start more than before (`flow::Steer::credit`), it
//! reads the registry, the probe fields and the coverage, stops the actor of each relay that is no longer `active`
//! (`registry::stops`), gives the live places (`relays::place`), starts an actor for each relay that has none, also at
//! the start of the role, probes each relay with no class, and runs `plan::next`. A window that the plan opens is loaded
//! into the dedupe map with one scan, which gives the local set of each NIP-77 session in it; each `Assign::History`
//! becomes `Handle::history`.
//!
//! A window opens only when its ids fit the memory that the map has left (docs/spec/collect.md#dedupe-map, "The memory
//! left"), and a session starts only when its lists fit theirs. `memory::Account` counts both, also what history brings
//! into a window later; while it holds (`memory::Guard`), a step closes every window. The plan knows no density
//! before a range is read, so it opens the whole free range, `Runner::measure` counts it and the part that
//! `plan::fit_around` gives opens; the plan runs again after each window that opens, as its sessions depend on the cut.
//!
//! The spot checks (docs/spec/collect.md#spot-checks) get their ids from `Checker`, on a task of its own: a session
//! that waits for them holds permits, and a step of the plan can load a window for minutes
//! (docs/spec/flow.md#idle-pools). A relay whose session failed its check is judged at the first step after the record
//! holds that end (`Runner::judge`): the rules "3 in a row" and "Depth limit" read every history end since its probe,
//! also those before a restart.
//!
//! The admission stage gives the runner the reports of its sessions (`admit::Toward`). A NEG session that
//! reconciled `ok` waits on its wanted ids: `fetch::Fetch` says which relay is asked for each, and `Handle::fetch`
//! asks it; its `unserved::Tally`, which the hub holds, gives its final row. The runner gives the hub the third failure
//! of each id, the stage each wanted id and each sighting. A session that a request that did not go out ends writes
//! `t_from = t_to`, `refused`, `no_credit` or `interrupted` by `Fetched.refused` and `Fetched.budget`. The runner
//! writes the final row through the stage, with the cursor move of its written window: the stage sends the move after
//! the row, so it commits in the epoch transaction that holds the row or a later one, never before. The `wanted` rows
//! of the bodies are not the runner's: the stage deletes them as the bodies come (`admit::Stage::came`). The plan reads
//! the cursor that the runner moved in RAM from the moment the row goes out, so no window is asked twice while its
//! epoch waits for its acknowledgement.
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
//! The sessions, the probes and the body requests share the history pool. `Runner::ways` says, before each choice of
//! one of them, which relays can get work and how many places are free: a relay whose work would wait for a new
//! connection of the hour gets none, and a relay with bodies to serve keeps its socket for one visit
//! (docs/spec/collect.md#limits, "History sockets").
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
//! The recent window of each relay is asked again (`scheduler::revisit`; docs/spec/collect.md#recent-walk): each step
//! starts the revisits that are due before the sessions of history, as their relays get no other one meanwhile. A
//! revisit runs in no window of the plan: the map holds the ids that arrived in the last 48 h, and its months are hot at
//! all times. On a task of its own a NIP-77 revisit first gets its local set, and a daily walk the `COUNT` of its relay;
//! then its session starts (`Runner::prepared`).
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
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::RelayState;
use bigbrotr_core::permit::Credit;
use bigbrotr_core::session::Status;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{Class, EventId, Kind, Method, RelayId, SessionId, Window, refusal};
use bigbrotr_net::actor::status::{Outcome, Socket};
use bigbrotr_net::actor::{self, Ids, LocalSet, Report, SessionEnd, Stop, Stored};
use bigbrotr_net::addr::{LIVE_SOCKETS, Reach, Table};
use bigbrotr_net::probe::{End as StepEnd, Probed, Step};
use bigbrotr_store::Store;
use bigbrotr_store::coverage::{Cut, Held, HistoryEnd, Revisited};
use bigbrotr_store::dedupe::{self, WindowId};
use bigbrotr_store::disk::{self, PartitionSize};
use bigbrotr_store::governor::Neg;
use bigbrotr_store::pg;
use bigbrotr_store::pg::rows::wanted;
use bigbrotr_store::writer::{Change, CursorMove, Hot, Stream, WantedKeys};
use prometheus_client::metrics::counter::Counter;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::MissedTickBehavior;

use super::admit::{Hub, SharedMap, SpotCheck, Toward};
use super::flow::{Acting, Actors, Shares, read_actors};
use super::memory::{self, Charge, ENTRY, Lists};
use super::relays::{self, Candidate, Placement, Reason, Sockets, Standing};
use super::rows::Board;
use super::scheduler::fetch::{self, Fetch, Request, Wanted};
use super::scheduler::ladder::{self, Ladder};
use super::scheduler::plan::{self, Assign, Inputs};
use super::scheduler::registry;
use super::scheduler::revisit;
use super::scheduler::samples::{self, After, Known};
use super::scheduler::share;
use super::scheduler::unserved::{self, Sums};
use super::scheduler::ways::Ways;
use super::spot::{self, Sampled};
use super::stages;
use crate::config::{self, WantedRows};
use crate::date::{now_ms, unix_ms, unix_s};
use crate::metrics::{SpotKind, SpotResult};
use crate::probe;

/// The registry, the probe fields and the coverage are read, and the plan runs, this often
/// (docs/spec/collect.md#relays, start value).
pub(super) const READ_EVERY: Duration = Duration::from_secs(30);
/// The connections of the body fetch, and the most relays that the sweep serves at one time (docs/spec/collect.md#nip77).
const FETCH_SLOTS: usize = 16;
/// An id of a refetch loses its rows when none of its relays could be asked for this long
/// (docs/spec/collect.md#refetch, start value).
const REFETCH_WAIT: Duration = Duration::from_secs(3_600);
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
/// The rows of one page of the sweep: one request of 500 ids for each connection of the fetch
/// (docs/spec/collect.md#sweep).
const SWEEP_PAGE: usize = FETCH_SLOTS * fetch::IDS_PER_REQUEST;
/// The open rows of one relay in the sweep, at most: four requests. Its pages are read for it once it has half of them
/// or fewer, so it always has its next request ready, and a page brings a relay with many rows two requests.
const SWEEP_ROOM: usize = 4 * fetch::IDS_PER_REQUEST;
/// The open rows of the sweep, at most, for its RAM: the room of each relay that it serves at one time, and a page for
/// the relays whose request waits.
const SWEEP_ROWS: usize = FETCH_SLOTS * SWEEP_ROOM + SWEEP_PAGE;
/// The pages that the sweep reads at most at one call, so the runner waits for at most this many reads: a pass goes on
/// past the rows that it leaves, and does not wait 30 s for each page of them.
const SWEEP_READS: usize = 16;
/// After a pass that gave the fetch no id, or of which none went out, the next pass starts this long after its end
/// (docs/spec/collect.md#sweep): the rows that every pass leaves (relays with a running NEG session, no actor or a host
/// pause) and the rows of a relay that takes no request (a failed dial) are not read again at each step.
const SWEEP_REST: Duration = Duration::from_secs(600);
/// A body request whose relay needs this long for its answer is late (docs/spec/collect.md#slow-request): twice the
/// silence that ends a request.
pub(super) const REQUEST_SLOW: Duration = Duration::from_secs(60);
/// NIP-77 sessions in a row that end `interrupted` by the relay: the relay is probed again
/// (docs/spec/collect.md#class).
const NEG_ERRORS: u32 = 3;
/// The probes that read the ids of their step 4 at once. The read of a relay with no sighting goes through all of
/// `sightings` below its `until` (`Store::newest_id`), and the first step probes every relay that has no class yet.
const PROBE_READS: usize = 4;
/// The revisits that read their local set at once: each read goes through every sighting of its window.
const REVISIT_READS: usize = 4;
/// Up to this many ids that a session named in its window, one read gives the ids held elsewhere of the whole window:
/// it holds that many more than a sample, about 1 MB.
const POOL_NAMED: usize = 20_000;

/// The addresses of a relay with no live place on any of them are looked up again after this long (start value): a
/// relay can move to another address.
const LOOK_AGAIN: Duration = Duration::from_secs(3_600);
/// The session of no actor: `Runner::end_actor` asks its samples for the echo alone.
const NO_SESSION: SessionId = SessionId(u64::MAX);

/// Starts an actor: with a live part from what collect stored of the relay, or with none (`None`), for a relay in
/// socket state `revisit`.
pub(super) type Spawn = Box<dyn Fn(RelayId, RelayUrl, Option<Stored>) -> Acting + Send + Sync>;

/// The addresses that a dial of the relay would try now; none when the lookup fails.
pub(super) type Lookup =
    Arc<dyn Fn(RelayUrl) -> Pin<Box<dyn Future<Output = Vec<IpAddr>> + Send>> + Send + Sync>;

/// The clock of the plan, the ladder and the probes, read once at each step: the wall clock in the role. The rows
/// keep the wall clock.
pub(super) type Clock = Arc<dyn Fn() -> SystemTime + Send + Sync>;

/// What the runner reads beside the store: the relays of `[collect] relays`, the networks, the sockets, `since` and
/// provenance, and how often it reads and plans, on which clock.
#[derive(Clone)]
pub(super) struct Setup {
    /// `None`: `"discovered"`, every relay of the registry.
    pub(super) listed: Option<BTreeSet<String>>,
    pub(super) networks: Vec<Network>,
    /// The line of each URL in the seed list, for the order of the live places.
    pub(super) seeds: Arc<HashMap<String, usize>>,
    pub(super) sockets: Sockets,
    /// `since` as a `created_at`; `None`: `"none"`, history asks nothing.
    pub(super) since: Option<u64>,
    pub(super) provenance: bool,
    /// The kinds of the history sessions when they are listed (`core::policy::Kinds::history`), `None` for every kind: a
    /// NIP-77 session asks only them (docs/spec/config.md#filters), so its local set holds only them, else each local
    /// id of another kind would be a `have` id.
    pub(super) kinds: Option<Arc<[Kind]>>,
    /// `READ_EVERY` in the role.
    pub(super) every: Duration,
    /// `VISIT` in the role: the most time of a turn of the sweep.
    pub(super) visit: Duration,
    /// `REQUEST_SLOW` in the role.
    pub(super) slow: Duration,
    pub(super) clock: Clock,
    pub(super) room: Room,
    pub(super) wanted: WantedRows,
}

impl Setup {
    /// The URL of the registry row `url` when collect reads its relay: in the list, or any with `"discovered"`, and in
    /// the networks of the file.
    pub(super) fn reads(&self, url: &str) -> Option<RelayUrl> {
        canonical(url).ok().filter(|u| {
            let listed = self.listed.as_ref();
            listed.is_none_or(|l| l.contains(u.as_str())) && self.networks.contains(&u.network())
        })
    }
}

/// What collect may hold for its ids, in bytes: the rows of the dedupe map and of history in the collector share
/// (docs/spec/flow.md#permits, "How the collector share is split").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Room {
    /// The entries of the ids of the last 48 h of arrival.
    pub(super) arrival: u64,
    /// Half of what is left, for the open windows.
    pub(super) windows: u64,
    /// The other half, for the lists of the sessions (`memory::Account`).
    pub(super) sessions: u64,
}

impl Room {
    pub(super) fn of(share: &config::Collect) -> Room {
        let left = share
            .rest
            .saturating_sub(share.live_bytes)
            .saturating_sub(share.history_cap)
            .saturating_sub(share.cold_total)
            // The need and have ids of the reconciliations, which the actors keep (docs/spec/flow.md#history-memory).
            .saturating_sub(share.rest / 8);
        Room {
            arrival: share.map_bytes,
            windows: left - left / 2,
            sessions: left / 2,
        }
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
    pub(super) lookup: Lookup,
    pub(super) shares: Shares,
    pub(super) ids: Arc<dyn Ids>,
    pub(super) map: SharedMap,
    /// The history credit of the pool: at 0 the plan starts no session, and the sweep reads no page.
    pub(super) credit: Credit,
    pub(super) table: Table,
    /// `bb_collect_unserved_ids_total`.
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
    /// The pass that runs reads on for each of these relays that has room; and while a turn is free: at a plan step,
    /// and, with `looks`, at any call, as relays waited for their turn when it began.
    reads: BTreeSet<RelayId>,
    looks: bool,
    /// The relays with a turn of which this pass left rows, or the last one with none running: they had no room for
    /// them, or their turn began after its first page. Another pass follows for them.
    again: BTreeSet<RelayId>,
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
    /// The relays that the sweep serves now, with the plan step of the start of their turn, each on a place of the
    /// history pool: the pages give the fetch the rows of these alone, so one connection brings all bodies of its relay
    /// that a turn has time for, and not the few that a page has of it.
    serves: BTreeMap<RelayId, SystemTime>,
    /// The relays that had their turn in this round, those of `serves` too: a round gives each relay one.
    turns: BTreeSet<RelayId>,
    /// The pages of this pass have rows of relays that wait for their turn: another pass of the round follows.
    later: bool,
    /// So many of them found no place in the pool at the last page: the plan leaves them these at its next step.
    lacks: usize,
    /// The session of each relay under which the fetch asks the ids of a refetch (`Hub::refetch`).
    refetches: HashMap<RelayId, SessionId>,
    /// The ids of a refetch none of whose relays could be asked at the last step with credit, each with the value of
    /// `credited` at the first such step.
    unasked: HashMap<EventId, Duration>,
    /// How long the plan has had credit, step by step, and the time of the last step when it had some: at credit 0
    /// nothing is asked, so that time is no wait for a relay.
    credited: Duration,
    credit_at: Option<SystemTime>,
}

impl Sweep {
    /// The time with credit up to the plan step at `now`, which has credit or not.
    fn credited(&mut self, now: SystemTime, credit: bool) -> Duration {
        if let Some(at) = self.credit_at {
            self.credited += now.duration_since(at).unwrap_or_default();
        }
        self.credit_at = credit.then_some(now);
        self.credited
    }

    /// A pass starts before the first row.
    fn begin(&mut self, looks: bool) {
        self.at = Some(None);
        self.reads = std::mem::take(&mut self.again);
        self.looks = looks;
        self.later = false;
    }

    /// The turn of `relay` ends: the rows that it leaves get the next round.
    fn end_turn(&mut self, relay: RelayId) {
        self.serves.remove(&relay);
        self.reads.remove(&relay);
        self.again.remove(&relay);
    }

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
    /// The method that it asks by: `Paged` also for the `refused_size` window of a NIP-77 relay.
    class: Class,
    /// The class of the relay when it began.
    of: Class,
    /// The asked window.
    window: Window,
    /// The bodies that came for this session.
    came: u64,
    /// The end the actor reported, once it did: the session then waits on its wanted ids, since `waits_ms`.
    ended: Option<SessionEnd>,
    waits_ms: i64,
    /// What it takes at its start: `memory::WALK`, or `memory::FIRST` with its local set until its actor ends.
    charge: Charge,
    /// A request of its own relay did not go out, or its actor reported its end `interrupted`.
    own_close: bool,
    /// The registry or the stop of collect ended it.
    stopped: bool,
    /// The delete of the void rows of a NEG session that failed a check: `ended` holds its end until the delete is
    /// done.
    delete: Option<JoinHandle<()>>,
    /// The session is a revisit, in no window of the plan.
    revisit: Option<Revisit>,
}

/// A revisit from its start to its end.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Revisit {
    /// What it is to cover: with its session on a part of it, the rest is asked next.
    window: Window,
    /// The plan clock at its start.
    at: u64,
    /// The host of a daily walk, one of which runs there at a time.
    walks: Option<String>,
    /// The requests that its host has left for a daily walk.
    pages: u64,
}

/// What a revisit gets before its session starts.
enum Ready {
    /// The newest part of its window whose ids fit, with the local set of the relay there.
    Set(Window, Vec<(u64, EventId)>),
    /// The `COUNT` of its relay, `None` for no count.
    Count(Option<u64>),
    /// Nothing: the store did not read the set, or no `COUNT` went out (`net::actor::Handle::count`).
    Nothing,
}

/// A relay whose dial found no live place on any of its addresses.
#[derive(Default)]
struct Full {
    addresses: Vec<IpAddr>,
    /// The last lookup of the addresses, on the plan clock; `None`: none has ended.
    looked: Option<SystemTime>,
    looking: bool,
}

/// An actor that the runner stopped and that has not ended yet: the relay gets no other one before.
#[derive(Default)]
struct Ending {
    /// The actor that the last read of the registry wants then: its URL, and whether it has a live part.
    next: Option<(RelayUrl, bool)>,
}

/// An open body request.
struct Asked {
    /// Without the ids that came before it was late.
    req: Request,
    /// What the last plan step saw of its answer.
    seen: Option<Seen>,
    /// `Fetch` gave its ids back (`Runner::slow_requests`).
    late: bool,
}

/// How long a relay answers a body request.
struct Seen {
    at: SystemTime,
    /// The UTC day, and the bytes that the relay sent in it on its history socket.
    bytes: (i64, u64),
    /// The plan steps with bytes, together.
    answers: Duration,
}

impl Asked {
    /// The step at `now`, when the relay has sent `bytes`: how long it answers so far. A request waits in its actor for
    /// a permit, for the bandwidth budget and for the ceiling of the host; no byte comes in these waits, which are not
    /// the relay's, so the time of a step with no byte does not count.
    fn answers(&mut self, now: SystemTime, bytes: (i64, u64)) -> Duration {
        let seen = self.seen.get_or_insert(Seen {
            at: now,
            bytes,
            answers: Duration::ZERO,
        });
        if seen.bytes != bytes {
            seen.answers += now.duration_since(seen.at).unwrap_or_default();
        }
        (seen.at, seen.bytes) = (now, bytes);
        seen.answers
    }
}

pub(super) struct Runner {
    parts: Parts,
    setup: Setup,
    /// The relays that collect reads, and why each of them without a live place has none, at the last read of the
    /// registry.
    placed: Placement,
    /// The first read of the registry has started its actors, which "collect starts" counts: from now on the start of
    /// an actor is a change, with a line of its own.
    started: bool,
    full: HashMap<RelayId, Full>,
    ending: HashMap<RelayId, Ending>,
    ended_tx: mpsc::UnboundedSender<RelayId>,
    ended_rx: mpsc::UnboundedReceiver<RelayId>,
    looked_tx: mpsc::UnboundedSender<(RelayId, Vec<IpAddr>)>,
    looked_rx: mpsc::UnboundedReceiver<(RelayId, Vec<IpAddr>)>,
    windows: Vec<Win>,
    /// The needed seconds where no window opened, so that no step reads and logs them again.
    waits: BTreeMap<u64, Wait>,
    /// The plan clock when a range was last cut (`plan::floor`).
    cut: u64,
    /// The methods whose sessions found no memory at the last step.
    lacks: HashSet<Class>,
    runs: BTreeMap<SessionId, Run>,
    fetch: Fetch,
    /// The open body request of each relay.
    asked: HashMap<RelayId, Asked>,
    /// The `wanted` rows of every relay were counted once.
    counted: bool,
    ladder: Ladder,
    neg_errors: HashMap<RelayId, u32>,
    probing: HashSet<RelayId>,
    /// The relays that wait for their probe, the ones with the fewest failed probes in a row first: a probe takes a
    /// socket of the history pool.
    unprobed: BTreeSet<(u32, RelayId)>,
    /// The failed probes in a row of each relay, with their wait. Not `ladder`: a probe covers no window, so it ends no
    /// run of failed sessions, and a run of failed sessions does not hold the probe that NIP-77 errors ask for.
    unreached: Ladder,
    /// The relays with a history session that ended `violation` or `inconsistent`, with its end in Unix seconds, until
    /// `judge` has read it back.
    failed: BTreeMap<RelayId, u64>,
    /// Held by each read of the ids of step 4 of a probe.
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
    /// Those of its cut NIP-77 sessions, as `written`, by the reads of `above`.
    cuts: HashMap<RelayId, Vec<Cut>>,
    served: BTreeMap<RelayId, u64>,
    /// The relays that walk no history at the last read of the registry (`plan::walked_by_reference`).
    walked: HashSet<RelayId>,
    /// The relays that collect reads by the last read of the registry; `None` before the first.
    collected: Option<HashSet<RelayId>>,
    /// The revisits whose session has not started: they wait for their local set or their `COUNT`.
    revisits: HashMap<RelayId, Revisit>,
    revisit_reads: Arc<Semaphore>,
    ready_tx: mpsc::UnboundedSender<(RelayId, Revisit, Ready, Charge)>,
    ready_rx: mpsc::UnboundedReceiver<(RelayId, Revisit, Ready, Charge)>,
    /// The last revisit of each relay that had one in the last 48 h: of the record at the first step, then as each ends;
    /// `None` before that step.
    revisited: Option<BTreeMap<RelayId, Revisited>>,
    walks: revisit::Walks,
    /// The relays of the last line about cut daily walks.
    cut_walks: usize,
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
        let (ended_tx, ended_rx) = mpsc::unbounded_channel();
        let (looked_tx, looked_rx) = mpsc::unbounded_channel();
        let (ready_tx, ready_rx) = mpsc::unbounded_channel();
        Runner {
            parts,
            setup,
            placed: Placement::default(),
            started: false,
            full: HashMap::new(),
            ending: HashMap::new(),
            ended_tx,
            ended_rx,
            looked_tx,
            looked_rx,
            windows: Vec::new(),
            waits: BTreeMap::new(),
            cut: 0,
            lacks: HashSet::new(),
            runs: BTreeMap::new(),
            fetch: Fetch::default(),
            asked: HashMap::new(),
            counted: false,
            ladder: Ladder::default(),
            neg_errors: HashMap::new(),
            probing: HashSet::new(),
            unprobed: BTreeSet::new(),
            unreached: Ladder::default(),
            failed: BTreeMap::new(),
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
            cuts: HashMap::new(),
            served: BTreeMap::new(),
            walked: HashSet::new(),
            collected: None,
            revisits: HashMap::new(),
            revisit_reads: Arc::new(Semaphore::new(REVISIT_READS)),
            ready_tx,
            ready_rx,
            revisited: None,
            walks: revisit::Walks::default(),
            cut_walks: 0,
            ready: Vec::new(),
            sweep: Sweep::default(),
            now: UNIX_EPOCH,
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
            whole: POOL_NAMED,
            store: Arc::clone(&self.parts.store),
            hub: self.parts.hub.clone(),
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
                Some((relay, revisit, ready, charge)) = self.ready_rx.recv() => {
                    self.prepared(relay, revisit, ready, charge).await;
                }
                Some(relay) = self.ended_rx.recv() => self.actor_ended(relay).await,
                Some((relay, addresses)) = self.looked_rx.recv() => self.looked(relay, addresses),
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
            self.end_wait(session, Status::Interrupted, at).await;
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
        // Before the reads of this step: one that fails must not keep the memory.
        if self.parts.hub.account().held() {
            self.give_up().await;
        }
        let at = now_ms();
        if let Err(e) = self.registry(at).await {
            tracing::warn!(error = %e, "registry not read; the actors stay until the next read");
        }
        let mut probes = match self.probes(now).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "probe fields not read; no history in this step");
                return;
            }
        };
        self.judge(&mut probes).await;
        // Before the plan gives a relay that is free now its next session.
        if self.fetch.look_again() {
            self.pump();
        }
        if let Err(e) = self.settle().await {
            tracing::warn!(error = %e, "a history window is not proven; each new event of it takes a read");
        }
        if let Some(since) = self.setup.since {
            if let Err(e) = self.plan(now, since, &probes).await {
                tracing::warn!(error = %e, "the plan did not run in this step");
            }
            // After the plan: a relay whose NEG session starts now keeps its rows for it.
            let sweep = &mut self.sweep;
            if sweep.at.is_none()
                && !sweep.later
                && (sweep.left || (sweep.gave && sweep.sent) || sweep.rest.is_none_or(|t| now >= t))
            {
                sweep.begin(false);
                (sweep.gave, sweep.sent, sweep.left) = (false, false, false);
                sweep.turns = sweep.serves.keys().copied().collect();
            }
            self.slow_requests();
            self.sweep(true).await;
        }
        self.refetch().await;
        self.pump();
        self.drain().await;
    }

    /// A body request is late when its relay answers it for `Setup::slow`, and when its dial waits for the next hour:
    /// the ids that did not come are free for other relays, with no attempt counted, and the turn of its relay in the
    /// sweep ends. Its relay gets nothing more until it ends, and a body that still comes on it counts as any other
    /// (docs/spec/collect.md#slow-request).
    fn slow_requests(&mut self) {
        let open = self.asked.iter().filter(|(_, a)| !a.late);
        let open: Vec<RelayId> = open.map(|(r, _)| *r).collect();
        for relay in open {
            let status = read_actors(&self.parts.actors)
                .get(&relay)
                .map(|a| a.status());
            let Some(status) = status else {
                continue;
            };
            let waits = matches!(self.reach(relay), Some((Reach::Wait, _)));
            let Some(asked) = self.asked.get_mut(&relay) else {
                continue;
            };
            let answers = asked.answers(self.now, (status.day, status.served_today));
            if !waits && answers < self.setup.slow {
                continue;
            }
            asked.late = true;
            // A copy that waits for the dedupe read is in no map yet. The store holds every id of a refetch.
            let leaving = self.parts.hub.leaving(&asked.req.ids);
            let stored = self.parts.hub.refetches(asked.req.session);
            let came: HashSet<EventId> = {
                let map = super::admit::read_map(&self.parts.map);
                let here = |id: &mut EventId| {
                    leaving.contains(id)
                        || (!stored && map.known_id(id).is_some())
                        || map.skipped(id)
                };
                asked.req.ids.extract_if(.., here).collect()
            };
            let n = u64::try_from(came.len()).unwrap_or(u64::MAX);
            tracing::debug!(
                relay_id = asked.req.relay.0,
                came = n,
                left = asked.req.ids.len(),
                "body request late"
            );
            self.parts.tally.fetched(now_ms(), n);
            if let Some(run) = self.runs.get_mut(&asked.req.session) {
                run.came = run.came.saturating_add(n);
            }
            // It went out: no reason for a rest of the sweep.
            self.sweep.sent |= !waits;
            self.fetch.late(asked.req.no, &came);
        }
    }

    /// Whether the open request to `relay` is of a NIP-77 session of `relay`: it holds the place of that session.
    fn of_its_own(&self, relay: RelayId) -> bool {
        let asked = self.asked.get(&relay);
        let run = asked.and_then(|a| self.runs.get(&a.req.session));
        run.is_some_and(|r| r.relay == relay)
    }

    /// The places of the history pool that late requests hold, but those that a session has with its own relay.
    fn late(&self) -> usize {
        let holds = |r: RelayId| !matches!(self.reach(r), Some((Reach::Wait, _)));
        let late = self.asked.iter().filter(|(_, a)| a.late);
        late.filter(|(r, _)| !self.of_its_own(**r) && holds(**r))
            .count()
    }

    /// How many of the connections of the fetch, or of the turns of the sweep, there are beside the late requests, which
    /// hold places of the history pool too: with them at most `places`. As many late requests as a quarter of the pool
    /// take no connection and no turn from other relays, each one more takes one.
    fn beside_late(&self, places: usize) -> usize {
        let late = self.late();
        let over = late.saturating_sub(self.history_pool() / 4);
        let most = FETCH_SLOTS.saturating_sub(over);
        most.min(places.saturating_sub(late))
    }

    fn half_pool(&self) -> usize {
        self.history_pool().div_ceil(2)
    }

    /// One read of the registry (docs/spec/collect.md#relays): stops the actor of each relay that is not collected any
    /// more, gives the live places, and starts an actor for each relay that has none. A relay whose place changes gets
    /// its new actor once the one before has ended (`actor_ended`). Finds the relays that walk no history (`walked`).
    async fn registry(&mut self, at: i64) -> Result<(), bigbrotr_store::Error> {
        let rows = self.parts.store.relay_endpoints().await?;
        self.walked = match self.setup.listed {
            Some(_) => HashSet::new(),
            None => plan::walked_by_reference(&rows),
        };
        let mut states = Vec::with_capacity(rows.len());
        let mut collected = BTreeMap::new();
        let mut barred = BTreeSet::new();
        for pg::RelayEndpoint { relay: r, .. } in &rows {
            let state = match r.state {
                pg::State::Active => RelayState::Active,
                pg::State::Dormant => RelayState::Dormant,
                pg::State::Alias => RelayState::Alias,
                pg::State::Blocked => RelayState::Blocked,
            };
            let url = self.setup.reads(&r.url);
            // A relay out of the list or of the networks is not collected, whatever its state; nor is one that the 403
            // rule holds, while it has no open socket (docs/spec/collect.md#backoff, rule 7).
            let (state, url) = match url {
                Some(url) if state == RelayState::Active => {
                    if self.parts.board.bars(&url) && !self.reads(r.id) {
                        barred.insert(r.id);
                        (RelayState::Blocked, None)
                    } else {
                        (state, Some(url))
                    }
                }
                Some(_) => (state, None),
                None => (RelayState::Blocked, None),
            };
            states.push((r.id, state));
            if let Some(url) = url {
                collected.insert(r.id, (url, r.host));
            }
        }
        self.parts.board.out(barred);
        let running: Vec<registry::Actor> = read_actors(&self.parts.actors)
            .keys()
            .map(|&relay| self.actor(relay))
            .collect();
        let at = u64::try_from(at).unwrap_or(0);
        for stop in registry::stops(&running, &states, at) {
            tracing::debug!(
                relay_id = stop.relay.0,
                "relay not collected any more: its actor stops"
            );
            self.stop_relay(stop).await;
        }
        // Not a relay that the 403 rule holds: no body is asked of it, so its rows would only hold the room of the others.
        self.collected = Some(collected.keys().copied().collect());
        // No place and no actor before the delete of its rows ends (`Sweep::delete`).
        if self.sweep.deleting() {
            collected.retain(|relay, _| !self.sweep.deletes.contains(relay));
        }
        for e in self.ending.values_mut() {
            e.next = None;
        }
        self.full.retain(|r, _| collected.contains_key(r));
        let placed = self.place(&collected);
        self.say(&placed);
        let mut start = Vec::new();
        for (relay, (url, host)) in collected {
            // The URL first: a refusal of the new actor finds the host of its pause.
            self.parts.board.add(relay, url.clone(), host);
            let live = placed.live.contains(&relay);
            let has_live = read_actors(&self.parts.actors)
                .get(&relay)
                .map(Acting::has_live);
            match has_live {
                Some(has) if has == live => continue,
                Some(_) => {
                    let registry::Actor { relay, sessions } = self.actor(relay);
                    self.stop_relay(registry::Stop {
                        relay,
                        interrupted: sessions,
                        at,
                    })
                    .await;
                }
                None => {}
            }
            match self.ending.get_mut(&relay) {
                Some(e) => e.next = Some((url, live)),
                None => start.push((relay, url, live)),
            }
        }
        self.parts.board.revisit(&placed.revisit);
        self.placed = placed;
        self.parts.table.history_pool(self.history_pool());
        self.start_actors(start).await?;
        self.started = true;
        let placed = &self.placed;
        for ladder in [&mut self.ladder, &mut self.unreached] {
            ladder.retain(|r| placed.live.contains(&r) || placed.revisit.contains_key(&r));
        }
        Ok(())
    }

    /// The running actor of `relay` with the sessions of the runner on it.
    fn actor(&self, relay: RelayId) -> registry::Actor {
        registry::Actor {
            relay,
            sessions: self
                .runs
                .iter()
                .filter(|(_, r)| r.relay == relay)
                .map(|(s, _)| *s)
                .collect(),
        }
    }

    /// Whether a socket of the actor of `relay` is open and in use: its live socket, or its history socket in a
    /// session.
    fn reads(&self, relay: RelayId) -> bool {
        read_actors(&self.parts.actors)
            .get(&relay)
            .is_some_and(|a| a.status().socket == Socket::Connected)
            || self
                .runs
                .values()
                .any(|r| r.relay == relay && r.ended.is_none())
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
                        .filter(|ip| self.parts.table.cdn(*ip).is_none()),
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
                seed: self.setup.seeds.get(url.as_str()).copied(),
            });
        }
        let budget = self.setup.sockets.split(candidates.len()).live;
        let placed = relays::place(&candidates, budget, LIVE_SOCKETS);
        self.full.retain(|r, _| !placed.live.contains(r));
        placed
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
        let (lookup, tx) = ((self.parts.lookup)(url.clone()), self.looked_tx.clone());
        tokio::spawn(async move {
            let _ = tx.send((relay, lookup.await));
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
        for why in [Reason::LiveBudget, Reason::AddressCap] {
            let relays = count(placed, why);
            if relays != count(&self.placed, why) {
                tracing::info!(
                    relays,
                    reason = why.as_str(),
                    live = placed.live.len(),
                    "relays with no live socket: history and the daily revisit read them"
                );
            }
        }
    }

    /// Starts the actor of each of `new`, with a live part or without. The live part starts from the start of the
    /// relay's gap: the one that its last actor of this run reported, else its live `pos`
    /// (docs/spec/collect.md#live, "Recovery after a gap"); and with the flag of its last probe: a relay flagged
    /// `broad filters refused` gets no live subscription until a probe clears it (docs/spec/collect.md#class).
    async fn start_actors(
        &mut self,
        new: Vec<(RelayId, RelayUrl, bool)>,
    ) -> Result<(), bigbrotr_store::Error> {
        if new.is_empty() {
            return Ok(());
        }
        let ids: Vec<RelayId> = new.iter().map(|(relay, ..)| *relay).collect();
        let flagged: HashSet<RelayId> = self
            .parts
            .store
            .probes(&ids)
            .await?
            .into_iter()
            .filter(|p| p.probe.broad_filters_refused == Some(true))
            .map(|p| p.relay)
            .collect();
        for (relay, url, live) in new {
            let stored = if live {
                let gap_from_ms = match self.parts.board.gap_of(relay) {
                    Some(from) => from,
                    None => self.parts.store.cursor(relay, Stream::Live).await?,
                };
                self.parts.board.gap(relay, gap_from_ms);
                Some(Stored {
                    gap_from_ms,
                    broad_filters_refused: flagged.contains(&relay),
                })
            } else {
                None
            };
            if self.started {
                tracing::debug!(relay_id = relay.0, live, "relay active: its actor starts");
            }
            let actor = (self.parts.spawn)(relay, url, stored);
            self.parts
                .actors
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(relay, actor);
        }
        Ok(())
    }

    /// The stopped actor of `relay` has ended, and the stage has taken its reports: the actor that the last read of the
    /// registry wants starts. An error leaves the relay without one until the next read. The sessions that waited in the
    /// queue of the actor went with it, unasked: they have no row and no end to come. The end of one that it began can
    /// still wait in the stage.
    async fn actor_ended(&mut self, relay: RelayId) {
        let hub = &self.parts.hub;
        self.runs.retain(|session, run| {
            let lost = run.relay == relay && hub.queued(*session);
            if lost {
                hub.end(*session, Vec::new());
            }
            !lost
        });
        let Some(Ending {
            next: Some((url, live)),
        }) = self.ending.remove(&relay)
        else {
            return;
        };
        if let Err(e) = self.start_actors(vec![(relay, url, live)]).await {
            tracing::warn!(error = %e, relay_id = relay.0, "actor not started; the next read of the registry starts it");
        }
    }

    /// The actor of `stop` stops, and its open sessions end `interrupted` at the instant read.
    async fn stop_relay(&mut self, stop: registry::Stop) {
        let handle = self
            .parts
            .actors
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&stop.relay);
        self.fetch.stop_relay(stop.relay);
        self.asked.remove(&stop.relay);
        self.probing.remove(&stop.relay);
        self.revisits.remove(&stop.relay);
        self.unprobed.retain(|(_, r)| *r != stop.relay);
        let at = i64::try_from(stop.at).unwrap_or(i64::MAX);
        for session in stop.interrupted {
            let Some(run) = self.runs.get_mut(&session) else {
                continue;
            };
            run.stopped = true;
            // A session that the actor ended waits on its wanted ids here: it ends now. Any other ends in the actor,
            // at the same instant, by its stop.
            if run.ended.is_some() {
                self.end_wait(session, Status::Interrupted, at).await;
            }
        }
        for w in &mut self.windows {
            w.relays.remove(&stop.relay);
        }
        if let Some(h) = handle {
            self.end_actor(stop.relay, h);
        }
    }

    /// Stops `actor` and waits for its end on a task of its own, then for the stage: the stage drops the reply of a
    /// session that it does not know, in the order of the reports, so it has taken every report of the actor by then,
    /// also the start of the gap that the next actor of the relay starts from.
    fn end_actor(&mut self, relay: RelayId, actor: Acting) {
        actor.stop(Stop::Removed);
        self.ending.entry(relay).or_default();
        let (board, stage, ended) = (
            self.parts.board.clone(),
            self.parts.stage.clone(),
            self.ended_tx.clone(),
        );
        tokio::spawn(async move {
            board.ended(relay, actor.join().await);
            let (reply, echo) = oneshot::channel();
            let session = NO_SESSION;
            let window = second(0);
            let samples = Report::Samples {
                session,
                window,
                reply,
            };
            if stage.send(samples).await.is_ok() {
                let _ = echo.await;
            }
            let _ = ended.send(relay);
        });
    }

    /// How history can reach `relay` now, with its host; `None`: it has no actor.
    fn reach(&self, relay: RelayId) -> Option<(Reach, String)> {
        if !read_actors(&self.parts.actors).contains_key(&relay) {
            return None;
        }
        let url = self.parts.board.url(relay)?;
        Some((self.parts.table.reach(&url), url.host().to_owned()))
    }

    /// The ways to `relays` now. The places in use are those of the relays with a session, a body request, a probe or a
    /// turn of the sweep, and of those with bodies to ask while their socket is in its visit: a socket that is open for
    /// a relay serves its bodies before another relay takes its place. Not in use is the socket of a relay whose work
    /// ended: it closes when other work needs its place (`Table::history_pool`).
    fn ways(&self, relays: impl IntoIterator<Item = RelayId>) -> Ways {
        let mut ways = Ways::new(self.history_pool());
        let works: BTreeSet<RelayId> = self
            .runs
            .values()
            .filter(|r| r.ended.is_none())
            .map(|r| r.relay)
            .chain(self.asked.keys().copied())
            .chain(self.probing.iter().copied())
            .chain(self.revisits.keys().copied())
            .chain(self.sweep.serves.keys().copied())
            .collect();
        for relay in works {
            if let Some((reach, host)) = self.reach(relay) {
                ways.works(relay, reach, &host);
            }
        }
        for relay in self.fetch.queues() {
            if let Some((Reach::Visit, host)) = self.reach(relay) {
                ways.works(relay, Reach::Visit, &host);
            }
        }
        for relay in self.running() {
            ways.runs(relay);
        }
        for relay in relays {
            if let Some((reach, host)) = self.reach(relay) {
                ways.add(relay, reach, &host);
            }
        }
        ways
    }

    /// The sockets of the history pool for the relays that collect reads now.
    fn history_pool(&self) -> usize {
        let relays = self.placed.live.len() + self.placed.revisit.len();
        self.setup.sockets.split(relays).history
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
            .map(|mut p| {
                // The tick of the relay status rows writes what `judge` found: until then the row has the old values.
                if let Some(after) = self.parts.board.judged_of(p.relay) {
                    apply(after, &mut p);
                }
                (p.relay, p)
            })
            .collect();
        self.unprobed.clear();
        for relay in relays {
            let p = probes.get(&relay);
            let old = p
                .and_then(|p| p.probe.probed_at)
                .is_none_or(|at| now.duration_since(at).is_ok_and(|d| d >= probe::AGAIN));
            let due = p.and_then(|p| p.probe.class).is_none()
                || old
                || self.neg_errors.get(&relay).copied().unwrap_or(0) >= NEG_ERRORS;
            if due && !self.probing.contains(&relay) {
                self.unprobed
                    .insert((self.unreached.failures(relay), relay));
            }
        }
        self.probe_next(now);
        Ok(probes)
    }

    /// The class and the depth limit of each relay with a failed session that the record holds now
    /// (docs/spec/collect.md#spot-checks, "What a failed check does"): a change goes to the tick of the relay status
    /// rows and into `probes`. A read that fails is read again at the next step.
    async fn judge(&mut self, probes: &mut BTreeMap<RelayId, pg::Probed>) {
        for (relay, ended) in self.failed.clone() {
            // A relay with no actor waits: its row keeps its class until the next one.
            let Some(p) = probes.get_mut(&relay) else {
                continue;
            };
            let (Some(class), Some(probed_at)) = (p.probe.class, p.probe.probed_at) else {
                self.failed.remove(&relay);
                continue;
            };
            // Every failed end since the probe is judged by the `ok` ones of the `RECENT_OK_S` before it.
            let since = probed_at - Duration::from_secs(samples::RECENT_OK_S);
            let ends = match self.parts.store.history_ends(relay, since).await {
                Ok(ends) => ends,
                Err(e) => {
                    tracing::warn!(error = %e, relay_id = relay.0, "history ends not read; read again at the next step");
                    continue;
                }
            };
            let failed = |e: &HistoryEnd| {
                e.ended >= ended && matches!(e.status, Status::Violation | Status::Inconsistent)
            };
            if !ends.iter().any(failed) {
                continue;
            }
            self.failed.remove(&relay);
            let before = After {
                class,
                depth_limit: p.depth_limit.and_then(|d| u64::try_from(d).ok()),
            };
            let after = samples::class_after(class, unix_s(probed_at), &ends);
            if after != before {
                tracing::debug!(
                    relay_id = relay.0,
                    class = ?after.class,
                    depth_limit = after.depth_limit,
                    "failed spot checks change what history asks until the next probe"
                );
                self.parts.board.judged(relay, after);
                apply(after, p);
            }
        }
    }

    /// Probes the relays that wait for it, as many as the history pool has free places. A relay that cannot be probed now
    /// leaves its turn to the next one, until the next read of the probes; so does one whose probe would wait for a new
    /// connection of the hour.
    fn probe_next(&mut self, now: SystemTime) {
        // At credit 0 no step of a probe goes out.
        if self.credit() == 0 {
            return;
        }
        let mut ways = self.ways(self.unprobed.iter().map(|(_, r)| *r));
        while ways.places() > 0
            && let Some((_, relay)) = self.unprobed.pop_first()
        {
            if self.may_probe(relay, now) && ways.take(relay) {
                self.probe(relay, now);
            }
        }
    }

    /// Whether a probe of `relay` goes out now (docs/spec/collect.md#class): not in the pause of its host, and, when
    /// its last new connection failed, not in the wait of its live part or of its failed probes. A relay that answered
    /// since is up, whatever waits.
    fn may_probe(&self, relay: RelayId, now: SystemTime) -> bool {
        let paused = |u| self.parts.table.paused(&u).is_some();
        if self.parts.board.url(relay).is_some_and(paused) {
            return false;
        }
        let Some(status) = read_actors(&self.parts.actors)
            .get(&relay)
            .map(Acting::status)
        else {
            return false;
        };
        let at_ms = u64::try_from(unix_ms(now)).unwrap_or(0);
        !(matches!(status.outcome, Some(Outcome::Failed(_)))
            && (status.socket == Socket::Backoff || self.unreached.waits(relay, at_ms)))
    }

    /// Probes `relay`, with the ids of `probe::step_ids` for step 4. A read of them that fails probes nothing: the
    /// next read of the probes tries again.
    fn probe(&mut self, relay: RelayId, now: SystemTime) {
        self.probing.insert(relay);
        let (store, actors) = (
            Arc::clone(&self.parts.store),
            Arc::clone(&self.parts.actors),
        );
        let (reads, tx) = (Arc::clone(&self.probe_reads), self.probed_tx.clone());
        let seed = self.spread.hash_one(relay.0);
        tokio::spawn(async move {
            let ids = {
                let _read = reads.acquire().await;
                probe::step_ids(&store, Some(relay), now, seed).await
            };
            let probed = match ids {
                Ok(ids) => {
                    // The actor of now: a registry change can have stopped the one of the step.
                    let result = read_actors(&actors).get(&relay).map(|h| h.probe(ids));
                    match result {
                        Some(r) => r.await.ok(),
                        None => None,
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, relay_id = relay.0, "ids of the probe not read; probed at the next read");
                    None
                }
            };
            let _ = tx.send((relay, probed));
        });
    }

    /// The probe of `relay` ended: a result goes to its status row; none is tried again at the next read (a refusal, a
    /// pause, no credit), or after the wait of the failure ladder when the relay was not reached.
    async fn probed(&mut self, relay: RelayId, probed: Option<Probed>) {
        self.probing.remove(&relay);
        let failed = read_actors(&self.parts.actors)
            .get(&relay)
            .is_some_and(|a| matches!(a.status().outcome, Some(Outcome::Failed(_))));
        let at_ms = u64::try_from(unix_ms(self.now)).unwrap_or(0);
        let (status, covered) = match probed {
            Some(_) => (Status::Ok, true),
            None => (Status::Interrupted, false),
        };
        let spread = self.spread(relay, at_ms);
        self.unreached.end(
            relay,
            ladder::End {
                at_ms,
                status,
                of: ladder::Of::Other,
                covered,
                own_close: failed,
                spread,
            },
        );
        self.probe_next(self.now);
        let Some(p) = probed else {
            return;
        };
        let now = self.now;
        let probe = probe::row(&p, now);
        if let Some(result) = broad_result(&p) {
            self.parts
                .board
                .spot(relay, now_ms(), SpotKind::Probe, result);
        }
        let written = {
            let _rows = self.parts.board.write().await;
            let written = self.parts.store.write_probe(relay, now, &probe).await;
            if written.is_ok() {
                self.parts.board.unjudged(relay);
            }
            written
        };
        match written {
            Ok(()) => {
                self.failed.remove(&relay);
                self.neg_errors.remove(&relay);
                tracing::debug!(relay_id = relay.0, class = ?p.probe.class, "relay probed");
            }
            Err(e) => {
                tracing::warn!(error = %e, relay_id = relay.0, "probe not written; probed again")
            }
        }
    }

    /// Counts the `wanted` rows of each NIP-77 relay, and of each other one that had rows at the last count: the rows
    /// of a relay with another class now, or with no actor, still take their part of the table. The first count is of
    /// every relay of the registry; from then on only the stage adds rows, and the board counts them.
    async fn count_wanted(
        &mut self,
        probes: &BTreeMap<RelayId, pg::Probed>,
    ) -> Result<(), bigbrotr_store::Error> {
        let nip77 = probes
            .iter()
            .filter(|(_, p)| p.probe.class == Some(Class::Nip77))
            .map(|(r, _)| *r);
        let mut relays: BTreeSet<RelayId> = nip77.collect();
        self.parts.board.wanted_only(&relays);
        relays.extend(self.parts.board.wanted_relays());
        if !self.counted {
            let all = self.parts.store.relays().await?;
            relays.extend(all.iter().map(|r| r.id));
        }
        for relay in relays {
            let rows = self.parts.store.wanted_count(relay).await?;
            self.parts.board.wanted(relay, rows);
        }
        self.counted = true;
        Ok(())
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
        let recent = clock.saturating_sub(revisit::RECENT_S);
        if self.revisited.is_none() {
            let since = UNIX_EPOCH + Duration::from_secs(recent);
            self.revisited = Some(self.parts.store.revisits(since).await?);
        }
        if let Some(revisited) = &mut self.revisited {
            revisited.retain(|_, r| r.started >= recent);
        }
        let actors: Vec<RelayId> = read_actors(&self.parts.actors).keys().copied().collect();
        let placed = |r: &RelayId| actors.contains(r) || self.ending.contains_key(r);
        self.written.retain(|r, _| placed(r));
        self.cuts.retain(|r, _| placed(r));
        self.recovered.retain(|r, _| placed(r));
        self.refused.retain(|r, _| placed(r));
        self.refused_low = actors
            .iter()
            .filter_map(|&r| Some((r, refused.get(&r)?.iter().map(|x| x.top).min()?)))
            .collect();
        let mut relays = Vec::new();
        // The relays that this step may give a session: none in its host pause, whose session would wait for a new
        // connection, in the wait of the ladder, probed, or with a late request, behind which a session would wait. While
        // the governor holds new NIP-77 sessions, the plan gives a NIP-77 relay only a walk that adds no `wanted` row
        // (`Inputs::nip77`; docs/spec/flow.md#neg).
        let mut asked = HashSet::new();
        let mut held_hosts = HashMap::new();
        let unloaded = self.unloaded();
        // Before the sweep of this step: the relays that found no place at the last one get theirs.
        let mut ways = self.ways(actors.iter().copied());
        ways.keep(self.sweep.lacks);
        self.count_wanted(probes).await?;
        let all = self.parts.board.wanted_all();
        for relay in actors {
            let Some(p) = probes.get(&relay) else {
                continue;
            };
            let Some(class) = p.probe.class else {
                continue;
            };
            let held = self
                .parts
                .board
                .url(relay)
                .filter(|u| !ways.can(relay) || self.parts.table.paused(u).is_some());
            if let Some(u) = &held {
                held_hosts.insert(relay, u.host().to_owned());
            } else if !(self.probing.contains(&relay)
                || unloaded.contains(&relay)
                || self.asked.get(&relay).is_some_and(|a| a.late)
                || self.ladder.waits(relay, u64::try_from(now_ms).unwrap_or(0)))
            {
                asked.insert(relay);
            }
            // A relay of class `live` has no history: only a daily walk, when it has no live socket.
            let history = class != Class::Live;
            let stored = if history {
                self.parts.store.cursor(relay, Stream::History).await?
            } else {
                None
            };
            let cursor = stored
                .and_then(|p| u64::try_from(p).ok())
                .into_iter()
                .chain(self.pos.get(&relay).copied())
                .min()
                // A failed window held the cursor back before a restart (`Ladder::failed_above`): a session covered
                // seconds that no live recovery asked, and moved nothing. The range goes up to the newest second
                // again, also when an older window was refused.
                .or_else(|| {
                    if !history {
                        return None;
                    }
                    let asked = recovered.get(&relay).map_or(&[][..], Vec::as_slice);
                    plan::newest_gap(covered.get(&relay)?, asked)
                        .map(|_| plan::newest(class, clock))
                });
            if let Some(c) = cursor {
                self.pos.insert(relay, c);
            }
            let rows = self.parts.board.wanted_rows(relay);
            relays.push(plan::Relay {
                id: relay,
                class,
                cursor,
                served: self.served.get(&relay).copied().unwrap_or(0),
                room: share::starts(self.setup.wanted, rows, all.saturating_sub(rows)),
                depth_limit: p.depth_limit.and_then(|d| u64::try_from(d).ok()),
                covered: covered.remove(&relay).unwrap_or_default(),
                broad_filters: p.probe.broad_filters_refused == Some(true),
                probed_at: p.probe.probed_at.map(unix_ms),
                refused: refused.remove(&relay).unwrap_or_default(),
                recovered: recovered.remove(&relay).unwrap_or_default(),
                walks_history: !self.walked.contains(&relay),
            });
        }
        let (relays, live): (Vec<_>, Vec<_>) =
            relays.into_iter().partition(|r| r.class != Class::Live);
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
            credit: self.credit(),
            ways,
            nip77: *self.parts.neg.borrow() == Neg::MayStart,
            memory: self.memory_left(),
            floor: plan::floor(self.room_of_windows(), self.cut, clock),
            density: Vec::new(),
        };
        // One function says what is left, for the plan and for `relays.history_done` (docs/spec/collect.md#history-asks).
        let left: BTreeMap<RelayId, Window> = inputs
            .relays
            .iter()
            .filter_map(|r| Some((r.id, plan::left(r, &inputs)?)))
            .collect();
        let holding = left
            .keys()
            .filter_map(|r| held_hosts.get(r).cloned())
            .collect();
        self.parts.tally.history(
            inputs.relays.iter().map(|r| r.id).collect(),
            left.keys().copied().collect(),
            holding,
        );
        self.revisit(&mut inputs, &live, &left, &mut asked);
        let mut relays = std::mem::take(&mut inputs.relays);
        relays.retain(|r| asked.contains(&r.id));
        for r in &mut relays {
            self.ladder
                .turn(r, &inputs, u64::try_from(now_ms).unwrap_or(0));
        }
        inputs.relays = relays;
        // The newest second that each relay needs which this step does not ask: in its revisit, or in a wait.
        let later: BTreeSet<u64> = left
            .iter()
            .filter(|(r, _)| !asked.contains(r))
            .map(|(_, gap)| gap.t_to - 1)
            .collect();
        let mut lacks = HashSet::new();
        for step in self.windows_of(&mut inputs, &later).await? {
            if let Assign::History {
                relay,
                window,
                class,
            } = step
                // The sets of the sessions come in the order of the plan: one that does not fit is not passed by a
                // smaller one, or a large relay would never have its turn. A walk takes the same bytes at each relay.
                && !lacks.contains(&class)
            {
                let of = inputs.relays.iter().find(|r| r.id == relay);
                let of = of.map_or(class, |r| r.class);
                if !self.start(relay, window, class, of).await? {
                    lacks.insert(class);
                }
            }
        }
        self.lacks = lacks;
        Ok(())
    }

    /// The credit of history: 0 in a hold of its memory, which `memory::Guard` says just before the credit follows.
    fn credit(&self) -> u64 {
        if self.parts.hub.account().held() {
            0
        } else {
            self.parts.credit.get()
        }
    }

    /// History gives its memory up (docs/spec/flow.md#history-memory): each session that only waits for its bodies ends
    /// now, `no_credit` or by what stopped it before, whatever request is in flight, as one slow answer can last for
    /// hours. The bodies of a request in flight are stored, but nobody counts them: their rows stay, and the sweep asks
    /// for these bodies once more. A session at work ends in its actor, at credit 0. The rows of the sweep that no
    /// request carries leave the fetch, for another pass. Every window closes, also one whose session still runs: the
    /// ids that all relays brought stay as long as their window.
    async fn give_up(&mut self) {
        let waits = |r: &Run| r.ended.is_some() && r.delete.is_none();
        let sessions: Vec<SessionId> = self
            .runs
            .iter()
            .filter(|(_, r)| waits(r))
            .map(|(s, _)| *s)
            .collect();
        for session in sessions {
            let end = self.fetch.quit(session, fetch::End::NoCredit);
            self.fetch_ended(session, end);
        }
        self.drain().await;
        for (relay, session) in &self.sweep.sessions {
            if self.fetch.open(*session) > 0 && self.sweep.serves.contains_key(relay) {
                self.sweep.again.insert(*relay);
            }
            self.fetch.give_back(*session);
        }
        for session in self.sweep.refetches.values() {
            self.fetch.give_back(*session);
        }
        let open = self.windows.iter().map(|w| Assign::Close(w.window));
        self.close(&open.collect::<Vec<_>>());
    }

    /// The relays with a session of history whose window a hold closed: it runs on, and its relay gets no other one before
    /// its end.
    fn unloaded(&self) -> BTreeSet<RelayId> {
        let loaded: BTreeSet<RelayId> = self
            .windows
            .iter()
            .flat_map(|w| w.relays.iter().copied())
            .collect();
        let runs = self.runs.values().filter(|r| r.revisit.is_none());
        let relays = runs.map(|r| r.relay);
        relays.filter(|r| !loaded.contains(r)).collect()
    }

    /// Ends the wait of each idle window that holds no second of `needed`: the plan closes it in this step, and not
    /// `plan::CLOSE_AFTER_S` after its last session.
    fn give_way(open: &mut [plan::Open], needed: &BTreeSet<u64>) {
        for o in open {
            if o.relays.is_empty() && !needed.iter().any(|&t| o.window.contains(t)) {
                o.idle_since = 0;
            }
        }
    }

    /// The steps of the plan on `inputs`, with its windows closed and opened: only the sessions are left to start.
    /// `later`: the newest second that each relay needs which this step does not ask.
    async fn windows_of(
        &mut self,
        inputs: &mut Inputs,
        later: &BTreeSet<u64>,
    ) -> Result<Vec<Assign>, bigbrotr_store::Error> {
        let mut on_disk = None;
        let needed: BTreeSet<u64> = inputs
            .relays
            .iter()
            .filter_map(|r| plan::left(r, inputs))
            .map(|gap| gap.t_to - 1)
            .collect();
        // A second that no relay needs any more leaves the list, so it holds one second for each relay at most.
        self.waits
            .retain(|t, _| needed.contains(t) || later.contains(t));
        loop {
            self.waits
                .retain(|_, w| w.holds(inputs.memory, inputs.floor));
            // A second that fits no window at all frees nothing by it.
            let room = self.room_of_windows();
            let waits = |(t, w): (&u64, &Wait)| needed.contains(t) && w.second <= room;
            if self.waits.iter().any(waits) {
                Runner::give_way(&mut inputs.open, &needed);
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
                inputs.floor = plan::floor(self.room_of_windows(), self.cut, inputs.clock);
                continue;
            }
            let wait = Wait {
                second: needs(second(newest)),
                range: needs(room),
            };
            let windows = self.room_of_windows();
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

    /// The entries of the map now.
    fn entries(&self) -> u64 {
        count(super::admit::read_map(&self.parts.map).len())
    }

    /// The bytes that the account leaves for another window (`memory::Account`), less the reads beside the open ones.
    fn memory_left(&self) -> u64 {
        let left = self.parts.hub.account().for_windows(self.entries());
        left.saturating_sub(self.beside())
    }

    /// What the windows may take now (`memory::Account::room_of_windows`).
    fn room_of_windows(&self) -> u64 {
        self.parts.hub.account().room_of_windows(self.entries())
    }

    /// The loads of the open windows to the account, with that of a window whose load begins (`opens`): it counts as all
    /// entries that it adds until its end. `memory::Guard` reads the account and the map, and entries of a load that the
    /// account does not show would be ids that history brought.
    fn weigh(&self, opens: Option<u64>) {
        let opens = opens.into_iter();
        self.parts.hub.account().windows(
            count(self.windows.len() + opens.len()),
            opens
                .clone()
                .chain(self.windows.iter().map(|w| w.load))
                .sum(),
            opens
                .map(|load| load / ENTRY)
                .chain(self.windows.iter().map(|w| w.added))
                .sum(),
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
        let (table, live) = if self.setup.provenance {
            ("sightings", None)
        } else {
            let map = super::admit::read_map(&self.parts.map);
            ("events", Some(map.live_seconds(room.t_from, room.t_to)))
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
                let bytes = self.load_of(part, relays, live.as_ref()).await?;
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

    /// What `part` loads with the local sets of `relays`: the read of its window, which is dropped. With provenance `off`
    /// every session compares the ids of the window, with no local set: `live` has the first second of the proven live
    /// range and the ids of each second from there on, and `events` counts the rest.
    async fn load_of(
        &self,
        part: Window,
        relays: &[RelayId],
        live: Option<&(u64, Vec<u32>)>,
    ) -> Result<u64, bigbrotr_store::Error> {
        let (from, to) = (part.t_from, part.t_to);
        let Some((live_from, seconds)) = live else {
            let read = dedupe::Window::read(&self.parts.store, from, to, relays).await?;
            let (ids, local) = read.sizes();
            return Ok(ids * (ENTRY + LISTED) + local * LOCAL);
        };
        let mut ids = 0;
        if from < *live_from {
            let to = to.min(*live_from);
            ids = dedupe::stored(&self.parts.store, from, to).await?;
        }
        let of = |at: u64| usize::try_from(at.saturating_sub(*live_from)).unwrap_or(usize::MAX);
        let seconds = seconds.get(of(from)..of(to)).unwrap_or_default();
        ids += seconds.iter().map(|&n| u64::from(n)).sum::<u64>();
        Ok(ids * (ENTRY + LISTED))
    }

    /// Loads `w` into the map, with the local sets of `relays`. `measure` said what it takes: its load and `beside`.
    async fn open(
        &mut self,
        w: Window,
        (load, beside): (u64, u64),
        relays: &[RelayId],
        clock: u64,
    ) -> Result<(), bigbrotr_store::Error> {
        if self.windows.is_empty() {
            self.parts.hub.account().arrived(self.entries());
        }
        // Its ids enter the map in steps: the account has the whole load before the first of them.
        self.weigh(Some(load));
        let most = self.memory_left().saturating_sub(beside) / ENTRY;
        let opened = dedupe::open_window(
            &self.parts.store,
            &self.parts.map,
            (w.t_from, w.t_to),
            relays,
            self.setup.provenance,
            most,
        )
        .await;
        if let Ok(o) = &opened {
            self.windows.push(Win {
                window: w,
                map: o.window,
                relays: BTreeSet::new(),
                idle_since: clock,
                load: load.saturating_add(o.unsighted.saturating_mul(ENTRY)),
                beside,
                added: o.added,
            });
        }
        self.weigh(None);
        opened?;
        let left = self.memory_left();
        let (t_from, t_to) = (w.t_from, w.t_to);
        tracing::info!(t_from, t_to, bytes = load, left, "history window opens");
        self.publish_hot();
        Ok(())
    }

    /// Proves again each open window that an import left with no proof, once the live range is proven
    /// (docs/spec/collect.md#proven-ranges, "An import beside collect").
    async fn settle(&mut self) -> Result<(), bigbrotr_store::Error> {
        for at in 0..self.windows.len() {
            let id = self.windows[at].map;
            if !super::admit::read_map(&self.parts.map).unsettled(id) {
                continue;
            }
            let most = self.memory_left() / ENTRY;
            let added = dedupe::settle_window(&self.parts.store, &self.parts.map, id, most).await?;
            let w = &mut self.windows[at];
            w.added += added;
            w.load = w.load.saturating_add(added.saturating_mul(ENTRY));
            self.weigh(None);
        }
        Ok(())
    }

    /// Closes the open windows that `steps` close; returns whether one closed. Their ids leave the map now, not at the
    /// next expiry of the stage: a window that opens in the same step needs their memory.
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
        // Before the ids leave the map: a need id that it no longer knows finds its session with no room. A revisit runs
        // in no window: the live range holds the ids of its range.
        for (session, run) in &self.runs {
            if run.class == Class::Nip77
                && run.revisit.is_none()
                && closed.iter().any(|(w, _)| w.contains(run.window.t_from))
            {
                self.parts.hub.unload(*session);
            }
        }
        {
            let mut map = super::admit::write_map(&self.parts.map);
            for (_, id) in &closed {
                map.close_window(*id);
            }
            map.expire(now_ms());
            self.weigh(None);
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

    /// Starts a history session of `relay`, whose class is `of`, on `window`, by the method of `class`; `false` when the
    /// memory of the sessions has no room for it now: a later step starts it.
    async fn start(
        &mut self,
        relay: RelayId,
        window: Window,
        class: Class,
        of: Class,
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
            Some(match held {
                Some(set) => set,
                // The plan's window was loaded before this relay had a session in it.
                None => relay_set(&self.parts.store, window, relay).await?,
            })
        } else {
            None
        };
        let alone = self.alone(class, false);
        let Some(charge) = self.charge(relay, class, local.as_ref().map_or(0, Vec::len), alone)
        else {
            return Ok(false);
        };
        if self
            .launch(relay, window, (class, of), local, charge, None)
            .await
        {
            self.windows[at].relays.insert(relay);
        }
        Ok(true)
    }

    /// No other session of the method of `class` has its actor at work or its set in the making: of the revisits, or of
    /// history without `revisit`. Such a one starts whatever memory the others hold, so neither the sessions that only
    /// wait for their bodies, for days maybe, nor those of the other kind stop it for good.
    fn alone(&self, class: Class, revisit: bool) -> bool {
        let neg = class == Class::Nip77;
        let prepared = |r: &Revisit| revisit && r.walks.is_none() == neg;
        let works = |r: &Run| {
            r.ended.is_none() && r.revisit.is_some() == revisit && (r.class == Class::Nip77) == neg
        };
        !self.revisits.values().any(prepared) && !self.runs.values().any(works)
    }

    /// What a session of `relay` by the method of `class` takes at its start, with a local set of `ids`; `None`: the
    /// memory of the sessions has no room for it now.
    fn charge(&self, relay: RelayId, class: Class, ids: usize, alone: bool) -> Option<Charge> {
        let account = self.parts.hub.account();
        let (bytes, of) = match class {
            Class::Nip77 => (memory::of_set(ids), Lists::Neg),
            Class::Paged | Class::Live => (memory::WALK, Lists::Walks),
        };
        let mut charge = account.charge(of);
        if charge.starts(bytes, alone) {
            return Some(charge);
        }
        if !self.lacks.contains(&class) {
            tracing::info!(
                relay = relay.0,
                ?class,
                bytes,
                held = account.lists(of),
                "history waits for memory of its sessions"
            );
        }
        None
    }

    /// Gives a session of `relay` on `window` to its actor, by the method of the first class; the second is that of the
    /// relay. `local` is the local set of a NIP-77 session, which `charge` counts. `false`: the relay has no actor, or the
    /// cut sessions above the window were not read; a later step starts it.
    async fn launch(
        &mut self,
        relay: RelayId,
        window: Window,
        (class, of): (Class, Class),
        mut local: Option<Vec<(u64, EventId)>>,
        mut charge: Charge,
        revisit: Option<Revisit>,
    ) -> bool {
        if let Some(set) = &mut local {
            if let Some(kinds) = &self.setup.kinds {
                // The map holds the kind of each id of a loaded window, and of each that arrived in the last 48 h; an id
                // of no known kind stays, as before.
                let map = super::admit::read_map(&self.parts.map);
                set.retain(|(_, id)| map.known_id(id).is_none_or(|k| kinds.contains(&k.kind())));
            }
            charge.set(memory::of_set(set.len()));
        }
        let above = if local.is_some() {
            match self.above(relay, window.t_to).await {
                Ok(above) => Some(above),
                Err(e) => {
                    tracing::warn!(error = %e, relay_id = relay.0, "cut sessions not read; the session waits for the next step");
                    return false;
                }
            }
        } else {
            None
        };
        let session = self.parts.ids.next().await;
        let hub = &self.parts.hub;
        hub.run(session, relay, above.map(|(sums, _)| sums));
        let local = local.map(|ids| {
            let board = &self.parts.board;
            let own = board.wanted_rows(relay);
            let cap = share::cap(self.setup.wanted, board.wanted_all().saturating_sub(own));
            LocalSet {
                ids,
                room: actor::Room {
                    ids: cap.saturating_sub(own).min(hub.for_wanted(session)),
                    first: above.and_then(|(_, first)| first),
                },
            }
        });
        let sent = read_actors(&self.parts.actors)
            .get(&relay)
            .map(|h| match &revisit {
                Some(r) => h.recent(window, class, session, local, r.pages),
                None => h.history(window, class, session, local),
            });
        if sent.is_none() {
            self.parts.hub.end(session, Vec::new());
            return false;
        }
        tracing::info!(
            relay = relay.0,
            ?class,
            t_from = window.t_from,
            t_to = window.t_to,
            session = session.0,
            revisit = revisit.is_some(),
            "history session starts"
        );
        self.runs.insert(
            session,
            Run {
                relay,
                class,
                of,
                window,
                came: 0,
                ended: None,
                waits_ms: 0,
                charge,
                own_close: false,
                stopped: false,
                delete: None,
                revisit,
            },
        );
        true
    }

    /// What a NIP-77 session of `relay` whose window ends at `top` goes on from (`unserved::above`): the cut sessions of
    /// the record, and those of this process that it does not hold yet.
    async fn above(
        &mut self,
        relay: RelayId,
        top: u64,
    ) -> Result<(Sums, Option<u64>), bigbrotr_store::Error> {
        let mut cuts = self.parts.store.cuts(relay, top).await?;
        if let Some(mine) = self.cuts.get_mut(&relay) {
            let holds = |s: &Cut, c: &Cut| s.window == c.window && s.ended_ms >= c.ended_ms;
            mine.retain(|c| !cuts.iter().any(|s| holds(s, c)));
            cuts.extend_from_slice(mine);
        }
        Ok(unserved::above(&cuts, top))
    }

    /// Starts the revisits that are due, before the sessions of the plan: each takes its place in `inputs`, its memory and
    /// its relay out of `asked`, as does one that runs. `live` holds the relays of class `live`, `left` what history
    /// still asks. The relays come in the order of the plan, and one that waits for its turn waits for the next step.
    fn revisit(
        &mut self,
        inputs: &mut Inputs,
        live: &[plan::Relay],
        left: &BTreeMap<RelayId, Window>,
        asked: &mut HashSet<RelayId>,
    ) {
        let clock = inputs.clock;
        let cut = self.walks.cut(clock);
        if cut != self.cut_walks {
            self.cut_walks = cut;
            tracing::info!(
                relays = cut,
                "relays whose daily walk of the last 24 h was cut to the quarter of their host"
            );
        }
        // The daily walks of a host run one after the other, so each knows what the one before took.
        let mut hosts: HashSet<String> = HashSet::new();
        for (relay, revisit) in self.revisits.iter().map(|(relay, r)| (*relay, r)).chain(
            self.runs
                .values()
                .filter_map(|r| Some((r.relay, r.revisit.as_ref()?))),
        ) {
            asked.remove(&relay);
            hosts.extend(revisit.walks.clone());
        }
        if inputs.credit == 0 {
            return;
        }
        let runs: HashSet<RelayId> = self.runs.values().map(|r| r.relay).collect();
        let mut due: Vec<(&plan::Relay, Window)> = inputs
            .relays
            .iter()
            .chain(live)
            .filter(|r| asked.contains(&r.id) && !runs.contains(&r.id))
            // The reference of its endpoint walks its history, and its recent window too.
            .filter(|r| r.walks_history)
            .filter(|r| match r.class {
                Class::Nip77 => inputs.nip77 && r.room,
                Class::Paged | Class::Live => !r.broad_filters,
            })
            // The next session of history goes up to the newest second: it is the first walk of the recent window.
            .filter(|r| {
                let newest = plan::newest(r.class, clock);
                left.get(&r.id).is_none_or(|gap| gap.t_to < newest)
            })
            .filter_map(|r| {
                let revisited = self.revisited.as_ref().and_then(|all| all.get(&r.id));
                let last = revisit::Last::of(r, revisited, left.contains_key(&r.id));
                let window = revisit::due(r.class, self.live_brings(r.id, r.class), last, clock)?;
                Some((r, window))
            })
            .collect();
        due.sort_by_key(|(r, _)| (!inputs.ways.visits(r.id), r.served, r.id));
        for (r, window) in due {
            let host = (r.class != Class::Nip77)
                .then(|| self.parts.board.url(r.id))
                .flatten()
                .map(|url| url.host().to_owned());
            let pages = match &host {
                Some(host) => self.walks.left(host, clock),
                None => 0,
            };
            if host
                .as_ref()
                .is_some_and(|h| pages == 0 || hosts.contains(h))
                || !inputs.ways.fits(r.id)
            {
                continue;
            }
            // The set of a NIP-77 revisit counts as it is read (`newest_set`).
            let class = host.as_ref().map_or(Class::Nip77, |_| Class::Paged);
            let alone = self.alone(class, true);
            let Some(charge) = self.charge(r.id, class, 0, alone) else {
                continue;
            };
            inputs.ways.take(r.id);
            asked.remove(&r.id);
            hosts.extend(host.clone());
            let revisit = Revisit {
                window,
                at: clock,
                walks: host,
                pages,
            };
            self.prepare(r.id, revisit, charge, alone);
        }
    }

    /// Whether live brings the recent events of `relay`: it has a live place, and as a `paged` relay it does not ignore
    /// `limit:0` (docs/spec/collect.md#live).
    fn live_brings(&self, relay: RelayId, class: Class) -> bool {
        self.placed.live.contains(&relay)
            && !(class == Class::Paged
                && read_actors(&self.parts.actors)
                    .get(&relay)
                    .is_some_and(|a| a.status().limit_zero_ignored))
    }

    /// Gets what `revisit` needs before its session, on a task of its own: its local set (`newest_set`), or the `COUNT`
    /// of its relay. `charge` is what the session takes so far, and goes with what the task got.
    fn prepare(&mut self, relay: RelayId, revisit: Revisit, mut charge: Charge, alone: bool) {
        self.revisits.insert(relay, revisit.clone());
        let tx = self.ready_tx.clone();
        let window = revisit.window;
        if revisit.walks.is_some() {
            let counted = read_actors(&self.parts.actors)
                .get(&relay)
                .map(|h| h.count(window));
            tokio::spawn(async move {
                let ready = match counted {
                    Some(counted) => counted.await.map_or(Ready::Nothing, Ready::Count),
                    None => Ready::Nothing,
                };
                let _ = tx.send((relay, revisit, ready, charge));
            });
            return;
        }
        let (store, reads) = (
            Arc::clone(&self.parts.store),
            Arc::clone(&self.revisit_reads),
        );
        let provenance = self.setup.provenance;
        let most = self.parts.hub.account().most_of_set();
        tokio::spawn(async move {
            let _read = reads.acquire().await;
            let fits = |ids: usize| charge.starts(memory::of_set(ids), alone);
            let ready = match newest_set(&store, window, relay, provenance, most, fits).await {
                Ok(Some((part, set))) => Ready::Set(part, set),
                Ok(None) => Ready::Nothing,
                Err(e) => {
                    tracing::warn!(error = %e, relay_id = relay.0, "local set not read; the revisit waits for the next step");
                    Ready::Nothing
                }
            };
            let _ = tx.send((relay, revisit, ready, charge));
        });
    }

    /// The session of `revisit` starts: a NIP-77 one on the part of its window that `ready` has the set of, a daily walk
    /// on the part that the quarter of its host leaves (`revisit::part`). In a pause of the host that came since, and at
    /// credit 0, none starts, as in the plan. A `COUNT` that did not go out for a failed dial is a failure of the
    /// history wait.
    async fn prepared(
        &mut self,
        relay: RelayId,
        mut revisit: Revisit,
        ready: Ready,
        charge: Charge,
    ) {
        // Another one, or none: the actor that this one asked has stopped.
        if self.revisits.get(&relay) != Some(&revisit) {
            return;
        }
        self.revisits.remove(&relay);
        let paused = |u| self.parts.table.paused(&u).is_some();
        let may = self.credit() > 0 && !self.parts.board.url(relay).is_some_and(paused);
        let (window, class, local) = match ready {
            Ready::Set(window, set) if may => (window, Class::Nip77, Some(set)),
            Ready::Count(count) if may => {
                let Some((part, pages)) = revisit::part(revisit.window, count, revisit.pages)
                else {
                    return;
                };
                if let Some(host) = &revisit.walks {
                    self.walks.takes(host, revisit.at, pages);
                }
                if part != revisit.window {
                    self.walks.cuts(relay, revisit.at);
                    // What the quarter cut stays unknown: no walk asks it.
                    revisit.window = part;
                }
                (part, Class::Paged, None)
            }
            Ready::Nothing if revisit.walks.is_some() => {
                let failed = read_actors(&self.parts.actors)
                    .get(&relay)
                    .is_some_and(|a| matches!(a.status().outcome, Some(Outcome::Failed(_))));
                let nothing = Window {
                    t_from: revisit.window.t_to,
                    ..revisit.window
                };
                let of = ladder::Of::Revisit(nothing);
                self.ladder_end(relay, Status::Interrupted, of, (false, failed));
                self.revisited(relay, &revisit, Status::Interrupted, nothing);
                return;
            }
            Ready::Set(..) | Ready::Count(_) | Ready::Nothing => return,
        };
        self.launch(relay, window, (class, class), local, charge, Some(revisit))
            .await;
    }

    /// The last revisit of `relay` is `revisit`, which ended `status` and covered `written` (`revisit::Last`).
    fn revisited(&mut self, relay: RelayId, revisit: &Revisit, status: Status, written: Window) {
        let last = Revisited {
            status,
            asked: revisit.window,
            written,
            started: revisit.at,
            ended: unix_s(self.now),
        };
        self.revisited.get_or_insert_default().insert(relay, last);
    }

    async fn toward(&mut self, t: Toward) {
        match t {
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
            Toward::End(e) => {
                self.ended(e).await;
                // Its socket has no work now: the bodies that wait for a place get it before the next step of the plan.
                self.pump();
                self.drain().await;
            }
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
        if run.class == Class::Nip77 {
            // The local set went with the reconciliation; the session can wait on its bodies for days.
            run.charge.set(memory::FIRST);
        }
        let session = e.session;
        let void = self.parts.hub.void_rows(session);
        let ids = match e.status {
            Status::Ok if void.is_none() => self.parts.hub.open_ids(session),
            _ => Vec::new(),
        };
        // A hold closed its window, so it covers nothing whatever its bodies do: the wait for them would only keep its
        // relay from the next session. Its rows stay, for the sweep.
        if void.is_none() && (ids.is_empty() || self.parts.hub.unloaded(session)) {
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
        let relay = run.relay;
        run.ended = Some(e);
        run.waits_ms = now_ms();
        let parts = &self.parts;
        let wanted = match session_wanted(&parts.store, &parts.hub, &parts.map, relay, &ids).await {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(error = %err, relay_id = relay.0, "wanted rows not read; the session ends interrupted");
                self.end_wait(session, Status::Interrupted, now_ms()).await;
                return;
            }
        };
        self.fetch.add(session, relay, &wanted);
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

    /// The relays whose actor runs a session or a probe. No body request goes to them, as it would wait behind that; the
    /// bodies that only such a relay has are asked at its end, before the next step of the plan gives it a session.
    fn running(&self) -> BTreeSet<RelayId> {
        let runs = self.runs.values().filter(|r| r.ended.is_none());
        let relays = runs.map(|r| r.relay);
        relays.chain(self.probing.iter().copied()).collect()
    }

    /// The relays whose rows in the sweep wait for the end of a session or a probe. They take no turn from another relay,
    /// and no rows of the next page: else 16 of them stop all others.
    fn waiting(&self) -> BTreeSet<RelayId> {
        let mut waiting = self.running();
        // An open request of the relay runs before that session.
        waiting.retain(|r| !self.asked.contains_key(r));
        waiting
    }

    /// The body requests that the free connections take, the ids that failed and the sessions that wait on nothing.
    /// A session that a request to its own relay ends `violation` has void rows, as one that failed a check: its
    /// final row waits for their delete (docs/spec/collect.md#sessions, the status `violation`).
    fn pump(&mut self) {
        self.end_turns();
        let mut ways = self.ways(self.fetch.relays());
        let out = self.asked.values().filter(|a| !a.late).count();
        let most = self.beside_late(FETCH_SLOTS.max(self.half_pool()));
        let slots = most.saturating_sub(out);
        let step = self.fetch.step(&self.served, &mut ways, slots);
        // Fetch fails an id also when the store did not write its count. `fetched` gives the hub the failures that the
        // store counted.
        self.parts.hub.failed(&step.failed);
        for req in step.requests {
            if let Some(h) = read_actors(&self.parts.actors).get(&req.relay) {
                h.fetch(req.ids.clone(), req.session);
            }
            let asked = Asked {
                req,
                seen: None,
                late: false,
            };
            self.asked.insert(asked.req.relay, asked);
        }
        for (session, end) in step.ended {
            self.fetch_ended(session, end);
        }
    }

    /// `session` waits on no body any more, by `end`: `drain` writes its final row, or `deleted` once its void rows are
    /// gone.
    fn fetch_ended(&mut self, session: SessionId, end: fetch::End) {
        let Some(run) = self.runs.get_mut(&session) else {
            return;
        };
        let Some(e) = run.ended.as_mut() else {
            return;
        };
        if end == fetch::End::Interrupted && !run.stopped {
            self.parts.hub.narrow(run.relay, run.came);
        }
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

    /// Ends a session that waits on its wanted ids with `status` at `at_ms`: its open ids keep their rows. So does a
    /// session that waits on the delete of its void rows: the delete stops first, as no statement of it may start
    /// after the final row, and the rows that it left stay, as those of any session that ends `interrupted`. A
    /// statement that the store had sent still ends; the relay has no actor then, and gets one at the earliest at the
    /// next read of the registry.
    async fn end_wait(&mut self, session: SessionId, status: Status, at_ms: i64) {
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
        e.status = status;
        e.ended_ms = e.ended_ms.max(at_ms.min(now_ms()));
        self.finish(session, e).await;
    }

    /// The final row of a session, through the stage, with its cursor move; then the ladder and the window get its end.
    async fn finish(&mut self, session: SessionId, mut e: SessionEnd) {
        let Some(run) = self.runs.remove(&session) else {
            return;
        };
        // Out of the hub first: no failure and no sighting reaches the Tally after its count.
        let tally = self.parts.hub.tally(session).unwrap_or_default();
        let wants = tally.wants();
        let mut moves = Vec::new();
        if e.method == Method::Neg {
            if self.parts.hub.unloaded(session) {
                e.window.t_from = e.window.t_to;
            }
            let bottom = run.window.t_from;
            let end = tally.end(e.status, e.window, bottom, &self.parts.unserved);
            e.status = end.status;
            e.window = end.window;
            e.remote_ids = end.remote_ids;
            e.missing = end.missing;
            e.unserved = end.unserved;
            e.found = e.found.saturating_add(run.came);
            if wants {
                e.ended_ms = e.ended_ms.max(now_ms());
            }
        }
        self.parts.hub.cut_unproved(&mut e);
        let covered = !e.window.is_empty();
        let history = run.revisit.is_none();
        // A refused revisit stops nothing: its top is the clock, and all of history lies below it
        // (docs/spec/collect.md#history-asks).
        if history
            && matches!(
                e.status,
                Status::RefusedAge | Status::RefusedAuth | Status::RefusedSize
            )
        {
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
            if e.method == Method::Neg && e.status == Status::NoCredit {
                self.parts.hub.widen(run.relay, self.setup.wanted.per_relay);
                self.cuts.entry(run.relay).or_default().push(Cut {
                    window: e.window,
                    missing: e.missing,
                    remote_ids: e.remote_ids,
                    ended_ms: e.ended_ms,
                });
            }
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
        } else if history
            && matches!(e.status, Status::Violation | Status::Inconsistent)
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
        if let Some(mut revisit) = run.revisit.clone() {
            if let Some(host) = &revisit.walks {
                self.walks.takes(host, revisit.at, e.pages);
                if e.status == Status::NoCredit && e.pages >= revisit.pages {
                    self.walks.cuts(run.relay, revisit.at);
                    if covered {
                        // As its row (`net::actor::Handle::recent`): what the quarter cut stays unknown.
                        revisit.window = e.window;
                    }
                }
            }
            self.revisited(run.relay, &revisit, e.status, e.window);
        }
        let (status, written, asked) = (e.status, e.window, e.asked);
        if matches!(status, Status::Violation | Status::Inconsistent) {
            let ended = u64::try_from(e.ended_ms.div_euclid(1_000)).unwrap_or(0);
            self.failed.insert(run.relay, ended);
        }
        self.parts.hub.end(session, moves);
        if self.parts.stage.send(Report::SessionEnd(e)).await.is_err() {
            tracing::warn!(session = session.0, "the stage has ended: no final row");
        }
        if e_is_neg(run.class) {
            let errors = self.neg_errors.entry(run.relay).or_default();
            match status {
                Status::Ok => *errors = 0,
                Status::Interrupted if run.own_close && asked => *errors += 1,
                _ => {}
            }
        }
        if !run.stopped {
            let of = if history {
                ladder::Of::History(run.of, run.window)
            } else {
                ladder::Of::Revisit(written)
            };
            self.ladder_end(run.relay, status, of, (covered, run.own_close));
        }
        if !history {
            return;
        }
        let clock = unix_s(self.now);
        for w in &mut self.windows {
            if w.window.contains(run.window.t_from) && w.relays.remove(&run.relay) {
                w.idle_since = clock;
            }
        }
    }

    /// The end of a session of `relay` for its history wait (`ladder::End`): what ended, whether it covered a window,
    /// and whether the relay's own connection ended it.
    fn ladder_end(
        &mut self,
        relay: RelayId,
        status: Status,
        of: ladder::Of,
        (covered, own_close): (bool, bool),
    ) {
        let at_ms = u64::try_from(unix_ms(self.now)).unwrap_or(0);
        let spread = self.spread(relay, at_ms);
        self.ladder.end(
            relay,
            ladder::End {
                at_ms,
                status,
                of,
                covered,
                own_close,
                spread,
            },
        );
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
    /// first), and its end gives the relay its violation wait (`finish`). A request of the sweep, or of a session of
    /// another relay, ends no session of this relay: the relay gets its violation wait here, as from a session
    /// (docs/spec/collect.md#history-wait).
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
                of: ladder::Of::Other,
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
        let Some(Asked { req, .. }) = self.asked.remove(&relay) else {
            return;
        };
        // An id that came as a copy of a kind at `skip`, whose id the map holds now, is no failed attempt and is not
        // asked again: for `Fetch` it came, and no body is stored (docs/spec/collect.md#dedupe-map, fill rule 4). Its
        // copy came before this end, also before the refusal or the credit 0 that left ids unsent.
        let (skipped, missed, unsent) = {
            let map = super::admit::read_map(&self.parts.map);
            let split = |ids: &[EventId]| -> (Vec<EventId>, Vec<EventId>) {
                ids.iter().partition(|id| map.skipped(id))
            };
            let ((mut skipped, missed), (more, unsent)) = (split(missed), split(unsent));
            skipped.extend(more);
            (skipped, missed, unsent)
        };
        let not_come: HashSet<&EventId> = missed.iter().chain(&unsent).chain(&skipped).collect();
        let came: Vec<&EventId> = req.ids.iter().filter(|id| !not_come.contains(id)).collect();
        // Not those of a late request that another one brought first.
        let first = came.iter().filter(|id| self.fetch.holds(id)).count();
        let first = u64::try_from(first).unwrap_or(u64::MAX);
        let why = match (refused, budget) {
            (true, _) => fetch::End::Refused,
            (false, true) => fetch::End::NoCredit,
            (false, false) => fetch::End::Interrupted,
        };
        // The sessions that wait for a missed id, and whether their relay was asked for it: `report` can forget that.
        let (asked, unasked): (Vec<_>, Vec<_>) = self
            .parts
            .hub
            .holding(&missed)
            .into_iter()
            .partition(|(_, of, id)| *of == relay || self.fetch.asked(id, *of));
        self.fetch.report(req.no, &missed, &unsent, why);
        self.parts
            .tally
            .fetched(now_ms(), u64::try_from(came.len()).unwrap_or(u64::MAX));
        if let Some(run) = self.runs.get_mut(&session) {
            run.came = run.came.saturating_add(first);
            if !unsent.is_empty() && relay == run.relay && !refused && !budget {
                run.own_close = true;
            }
        }
        // An id of a late request that another request carries now: that one says whether it comes. A count here could
        // be its third and delete the rows before its body comes.
        let missed: Vec<EventId> = missed
            .into_iter()
            .filter(|id| !self.fetch.sent(id))
            .collect();
        if !missed.is_empty() {
            let keep: Vec<(EventId, RelayId)> =
                unasked.iter().map(|(_, of, id)| (*id, *of)).collect();
            match self.parts.store.fetch_failed(&missed, &keep).await {
                // Their third failure: each fails in the sessions of the relays that were asked for it, also in one
                // whose actor still reconciles (docs/spec/collect.md#nip77, "Unserved ids").
                Ok(gone) => {
                    let gone: HashSet<EventId> = gone.into_iter().collect();
                    let failed = asked.iter().filter(|(.., id)| gone.contains(id));
                    let failed: Vec<_> = failed.map(|(session, _, id)| (*session, *id)).collect();
                    self.parts.hub.failed(&failed);
                }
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
        if let Some(of) = self.sweep_of(req.session) {
            self.sweep.sent |= req.ids.len() > unsent.len();
            if unsent.is_empty() {
                self.sweep(false).await;
            } else {
                // The rows of its session left the fetch: another pass finds them.
                if self.sweep.serves.contains_key(&of) {
                    self.sweep.again.insert(of);
                }
                if !budget {
                    // The next request would not go out either.
                    self.sweep.end_turn(relay);
                }
            }
        }
        self.pump();
        self.drain().await;
    }

    /// The relay whose sweep session `session` is.
    fn sweep_of(&self, session: SessionId) -> Option<RelayId> {
        let mut sessions = self.sweep.sessions.iter();
        sessions.find(|(_, s)| **s == session).map(|(r, _)| *r)
    }

    /// The most relays that the sweep serves at one time: with the late requests at most half of the history pool, so a
    /// long sweep leaves the other half to the plan, the probes and the bodies of the NEG sessions.
    fn sweep_most(&self) -> usize {
        self.beside_late(self.half_pool())
    }

    /// The open rows of `relay` in the sweep.
    fn swept(&self, relay: RelayId) -> usize {
        let session = self.sweep.sessions.get(&relay);
        session.map_or(0, |s| self.fetch.open(*s))
    }

    /// The relays with a NIP-77 session, also one that waits on its ids: it has bodies to ask of its own.
    fn busy(&self) -> HashSet<RelayId> {
        let neg = self.runs.values().filter(|r| r.class == Class::Nip77);
        neg.map(|r| r.relay).collect()
    }

    /// The turn of a relay in the sweep ends, and its place is free, when no pass has rows left for it and none of its
    /// rows is open; after `Setup::visit`, whatever it has left, as no page says who waits while every turn is taken
    /// and full; when a NIP-77 session of it starts; when its request is late; and when its next request would wait for
    /// a connection or its host is paused. The rows that it leaves in no request go out of the fetch, so they hold no
    /// room, and a later pass finds them. The time of a turn stands while its rows wait for the end of a session.
    fn end_turns(&mut self) {
        for relay in self.waiting() {
            if let Some(start) = self.sweep.serves.get_mut(&relay) {
                *start = self.now;
            }
        }
        let sweep = &self.sweep;
        let busy = self.busy();
        let over = |(r, start): (&RelayId, &SystemTime)| {
            let reads = sweep.again.contains(r) || (sweep.at.is_some() && sweep.reads.contains(r));
            let paused = |u: RelayUrl| self.parts.table.paused(&u).is_some();
            let long = self.now.duration_since(*start).unwrap_or_default() >= self.setup.visit;
            let over = (!reads && self.swept(*r) == 0)
                || long
                || busy.contains(r)
                || self.asked.get(r).is_some_and(|a| a.late)
                || matches!(self.reach(*r), None | Some((Reach::Wait, _)))
                || self.parts.board.url(*r).is_none_or(paused);
            over.then_some(*r)
        };
        let over: Vec<RelayId> = sweep.serves.iter().filter_map(over).collect();
        for relay in over {
            self.sweep.end_turn(relay);
        }
        for (relay, session) in &self.sweep.sessions {
            if !self.sweep.serves.contains_key(relay) {
                self.fetch.give_back(*session);
            }
        }
    }

    /// The relays with a turn of the sweep that one more relay would wait for: not those whose rows wait (`waiting`).
    fn serving(&self, waiting: &BTreeSet<RelayId>) -> usize {
        let serves = self.sweep.serves.keys();
        serves.filter(|r| !waiting.contains(r)).count()
    }

    /// The sweep of `wanted` (docs/spec/collect.md#sweep): pages, at most `SWEEP_READS`, while `sweep_page` reads one,
    /// at a `step` of the plan or at the end of a request of the sweep. After a pass the next one begins at once for a
    /// relay with a turn that has room again and rows left, and, once a call, for the relays that wait for their turn
    /// when half of the turns are free: one slow relay does not hold them.
    async fn sweep(&mut self, step: bool) {
        self.end_turns();
        let waiting = self.waiting();
        let mut looks = self.sweep.later && self.serving(&waiting) <= self.sweep_most() / 2;
        let mut lacks = None;
        for _ in 0..SWEEP_READS {
            let mut again = self.sweep.again.iter();
            if self.sweep.at.is_none() && (looks || again.any(|r| self.hungry(*r, &waiting))) {
                self.sweep.begin(looks);
                looks = false;
            }
            let Some(n) = self.sweep_page(step, &waiting).await else {
                break;
            };
            lacks = lacks.max(Some(n));
        }
        self.sweep.lacks = lacks.unwrap_or(self.sweep.lacks);
        if !self.sweep.unread.is_empty() {
            self.delete_unread();
        }
    }

    /// Whether the sweep reads on for `relay`, which has a turn: it can be asked now and has room for two requests.
    fn hungry(&self, relay: RelayId, waiting: &BTreeSet<RelayId>) -> bool {
        !waiting.contains(&relay) && self.swept(relay) <= SWEEP_ROOM / 2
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
                        tracing::info!(relay_id = relay.0, rows, "wanted rows of a relay not collected deleted");
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, relay_id = relay.0, "wanted rows of a relay not collected stay for the next pass");
                    }
                }
            }
        });
    }

    /// One page of the sweep, when a pass runs that reads on (`Sweep::reads`, `Sweep::looks`), the history credit is
    /// above 0, the sweep has room, fewer than a page of bodies wait for PostgreSQL in the stage and no `wanted` key
    /// waits in the writer; returns how many relays found no place in the pool for their turn, `None` when it read no
    /// page. At credit 0 no request goes out (docs/spec/collect.md#scheduler, "Budget"), so the pass goes on at the
    /// first plan step with credit, as the plan starts no session at 0.
    ///
    /// An id is left to a NIP-77 session that still compares its window and named it, as the end of that session judges
    /// the claim before the relay gets a sighting (`spot::Claims::hold`); to a delete on the way (`Hub::leaving`); and
    /// to a request that carries it or carries it soon (`Fetch::free`). The rows of any other id whose body the map
    /// holds go with no request (`Hub::known`), and so do those that only relays announced which collect does not read
    /// (`delete_unread`).
    ///
    /// Of the other ids, the relays whose turn comes join those that the sweep serves, while it has a turn and the pool
    /// a place. Each id goes to the fetch under the sweep session of one of its relays that has a turn and room, the
    /// one with the fewest open rows, so a relay that answers fast takes the ids that a slow one holds too. Every relay
    /// of it that can be asked is a holder, so the fetch asks them in its usual order.
    ///
    /// A page ends before its last id, whose rows may go on in the next one; a short page ends the pass, and the next
    /// one may rest first (`SWEEP_REST`).
    async fn sweep_page(&mut self, step: bool, waiting: &BTreeSet<RelayId>) -> Option<usize> {
        let after = self.sweep.at?;
        if self.credit() == 0 {
            return None;
        }
        let mut open: BTreeMap<RelayId, usize> = BTreeMap::new();
        for (relay, session) in &self.sweep.sessions {
            open.insert(*relay, self.fetch.open(*session));
        }
        let mut all: usize = open.values().sum();
        // The open rows of the relays whose rows wait.
        let held: usize = waiting.iter().filter_map(|r| open.get(r)).sum();
        let mut turns = self.sweep_most().saturating_sub(self.serving(waiting));
        let reads = self.sweep.reads.iter().any(|r| self.hungry(*r, waiting))
            || (turns > 0 && (step || self.sweep.looks));
        if !reads || all >= SWEEP_ROWS {
            return None;
        }
        // Before the waiting keys: the writer publishes them before the Ack that ends a delete on the way, so a key
        // that a delete left waiting is in one of the two reads.
        if !self.parts.hub.page(SWEEP_PAGE) {
            return None;
        }
        let limit = u32::try_from(SWEEP_PAGE).unwrap_or(u32::MAX);
        let page = if self.parts.keys.borrow().waiting > 0 {
            None
        } else {
            let page = self.parts.store.wanted_after(after, limit).await;
            page.inspect_err(|e| {
                tracing::warn!(error = %e, "wanted not read; the sweep reads the page again");
            })
            .ok()
        };
        let Some(mut page) = page else {
            // No page: the hub keeps no id for it.
            self.parts.hub.leaving(&[]);
            return None;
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
        let mut asks = self.asks(&page);
        let relays: BTreeSet<RelayId> = asks.iter().flat_map(|w| &w.holders).copied().collect();
        let mut ways = self.ways(relays.iter().copied());
        let askable = self.askable(relays, &ways);
        let busy = self.busy();
        // A relay whose socket is open first: its turn takes no new connection.
        let turn = |r: &RelayId| !self.sweep.turns.contains(r) && !busy.contains(r);
        let mut next: Vec<RelayId> = askable.iter().copied().filter(turn).collect();
        next.sort_by_key(|r| (!ways.visits(*r), *r));
        next.retain(|r| {
            let gets = turns > 0 && ways.take(*r);
            if gets {
                turns -= 1;
                let sweep = &mut self.sweep;
                sweep.serves.insert(*r, self.now);
                sweep.turns.insert(*r);
                sweep.reads.insert(*r);
                // The pages before this one can have rows of it.
                if after.is_some() {
                    sweep.again.insert(*r);
                }
            }
            !gets
        });
        self.sweep.later |= !next.is_empty();
        let lacks = next.iter().filter(|r| ways.can(**r)).count().min(turns);
        let mut by_relay: BTreeMap<RelayId, Vec<Wanted>> = BTreeMap::new();
        let mut given = 0usize;
        for mut w in asks.drain(..) {
            w.holders.retain(|r| askable.contains(r));
            // The relays whose rows wait get no more once they have a page of them: their wait can be long.
            let full = |r: &RelayId| held >= SWEEP_PAGE && waiting.contains(r);
            let serves = |r: &RelayId| self.sweep.serves.contains_key(r) && !full(r);
            let own: Vec<RelayId> = w.holders.iter().copied().filter(serves).collect();
            let rows = |r: &RelayId| open.get(r).copied().unwrap_or(0);
            let room = |r: &&RelayId| all < SWEEP_ROWS && rows(r) < SWEEP_ROOM;
            let Some(relay) = own.iter().filter(room).min_by_key(|r| rows(r)).copied() else {
                self.sweep.again.extend(own);
                continue;
            };
            *open.entry(relay).or_default() += 1;
            all += 1;
            given += 1;
            by_relay.entry(relay).or_default().push(w);
        }
        tracing::debug!(rows = read, given, "sweep page");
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
            self.fetch.sweep(session, relay, &wanted);
        }
        Some(lacks)
    }

    /// Those of `relays` that can get a body request now.
    fn askable(&self, relays: BTreeSet<RelayId>, ways: &Ways) -> BTreeSet<RelayId> {
        let askable = |relay: &RelayId| {
            let url = self.parts.board.url(*relay);
            let late = self.asked.get(relay).is_some_and(|a| a.late);
            !late && ways.can(*relay) && url.is_some_and(|u| self.parts.table.paused(&u).is_none())
        };
        relays.into_iter().filter(askable).collect()
    }

    /// The ids that a refetch wrote into `wanted` (docs/spec/collect.md#refetch), at each plan step with credit: at
    /// most one request of them a relay, and only on the turns that the sweep leaves and at relays with no other work,
    /// so no NIP-77 id waits for them. The store holds these ids, so what the map knows says nothing here: the stage
    /// reads the level of each body (`Hub::refetch`). An id none of whose relays could be asked for `REFETCH_WAIT`
    /// of the time with credit loses its rows, or a relay that never comes back would hold the job for ever.
    async fn refetch(&mut self) {
        let credit = self.credit() > 0;
        let clock = self.sweep.credited(self.now, credit);
        if !credit {
            return;
        }
        if self.parts.keys.borrow().waiting > 0 || !self.parts.hub.page(SWEEP_PAGE) {
            return;
        }
        let rows = match self.parts.store.refetch_rows().await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::warn!(error = %e, "wanted rows of a refetch not read; read again at the next step");
                self.parts.hub.leaving(&[]);
                return;
            }
        };
        let same = |a: &wanted::Wanted, b: &wanted::Wanted| a.key.id == b.key.id;
        let ids: Vec<EventId> = rows.chunk_by(same).map(|w| EventId(w[0].key.id)).collect();
        // Also with no row: the hub keeps no id for the page any more.
        let leaving = self.parts.hub.leaving(&ids);
        let relay = |w: &wanted::Wanted| u32::try_from(w.key.relay).ok().map(RelayId);
        let relays: BTreeSet<RelayId> = rows.iter().filter_map(relay).collect();
        let mut ways = self.ways(relays.iter().copied());
        let askable = self.askable(relays, &ways);
        let mut works = self.busy();
        works.extend(self.running());
        works.extend(self.sweep.serves.keys());
        let mut open: BTreeMap<RelayId, usize> = BTreeMap::new();
        for (relay, session) in &self.sweep.refetches {
            let n = self.fetch.open(*session);
            if n > 0 {
                open.insert(*relay, n);
            }
        }
        let used = self.sweep.serves.len() + open.len();
        let mut turns = self.sweep_most().saturating_sub(used);
        let mut by_relay: BTreeMap<RelayId, Vec<Wanted>> = BTreeMap::new();
        let mut unasked = HashMap::new();
        let mut lost = Vec::new();
        for (id, rows) in ids.into_iter().zip(rows.chunk_by(same)) {
            if leaving.contains(&id) || self.fetch.holds(&id) {
                continue;
            }
            let holders: Vec<RelayId> = rows
                .iter()
                .filter_map(relay)
                .filter(|r| askable.contains(r))
                .collect();
            if holders.is_empty() {
                let since = *self.sweep.unasked.get(&id).unwrap_or(&clock);
                if clock.saturating_sub(since) >= REFETCH_WAIT {
                    lost.push(id);
                } else {
                    unasked.insert(id, since);
                }
                continue;
            }
            let has = |r: &&RelayId| open.get(r).is_some_and(|n| *n < fetch::IDS_PER_REQUEST);
            let relay = match holders.iter().filter(has).min_by_key(|r| open.get(r)) {
                Some(relay) => *relay,
                None => {
                    let takes = |r: &&RelayId| {
                        turns > 0 && !open.contains_key(r) && !works.contains(r) && ways.take(**r)
                    };
                    let Some(relay) = holders.iter().find(takes) else {
                        continue;
                    };
                    turns -= 1;
                    *relay
                }
            };
            *open.entry(relay).or_default() += 1;
            let attempts = rows.iter().map(|w| w.attempts).max().unwrap_or(0);
            by_relay.entry(relay).or_default().push(Wanted {
                id,
                holders,
                attempts: u8::try_from(attempts.max(0)).unwrap_or(fetch::ATTEMPTS),
            });
        }
        self.sweep.unasked = unasked;
        for (relay, wanted) in by_relay {
            let session = match self.sweep.refetches.get(&relay) {
                Some(s) => *s,
                None => {
                    let s = self.parts.ids.next().await;
                    self.parts.hub.refetch(s);
                    self.sweep.refetches.insert(relay, s);
                    s
                }
            };
            self.fetch.refetch(session, relay, &wanted);
        }
        if !lost.is_empty() {
            match self.parts.store.drop_refetch(&lost).await {
                Ok(rows) => {
                    tracing::info!(
                        ids = lost.len(),
                        rows,
                        "no relay to ask for these ids of a refetch"
                    );
                }
                Err(e) => {
                    tracing::warn!(error = %e, "wanted rows of a refetch stay for the next step")
                }
            }
        }
    }

    /// The ids of `page` whose bodies the sweep can ask, each with every relay that has a row of it. The rows of the
    /// others stay or go as `sweep_page` says.
    fn asks(&mut self, page: &[wanted::Wanted]) -> Vec<Wanted> {
        let mut ids: Vec<EventId> = page.iter().map(|w| EventId(w.key.id)).collect();
        ids.dedup();
        // The map first: a body that a fetch brought is marked before the map holds it (`Stage::mark_fetched`), so one
        // that comes between the two reads is not taken as left over.
        let here: HashSet<EventId> = {
            let map = super::admit::read_map(&self.parts.map);
            let here = |id: &&EventId| map.known_id(id).is_some() || map.skipped(id);
            ids.iter().filter(here).copied().collect()
        };
        let leaving = self.parts.hub.leaving(&ids);
        // The sessions that compare their window, by relay.
        let compares: Vec<(SessionId, RelayId)> = self
            .runs
            .iter()
            .filter(|(_, r)| r.class == Class::Nip77 && r.ended.is_none())
            .map(|(session, r)| (*session, r.relay))
            .collect();
        let deleting = self.sweep.deleting();
        let (mut asks, mut known) = (Vec::new(), Vec::new());
        for rows in page.chunk_by(|a, b| a.key.id == b.key.id) {
            let id = EventId(rows[0].key.id);
            if leaving.contains(&id) {
                continue;
            }
            let relays = rows.iter().filter_map(|w| u32::try_from(w.key.relay).ok());
            let holders: Vec<RelayId> = relays.map(RelayId).collect();
            let claims = |(s, r): &(SessionId, RelayId)| {
                holders.contains(r) && self.parts.hub.open_in(*s, &id)
            };
            if compares.iter().any(claims) {
                continue;
            }
            if here.contains(&id) {
                known.push(id);
                continue;
            }
            let collected = self.collected.as_ref();
            if collected.is_some_and(|c| !holders.iter().any(|r| c.contains(r))) {
                self.sweep.left = true;
                if !deleting {
                    for relay in holders {
                        self.sweep.unread.entry(relay).or_default().push(id);
                    }
                }
                continue;
            }
            if self.fetch.free(&id, SWEEP_ROOM) {
                let attempts = rows.iter().map(|w| w.attempts).max().unwrap_or(0);
                asks.push(Wanted {
                    id,
                    holders,
                    attempts: u8::try_from(attempts.max(0)).unwrap_or(fetch::ATTEMPTS),
                });
            }
        }
        if !known.is_empty() {
            self.parts.hub.known(known, now_ms());
        }
        asks
    }
}

/// Answers the spot checks (docs/spec/collect.md#spot-checks), one at a time in the order they come, on a task beside
/// the runner: a session holds permits for the answer until it has its ids, so the answer waits for no plan step and no
/// end of a session (docs/spec/flow.md#idle-pools).
struct Checker {
    /// `POOL_NAMED`.
    whole: usize,
    store: Arc<Store>,
    hub: Hub,
    actors: Actors,
    provenance: bool,
    spread: RandomState,
}

impl Checker {
    /// Runs until the runner ends it.
    async fn run(self, mut checks: mpsc::UnboundedReceiver<SpotCheck>) {
        while let Some(check) = checks.recv().await {
            let (known, elsewhere) = match self.ids(&check).await {
                Ok(ids) => ids,
                Err(e) => {
                    // Nothing tested proves nothing: the session covers no part of this stretch or below it. It goes
                    // on, as no answer fails the check but a served id.
                    let top = check.stretch.window.t_to;
                    self.hub.unproved(check.session, top);
                    let why =
                        "ids of a spot check not read; the session covers nothing from here down";
                    tracing::warn!(error = %e, session = check.session.0, top, "{why}");
                    (Vec::new(), Vec::new())
                }
            };
            let SpotCheck {
                session,
                relay,
                of_neg,
                ..
            } = check;
            match of_neg {
                Some((mut sampled, reply)) => {
                    sampled.0.push((SpotKind::Elsewhere, elsewhere));
                    let samples = sampled.samples();
                    self.hub.sampled(session, sampled);
                    let _ = reply.send(samples);
                }
                None => {
                    let ids = known.iter().chain(&elsewhere).map(|k| k.id).collect();
                    let sampled = Sampled(vec![
                        (SpotKind::Walk, known),
                        (SpotKind::Elsewhere, elsewhere),
                    ]);
                    self.hub.sampled(session, sampled);
                    // No actor: its relay left the registry, and its stop ends the walk.
                    if let Some(h) = read_actors(&self.actors).get(&relay) {
                        h.check(session, ids);
                    }
                }
            }
        }
    }

    /// The ids of a spot check: of a walk a sample of the missing known ids of its stretch, from a read of the known
    /// ids of the stretch at the check (`relay_set`), so a walk holds none of them between two checks; and of each
    /// session the ids held elsewhere. None with provenance `off`, which keeps no relay's ids.
    async fn ids(
        &self,
        check: &SpotCheck,
    ) -> Result<(Vec<Known>, Vec<Known>), bigbrotr_store::Error> {
        let window = check.stretch.settled();
        if !self.provenance || window.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let seed = self.spread.hash_one((check.session.0, window.t_from));
        let mut known = Vec::new();
        if check.of_neg.is_none() {
            let of_relay = relay_set(&self.store, window, check.relay).await?;
            let missing: Vec<_> = check.stretch.missing(&of_relay).copied().collect();
            drop(of_relay);
            // From the record, not from the map: a hold can have closed the window of the walk, and a revisit has none.
            let by_ms = check.stretch.given_by();
            let missing = self.store.given_by(check.relay, &missing, by_ms).await?;
            let missing = missing.into_iter().map(|(created_at, id, kind)| Known {
                id,
                kind,
                created_at,
            });
            let missing = missing.collect();
            let count;
            (count, known) = spot::missing_known(missing, &check.stretch, seed);
            self.hub.missing_known(check.session, count);
        } else if self.hub.unloaded(check.session) {
            // It covers nothing, so it claims no absence.
            return Ok((Vec::new(), Vec::new()));
        }
        let pool = self.elsewhere(check, window, seed).await?;
        let elsewhere = samples::elsewhere(&pool, window, seed);
        Ok((known, elsewhere))
    }

    /// The pool of the ids of `window` that other relays gave and the relay of `check` did not. The store cuts its
    /// answer at a limit, the most replicated first, before the ids that the session itself named leave it: those are
    /// popular ids most of all, so each read asks for as many more, and for more again while fewer than a sample are
    /// left of a cut answer. A session that named many reads `window` in the spans of `relay_set`, so a read holds the
    /// ids of one of them at most, as that one does (`beside`).
    async fn elsewhere(
        &self,
        check: &SpotCheck,
        window: Window,
        seed: u64,
    ) -> Result<Vec<Held>, bigbrotr_store::Error> {
        let stretch = &check.stretch;
        let spans: Vec<Window> = if stretch.named.within(window) <= self.whole {
            vec![window]
        } else {
            read_spans(window).collect()
        };
        let mut pool = Vec::new();
        for span in spans {
            let mut limit = stretch.named.within(span).saturating_add(samples::SAMPLE);
            loop {
                let asked = u32::try_from(limit).unwrap_or(u32::MAX);
                let mut held = self
                    .store
                    .held_elsewhere(check.relay, span, asked, seed)
                    .await?;
                let whole = held.len() < limit;
                stretch.absent(&mut held);
                // A wanted id of the session whose body another relay gave since: the relay announced it.
                held.retain(|h| !self.hub.open_in(check.session, &h.id));
                if whole || held.len() >= samples::SAMPLE {
                    held.truncate(samples::SAMPLE);
                    pool.append(&mut held);
                    break;
                }
                limit = limit.saturating_mul(4);
            }
        }
        Ok(pool)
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
/// a session and one for a spot check, each of the densest span of `density`, as if one relay gave every id of it. The
/// ids held elsewhere of a check are read after its `relay_set`, and are of one span too (`Checker::elsewhere`).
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
        set.extend(
            dedupe::relay_ids(store, span.t_from, span.t_to, relay)
                .await?
                .held,
        );
    }
    Ok(set)
}

/// The newest part of `window` whose local set of `relay` holds at most `most` ids, and that set: the reads go back from
/// the top of the window, the first of 1 h and each next one twice as long, so none holds much more than the ones before
/// it. A part is never shorter than one second, whatever it holds. `fits` counts the ids so far, and ends the part when
/// the memory has no room for more; `None`: not for its first read. With provenance `off` the set is every id of the
/// part.
async fn newest_set(
    store: &Store,
    window: Window,
    relay: RelayId,
    provenance: bool,
    most: usize,
    mut fits: impl FnMut(usize) -> bool,
) -> Result<Option<(Window, Vec<(u64, EventId)>)>, bigbrotr_store::Error> {
    let mut part = Window {
        t_from: window.t_to,
        t_to: window.t_to,
    };
    let (mut set, mut length) = (Vec::new(), 3_600);
    while part.t_from > window.t_from {
        let from = window.t_from.max(part.t_from.saturating_sub(length));
        let mut ids = if provenance {
            dedupe::relay_ids(store, from, part.t_from, relay)
                .await?
                .held
        } else {
            let ids = dedupe::stored_ids(store, from, part.t_from).await?;
            ids.into_iter().map(|(at, id, _)| (at, id)).collect()
        };
        let all = ids.len().saturating_add(set.len());
        if all > most {
            if !set.is_empty() {
                break;
            }
            if part.t_from - from > 1 {
                length = (part.t_from - from) / 2;
                continue;
            }
        }
        if !fits(all) {
            if part.is_empty() {
                return Ok(None);
            }
            break;
        }
        ids.append(&mut set);
        set = ids;
        length = (part.t_from - from).saturating_mul(2);
        part.t_from = from;
    }
    Ok(Some((part, set)))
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
    hub: &Hub,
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
    // Before the map: a body whose fallback read is out is in no map yet, and leaves this set only once the map has it.
    let leaving = hub.leaving(ids);
    let map = super::admit::read_map(map);
    Ok(ids
        .iter()
        .filter(|id| seen.insert(**id) && !leaving.contains(id))
        .filter_map(|id| {
            // Its body came since: nothing to fetch. Its row goes with its sighting, which can still wait for the
            // samples of the session (`spot::Claims::hold`), so the row can still be there. So does a copy of a kind
            // at `skip` with its id: present, as at the need split (docs/spec/collect.md#dedupe-map, fill rule 4).
            if map.known_id(id).is_some() || map.skipped(id) {
                return None;
            }
            let attempts = match attempts.get(id) {
                Some(&a) => u8::try_from(a).unwrap_or(fetch::ATTEMPTS),
                // A failure deleted its row, and the id did not fail here: this relay is asked once.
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

/// How step 4 of a probe went, when it asked an id: a relay that serves one after an empty broad answer fails it.
fn broad_result(p: &Probed) -> Option<SpotResult> {
    p.steps.iter().find_map(|step| match *step {
        Step::Ids {
            end, served, asked, ..
        } if asked > 0 => Some(match end {
            _ if served > 0 => SpotResult::Failed,
            StepEnd::Eose => SpotResult::Passed,
            StepEnd::Closed { .. } | StepEnd::Lost | StepEnd::Violation => SpotResult::NotCheckable,
        }),
        _ => None,
    })
}

/// Gives the probe fields `p` what the failed sessions since that probe changed.
fn apply(after: After, p: &mut pg::Probed) {
    p.probe.class = Some(after.class);
    p.depth_limit = after.depth_limit.and_then(|d| i64::try_from(d).ok());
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
pub(crate) mod tests;
