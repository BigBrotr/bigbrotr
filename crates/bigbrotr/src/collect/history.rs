//! The history runner of collect (docs/spec/collect.md#scheduler, #sessions, #nip77, #relays, #class, #backoff): one
//! task that runs the pure functions of `scheduler` on what the store and the actors say, and applies their result.
//!
//! Every `READ_EVERY` (`Setup::every`), and at once when history may start more than before (`flow::Steer::credit`), it
//! reads the registry, the probe fields and the coverage, stops the actor of each relay that is no longer `active`
//! (`registry::stops`), gives the live places (`relays::place`), starts an actor for each relay that has none, also at
//! the start of the role, probes each relay with no class, and runs `plan::next`. Each `plan::Start` becomes
//! `Handle::history`; a NIP-77 session first gets its local set, on a task of its own (`Runner::prepare`).
//!
//! A session starts only when its lists fit the memory of history (`memory::Account`), and while the memory of collect
//! is short (`memory::Guard`) none starts. The local set of a NIP-77 session is one read, newest first, of at most as many
//! ids as it has room for, and its window ends where that list ends (`newest_set`): so nothing is measured before it is
//! read.
//!
//! The spot checks (docs/spec/collect.md#spot-checks) get their ids from `Checker`, on a task of its own: a session
//! that waits for them holds permits (docs/spec/flow.md#idle-pools). A relay whose session failed its check is judged
//! at the first step after the record holds that end (`Runner::judge`): the rules "3 in a row" and "Depth limit" read
//! every history end since its probe, also those before a restart.
//!
//! The admission stage gives the runner the reports of its sessions (`admit::Toward`). A NEG session that
//! reconciled `ok` waits on its wanted ids: `fetch::Fetch` says which relay is asked for each, and `Handle::fetch`
//! asks it; its `unserved::Tally`, which the hub holds, gives its final row. The runner gives the hub the third failure
//! of each id, the stage each wanted id and each sighting. A session that a request that did not go out ends writes
//! `t_from = t_to`, `refused`, `no_credit` or `interrupted` by `Fetched.refused` and `Fetched.budget`. The runner
//! writes the final row through the stage. The `wanted` rows of the bodies are not the runner's: the stage deletes them
//! as the bodies come (`admit::Stage::came`).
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
//! connection gets none, and a relay with bodies to serve keeps its socket for one visit
//! (docs/spec/collect.md#limits, "History sockets").
//!
//! What history still asks a relay (`plan::left`, docs/spec/collect.md#history-asks, #recovery-windows) comes from its
//! closed sessions: `store::coverage::Coverage`, one read of the record at the first step and then the sessions of each
//! epoch once it is acknowledged (`chain::run`), so a step reads no `sessions` row. The runner's own ends
//! count from the moment that they go out (`Runner::sent`), so no window is asked twice while its epoch waits.
//!
//! The recent window of each relay is asked again (`scheduler::revisit`; docs/spec/collect.md#recent-walk): each step
//! starts the revisits that are due before the sessions of history, as their relays get no other one meanwhile. On a
//! task of its own a NIP-77 revisit first gets its local set, and a daily walk the `COUNT` of its relay; then its
//! session starts (`Runner::prepared`).
//!
//! The months that history covered on a NIP-77 relay are compared again (`scheduler::audit`; docs/spec/collect.md#audit),
//! after the revisits that are due and before the sessions of history. The final row of an `ok` audit waits for the read
//! of what it proves gone (`Runner::gone`), so its `gone` and `retention` rows go with it in one epoch.
//!
//! At each step the stage summary gets the relays of the history classes and those that `plan::left` gives a window,
//! also a relay that this step gives no session (paused, in the wait of the ladder, probed); the months that history
//! asks them and those of them that are done; and of the body fetch, the bodies that came and since when the oldest
//! session waits on its wanted ids (docs/spec/flow.md#status).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{Limitation, RelayState};
use bigbrotr_core::permit::Credit;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{Access, Class, EventId, Kind, Method, RelayId, SessionId, Window, refusal};
use bigbrotr_jobs::io::keep::{self, Keep};
use bigbrotr_net::actor::status::{Outcome, Socket};
use bigbrotr_net::actor::{
    self, HistoryAsks, Ids, LocalSet, Report, Retry, SessionEnd, Stop, Stored,
};
use bigbrotr_net::addr::{LIVE_SOCKETS, Reach, Table};
use bigbrotr_net::dial::DialError;
use bigbrotr_net::probe::{End as StepEnd, Probed, Step};
use bigbrotr_net::walk::PAGE_START;
use bigbrotr_store::Store;
use bigbrotr_store::config_log::ConfigStart;
use bigbrotr_store::coverage::{Closed, Coverage, Cut, HistoryEnd, Revisited};
use bigbrotr_store::dedupe::{self, NewestIds};
use bigbrotr_store::governor::Neg;
use bigbrotr_store::pg;
use bigbrotr_store::pg::rows::wanted;
use bigbrotr_store::writer::{Acked, SessionMethod, WantedKeys};
use prometheus_client::metrics::counter::Counter;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::MissedTickBehavior;

use super::admit::{Hub, NegCheck, SharedMap, SpotCheck, Toward};
use super::elsewhere::Elsewhere;
use super::flow::{Acting, Actors, Shares, read_actors};
use super::memory::{self, Charge, Lists};
use super::relays::{self, Candidate, Given, Placement, Reason, Sockets, Standing};
use super::removals::{self, Audited, Proved};
use super::rows::Board;
use super::scheduler::audit;
use super::scheduler::fetch::{self, Fetch, Request, Wanted};
use super::scheduler::ladder::{self, Ladder};
use super::scheduler::plan::{self, Inputs, Start};
use super::scheduler::range::{self, Ranges};
use super::scheduler::registry;
use super::scheduler::revisit;
use super::scheduler::samples::{self, After, Known};
use super::scheduler::share;
use super::scheduler::unserved::{self, Sums};
use super::scheduler::ways::Ways;
use super::spot::{self, Sampled};
use super::stages;
use crate::config::WantedRows;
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
/// The local sets that are read at once: each read goes through every sighting of its window down to where its list ends.
const SET_READS: usize = 4;
/// A session asks the targets of a deletion request at least this long after its relay gave the request first (start
/// value).
const TARGET_AFTER_S: u64 = 3_600;
/// The first session of a relay in a process asks the targets of the requests of this long at most (start value).
const TARGETS_BACK_S: u64 = 7 * 86_400;
/// The prunes of the record are read again after this long, for the audits.
const PRUNES_READ_S: u64 = 3_600;
/// The audits whose rows of what is gone are read at once: the first one of a relay that keeps 30 days can name every id
/// of a month.
const GONE_READS: usize = 2;

/// The addresses of a relay with no live place on any of them are looked up again after this long (start value): a
/// relay can move to another address.
const LOOK_AGAIN: Duration = Duration::from_secs(3_600);
/// The limits that the relays state are read again so often (docs/spec/collect.md#stated-limits).
const STATED_EVERY: Duration = Duration::from_secs(3_600);
/// The session of no actor: `Runner::end_actor` asks its samples for the echo alone.
const NO_SESSION: SessionId = SessionId(u64::MAX);

/// Starts an actor from what collect stored of the relay: with a live part (`true`), or with none, for a relay in socket
/// state `revisit`.
pub(super) type Spawn = Box<dyn Fn(RelayId, RelayUrl, Stored, bool) -> Acting + Send + Sync>;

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
    /// History asks nothing below the bottom that it sets (docs/spec/collect.md#history-asks).
    pub(super) keep: Keep,
    /// The `config_log` row of the file, but its time and its bottom (`Setup::log`).
    pub(super) logged: ConfigStart,
    pub(super) provenance: bool,
    /// `[collect] auth` is on: the actors have a key to answer a challenge with.
    pub(super) auth: bool,
    /// `READ_EVERY` in the role.
    pub(super) every: Duration,
    /// `VISIT` in the role: the most time of a turn of the sweep.
    pub(super) visit: Duration,
    /// `REQUEST_SLOW` in the role.
    pub(super) slow: Duration,
    pub(super) clock: Clock,
    pub(super) wanted: WantedRows,
}

impl Setup {
    /// The first second that history asks at `now`; `None`: it asks nothing.
    pub(super) async fn bottom(
        &self,
        store: &Store,
        now: SystemTime,
    ) -> Result<Option<u64>, bigbrotr_store::Error> {
        let Some(since) = self.since else {
            return Ok(None);
        };
        keep::bottom(store, since, &self.keep, now).await.map(Some)
    }

    /// Writes the `config_log` row of a time from which history asks down to `bottom` (docs/spec/data.md#small-record).
    pub(super) async fn log(
        &self,
        store: &Store,
        at_ms: i64,
        bottom: Option<u64>,
    ) -> Result<(), bigbrotr_store::Error> {
        let row = ConfigStart {
            at_ms,
            since: bottom.unwrap_or(u64::MAX),
            ..self.logged.clone()
        };
        store.log_config(&row).await
    }

    /// The URL of the registry row `url` when collect reads its relay: in the list, or any with `"discovered"`, and in
    /// the networks of the file.
    pub(super) fn reads(&self, url: &str) -> Option<RelayUrl> {
        canonical(url).ok().filter(|u| {
            let listed = self.listed.as_ref();
            listed.is_none_or(|l| l.contains(u.as_str())) && self.networks.contains(&u.network())
        })
    }
}

/// The parts of the role that the runner drives.
pub(super) struct Parts {
    pub(super) store: Arc<Store>,
    /// The first second that history asks, as the start wrote it; `None`: not read, or it asks nothing.
    pub(super) bottom: Option<u64>,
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
    /// The tally of the stage summary.
    pub(super) tally: stages::Tally,
    /// The governor's `neg` (docs/spec/flow.md#neg): at `hold` the plan starts no NIP-77 session. A change of it, or of
    /// the credit, that lets history start more wakes the runner (docs/spec/flow.md#history-start).
    pub(super) neg: watch::Receiver<Neg>,
    /// The `wanted` keys that wait in the writer (`Writer::wanted_keys`): while one waits, the sweep reads no page.
    pub(super) keys: watch::Receiver<WantedKeys>,
    /// What each acknowledged epoch tells (`chain::run`).
    pub(super) acked: mpsc::UnboundedReceiver<Acked>,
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

/// A history session of the runner, from its start to its final row.
struct Run {
    relay: RelayId,
    /// The method that it asks by: `Paged` also for the `refused_size` window of a NIP-77 relay.
    class: Class,
    /// The class of the relay when it began.
    of: Class,
    /// The range that the plan gave. The session asks its newest part when the local set had no room for all of it.
    range: Window,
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
    /// The session is a revisit, no session of the plan.
    revisit: Option<Revisit>,
}

/// An `ok` audit whose rows of what is gone are read: its final row waits for them.
struct Closing {
    end: SessionEnd,
    /// A second of the month that it asked.
    month: u64,
    read: JoinHandle<()>,
}

/// The audits of each relay (docs/spec/collect.md#audit), and the partitions that none asks as a prune took events of
/// them, read at the second `read`: maintain can prune while collect runs (docs/spec/config.md#keep).
struct AuditPlan {
    of_relay: HashMap<RelayId, audit::Audits>,
    pruned: HashSet<u32>,
    read: u64,
}

/// A revisit from its start to its end.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Revisit {
    /// It asks a month that history covered, not the recent window (docs/spec/collect.md#audit).
    audit: bool,
    /// What it is to cover: with its session on a part of it, the rest is asked next.
    window: Window,
    /// The plan clock at its start.
    at: u64,
    /// The host of a daily walk, one of which runs there at a time.
    walks: Option<String>,
    /// The requests that its host has left for a daily walk.
    pages: u64,
}

/// A session that waits for what it needs before its start: a local set, or the `COUNT` of a daily walk.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Coming {
    window: Window,
    /// The class of its relay.
    of: Class,
    /// `None`: a session of the plan.
    revisit: Option<Revisit>,
}

impl Coming {
    /// It asks by NIP-77: only a daily walk does not.
    fn neg(&self) -> bool {
        self.revisit.as_ref().is_none_or(|r| r.walks.is_none())
    }
}

/// What a session gets before its start.
enum Ready {
    /// The newest part of its window whose ids fit, with the local set of the relay there, which has the kinds that the
    /// session asks.
    Set(Window, Vec<(u64, EventId)>, HistoryAsks),
    /// The `COUNT` of its relay, `None` for no count.
    Count(Option<u64>),
    /// Nothing: the set was not read, or no `COUNT` went out (`net::actor::Handle::count`).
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
    /// The methods whose sessions found no memory at the last step.
    lacks: HashSet<Class>,
    runs: BTreeMap<SessionId, Run>,
    fetch: Fetch,
    /// The open body request of each relay.
    asked: HashMap<RelayId, Asked>,
    /// The `wanted` rows of every relay were counted once.
    counted: bool,
    ladder: Ladder,
    ranges: Ranges,
    neg_errors: HashMap<RelayId, u32>,
    /// The relays whose class holds for this run (`probes`).
    classed: HashSet<RelayId>,
    probing: HashSet<RelayId>,
    /// The relays that wait for their probe, the ones with the fewest failed probes in a row first: a probe takes a
    /// socket of the history pool.
    unprobed: BTreeSet<(u32, RelayId)>,
    /// The failed probes and body requests in a row of each relay, with their wait. Not `ladder`: they cover no window,
    /// so they end no run of failed sessions, and a run of failed sessions does not hold the probe that NIP-77 errors ask
    /// for.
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
    /// The audits whose final row waits (`Closing`), and those whose rows are read.
    closing: HashMap<SessionId, Closing>,
    gone_tx: mpsc::UnboundedSender<(SessionId, Option<Proved>)>,
    gone_rx: mpsc::UnboundedReceiver<(SessionId, Option<Proved>)>,
    gone_reads: Arc<Semaphore>,
    /// `None` before the first step that read it, and with provenance `off`.
    audits: Option<AuditPlan>,
    /// What the closed sessions of the record say of each relay; `None` before the first step that read them.
    coverage: Option<Coverage>,
    /// The runner's own ends that went to the stage and whose epoch is not acknowledged.
    sent: BTreeMap<SessionId, Closed>,
    /// The runner's own cut NIP-77 sessions that the last read of `above` did not hold.
    cuts: HashMap<RelayId, Vec<Cut>>,
    served: BTreeMap<RelayId, u64>,
    /// The relays that walk no history at the last read of the registry (`plan::walked_by_reference`).
    walked: HashSet<RelayId>,
    /// The relays that collect reads by the last read of the registry; `None` before the first.
    collected: Option<HashSet<RelayId>>,
    /// The sessions that have not started: they wait for their local set or their `COUNT`.
    coming: HashMap<RelayId, Coming>,
    set_reads: Arc<Semaphore>,
    ready_tx: mpsc::UnboundedSender<(RelayId, Coming, Ready, Charge)>,
    ready_rx: mpsc::UnboundedReceiver<(RelayId, Coming, Ready, Charge)>,
    /// The last revisit of each relay that had one in the last 48 h: of the record at the first step, then as each ends;
    /// `None` before that step.
    revisited: Option<BTreeMap<RelayId, Revisited>>,
    /// Of each relay, the top of its last revisit of all of the recent window (`revisit::whole`) in this run, when no login
    /// was behind its last one: live had a break before the first one.
    wholes: HashMap<RelayId, u64>,
    walks: revisit::Walks,
    /// The relays of the last line about cut daily walks.
    cut_walks: usize,
    /// Sessions whose wanted ids are done: `drain` writes their final rows.
    ready: Vec<SessionId>,
    sweep: Sweep,
    /// The time of the last read of the limits that the relays state, for every actor; `None` before the first.
    stated_at: Option<SystemTime>,
    /// The events of the last closed day by relay, and the time of their last read; `None` before the first.
    gave: (Option<SystemTime>, HashMap<RelayId, u64>),
    /// When this run read the first second that history asks, and that second (`bottom`).
    bottom: (Option<SystemTime>, Option<u64>),
    /// The clock at the last step.
    now: SystemTime,
    spread: RandomState,
}

impl Runner {
    pub(super) fn new(parts: Parts, setup: Setup) -> Runner {
        let (probed_tx, probed_rx) = mpsc::unbounded_channel();
        let (deleted_tx, deleted_rx) = mpsc::unbounded_channel();
        let (gone_tx, gone_rx) = mpsc::unbounded_channel();
        let (ended_tx, ended_rx) = mpsc::unbounded_channel();
        let (looked_tx, looked_rx) = mpsc::unbounded_channel();
        let (ready_tx, ready_rx) = mpsc::unbounded_channel();
        let bottom = parts.bottom;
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
            ranges: Ranges::default(),
            lacks: HashSet::new(),
            runs: BTreeMap::new(),
            fetch: Fetch::default(),
            asked: HashMap::new(),
            counted: false,
            ladder: Ladder::default(),
            neg_errors: HashMap::new(),
            classed: HashSet::new(),
            probing: HashSet::new(),
            unprobed: BTreeSet::new(),
            unreached: Ladder::default(),
            failed: BTreeMap::new(),
            probe_reads: Arc::new(Semaphore::new(PROBE_READS)),
            probed_tx,
            probed_rx,
            deleted_tx,
            deleted_rx,
            closing: HashMap::new(),
            gone_tx,
            gone_rx,
            gone_reads: Arc::new(Semaphore::new(GONE_READS)),
            audits: None,
            coverage: None,
            sent: BTreeMap::new(),
            cuts: HashMap::new(),
            served: BTreeMap::new(),
            walked: HashSet::new(),
            collected: None,
            coming: HashMap::new(),
            set_reads: Arc::new(Semaphore::new(SET_READS)),
            ready_tx,
            ready_rx,
            revisited: None,
            wholes: HashMap::new(),
            walks: revisit::Walks::default(),
            cut_walks: 0,
            ready: Vec::new(),
            sweep: Sweep::default(),
            stated_at: None,
            gave: (None, HashMap::new()),
            bottom: (None, bottom),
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
        let spread = RandomState::new();
        let checker = Checker {
            since_ms: now_ms(),
            targets: HashMap::new(),
            store: Arc::clone(&self.parts.store),
            hub: self.parts.hub.clone(),
            actors: Arc::clone(&self.parts.actors),
            provenance: self.setup.provenance,
            pools: Elsewhere::new(Arc::clone(&self.parts.store), spread.hash_one("pools")),
            spread,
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
                // No step once the stop came: its reads can take seconds.
                _ = tick.tick(), if stop.is_empty() => self.step().await,
                Ok(()) = self.parts.neg.changed(), if history && stop.is_empty() => self.step().await,
                Some(t) = self.parts.toward.recv() => self.toward(t).await,
                Some((relay, probed)) = self.probed_rx.recv() => self.probed(relay, probed).await,
                Some(session) = self.deleted_rx.recv() => self.deleted(session).await,
                Some((session, proved)) = self.gone_rx.recv() => self.proved(session, proved).await,
                Some((relay, coming, ready, charge)) = self.ready_rx.recv() => {
                    let started = self.prepared(relay, coming, ready, charge).await;
                    if started && self.room_is_back() && stop.is_empty() {
                        self.step().await;
                    }
                }
                Some(relay) = self.ended_rx.recv() => self.actor_ended(relay).await,
                Some(acked) = self.parts.acked.recv() => self.acknowledged(acked),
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
        let closing: Vec<SessionId> = self.closing.keys().copied().collect();
        for session in closing {
            self.proved(session, None).await;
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
        while let Ok(acked) = self.parts.acked.try_recv() {
            self.acknowledged(acked);
        }
        let now = (self.setup.clock)();
        self.now = now;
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
        if let Some(since) = self.bottom().await {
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

    /// Takes what an acknowledged epoch tells. Before the read of the coverage its sessions are in the record that this
    /// read takes, and one that comes twice changes nothing.
    fn acknowledged(&mut self, acked: Acked) {
        self.parts.shares.read(&acked.unsure);
        for s in acked.closed {
            self.sent.remove(&s.id);
            if let Some(coverage) = &mut self.coverage {
                coverage.add(&s);
            }
        }
    }

    /// A body request is late when its relay answers it for `Setup::slow`, and when its dial waits for a connection:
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
        let turns = self.turns(&collected).await;
        let mut start = Vec::new();
        for relay in turns {
            let Some((url, host)) = collected.remove(&relay) else {
                continue;
            };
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
        self.state_again().await;
        self.started = true;
        let placed = &self.placed;
        let placed = |r| placed.live.contains(&r) || placed.revisit.contains_key(&r);
        self.ladder.retain(placed);
        self.ranges.retain(placed);
        // An answer to its live part or to a session ends the run of a relay too (docs/spec/collect.md#backoff).
        let actors = read_actors(&self.parts.actors);
        let up = |r| actors.get(&r).map(|a| a.status().outcome) == Some(Some(Outcome::Answered));
        self.unreached.retain(|r| placed(r) && !up(r));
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
                seed: self.setup.seeds.get(url.as_str()).copied(),
            });
        }
        let budget = self.setup.sockets.split(candidates.len()).live;
        let placed = relays::place(&candidates, budget, LIVE_SOCKETS);
        self.full.retain(|r, _| !placed.live.contains(r));
        placed
    }

    /// The order in which `collected` connect, which the table of the pace gets too: it holds at a start and after a cut
    /// of the network (docs/spec/collect.md#limits, "The order of the turns"). The number of a day is read again each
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
            seed: self.setup.seeds.get(url.as_str()).copied(),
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
        let probes = self.parts.store.probes(&ids).await?;
        let probes: HashMap<RelayId, _> = probes.into_iter().map(|p| (p.relay, p)).collect();
        let stated = self.stated(&ids).await;
        for (relay, url, live) in new {
            let probed = probes.get(&relay);
            let mut stored = Stored {
                gap_from_ms: None,
                broad_filters_refused: probed
                    .is_some_and(|p| p.probe.broad_filters_refused == Some(true)),
                // With a key each start of the actor asks once: the user can have changed what the relay grants it.
                shut: !self.setup.auth
                    && probed.is_some_and(|p| p.probe.auth_required == Some(true)),
                history_filter: probed
                    .and_then(|p| p.probe.history_filter)
                    .map(probe::filter_of),
                ladder: probed
                    .and_then(|p| p.backoff.as_ref())
                    .map_or_else(actor::Ladder::default, ladder_of),
                page: probed.and_then(|p| p.page),
                stated: stated.get(&relay).copied().unwrap_or_default(),
            };
            if live {
                stored.gap_from_ms = match self.parts.board.gap_of(relay) {
                    Some(from) => from,
                    None => self.parts.store.cursor(relay).await?,
                };
                self.parts.board.gap(relay, stored.gap_from_ms);
            }
            if self.started {
                tracing::debug!(relay_id = relay.0, live, "relay active: its actor starts");
            }
            let actor = (self.parts.spawn)(relay, url, stored, live);
            self.parts
                .actors
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(relay, actor);
        }
        Ok(())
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

    /// The first second that history asks, read again each `STATED_EVERY`: a round announces and removes months while
    /// collect runs, and a duration moves with the calendar. While it cannot be read the last one stays; `None` before
    /// the first read, and when history asks nothing.
    async fn bottom(&mut self) -> Option<u64> {
        let (read, was) = self.bottom;
        if read.is_none_or(|at| self.now >= at + STATED_EVERY) {
            match self.read_bottom(was).await {
                Ok(bottom) => self.bottom = (Some(self.now), bottom),
                Err(e) => {
                    tracing::warn!(error = %e, "the first month of history is not read; read again at the next step");
                }
            }
        }
        self.bottom.1
    }

    /// The bottom now. One that differs from the last, `was`, goes into `config_log`, where each coverage reads it.
    async fn read_bottom(&self, was: Option<u64>) -> Result<Option<u64>, bigbrotr_store::Error> {
        let store = &self.parts.store;
        let bottom = self.setup.bottom(store, self.now).await?;
        if was.is_some() && was != bottom {
            self.setup.log(store, unix_ms(self.now), bottom).await?;
        }
        Ok(bottom)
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

    /// The stopped actor of `relay` has ended, and the stage has taken its reports: the actor that the last read of the
    /// registry wants starts. An error leaves the relay without one until the next read. The sessions that waited in the
    /// queue of the actor went with it, unasked: they have no row and no end to come. The end of one that it began can
    /// still wait in the stage.
    async fn actor_ended(&mut self, relay: RelayId) {
        let hub = &self.parts.hub;
        self.runs.retain(|session, run| {
            let lost = run.relay == relay && hub.queued(*session);
            if lost {
                hub.end(*session);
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
        self.coming.remove(&stop.relay);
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
                cut: false,
                reply,
            };
            if stage.send(samples).await.is_ok() {
                let _ = echo.await;
            }
            let _ = ended.send(relay);
        });
    }

    /// How history can reach `relay` now, with its host; `None`: it has no actor. Nothing dials a relay that is down,
    /// and nothing asks one that a fault of this installation holds (docs/spec/collect.md#own-fault).
    fn reach(&self, relay: RelayId) -> Option<(Reach, String)> {
        if !read_actors(&self.parts.actors).contains_key(&relay) {
            return None;
        }
        let url = self.parts.board.url(relay)?;
        let held = read_actors(&self.parts.actors)
            .get(&relay)
            .is_some_and(|a| a.is_held());
        let reach = match self.parts.table.reach(&url) {
            _ if held => Reach::Wait,
            Reach::Dial(_) if self.down(relay) => Reach::Wait,
            reach => reach,
        };
        Some((reach, url.host().to_owned()))
    }

    /// Whether the last new connection of `relay` failed and the wait of its failed probes and body requests runs
    /// (docs/spec/collect.md#history-reach). A relay that answered since is up, whatever waits. The wait of its live part
    /// says nothing here: it has other causes too, and history can find a relay that is back before it ends.
    fn down(&self, relay: RelayId) -> bool {
        let now_ms = u64::try_from(unix_ms(self.now)).unwrap_or(0);
        self.failed_dial(relay).is_some() && self.unreached.waits(relay, now_ms)
    }

    /// Whether a fault of this installation is between it and `relay` now.
    fn own_fault(&self, relay: RelayId) -> bool {
        let actors = read_actors(&self.parts.actors);
        actors.get(&relay).is_some_and(|a| a.own_fault().is_some())
    }

    /// The state of the live socket of `relay`, when its last new connection failed.
    fn failed_dial(&self, relay: RelayId) -> Option<Socket> {
        let actors = read_actors(&self.parts.actors);
        let status = actors.get(&relay)?.status();
        matches!(status.outcome, Some(Outcome::Failed(_))).then_some(status.socket)
    }

    /// A probe or a body request of `relay` ended: with `answered` it ends the run of the failed ones, else it adds to it
    /// when the last new connection of the relay failed and no fault of this installation holds.
    fn reached(&mut self, relay: RelayId, answered: bool) {
        let at_ms = u64::try_from(unix_ms(self.now)).unwrap_or(0);
        let end = ladder::End {
            at_ms,
            status: if answered {
                Status::Ok
            } else {
                Status::Interrupted
            },
            of: ladder::Of::Other,
            covered: answered,
            own_close: self.failed_dial(relay).is_some() && !self.own_fault(relay),
            spread: self.spread(relay, at_ms),
        };
        self.unreached.end(relay, end);
        if end.own_close && !answered {
            tracing::debug!(
                relay_id = relay.0,
                failures = self.unreached.failures(relay),
                "relay not reached"
            );
        }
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
            .chain(self.coming.keys().copied())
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

    /// The probe fields of the running relays; probes each relay with no class, an old probe, a run of NIP-77 errors,
    /// or with a key the class `live` of an earlier run (docs/spec/collect.md#class).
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
            let class = p.and_then(|p| p.probe.class);
            // A class that says that the relay gives no history can come from a run with no key, or from before the
            // relay let the key read: with one it holds for a run, as the answer to live (`Stored::shut`).
            let unasked =
                self.setup.auth && class == Some(Class::Live) && !self.classed.contains(&relay);
            if class.is_some() && !unasked {
                self.classed.insert(relay);
            }
            let due = class.is_none()
                || old
                || unasked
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
    /// connection.
    fn probe_next(&mut self, now: SystemTime) {
        // At credit 0 no step of a probe goes out.
        if self.parts.credit.get() == 0 {
            return;
        }
        let mut ways = self.ways(self.unprobed.iter().map(|(_, r)| *r));
        while ways.places() > 0
            && let Some((_, relay)) = self.unprobed.pop_first()
        {
            let url = self.parts.board.url(relay);
            let paused = url.is_some_and(|u| self.parts.table.paused(&u).is_some());
            let waits = self.failed_dial(relay) == Some(Socket::Backoff);
            if !paused && !waits && ways.take(relay) {
                self.probe(relay, now);
            }
        }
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
        self.reached(relay, probed.is_some());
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
                self.classed.insert(relay);
                self.failed.remove(&relay);
                self.neg_errors.remove(&relay);
                self.ranges.probed(relay);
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
        if self.coverage.is_none() {
            self.coverage = Some(self.parts.store.coverage(now).await?);
        }
        let recent = clock.saturating_sub(revisit::RECENT_S);
        if self.revisited.is_none() {
            let since = UNIX_EPOCH + Duration::from_secs(recent);
            self.revisited = Some(self.parts.store.revisits(since).await?);
        }
        if let Some(revisited) = &mut self.revisited {
            revisited.retain(|_, r| r.started >= recent);
        }
        self.wholes.retain(|_, top| *top >= recent);
        if self.setup.provenance {
            let plan = self.audits.take();
            self.audits = Some(self.audit_plan(plan, clock).await?);
        }
        let actors: Vec<RelayId> = read_actors(&self.parts.actors).keys().copied().collect();
        let placed = |r: &RelayId| actors.contains(r) || self.ending.contains_key(r);
        self.cuts.retain(|r, _| placed(r));
        let mut relays = Vec::new();
        // The relays that this step may give a session: none in its host pause, whose session would wait for a new
        // connection, in the wait of the ladder, probed, or with a late request, behind which a session would wait. While
        // the governor holds new NIP-77 sessions, the plan gives a NIP-77 relay only a walk that adds no `wanted` row
        // (`Inputs::nip77`; docs/spec/flow.md#neg).
        let mut asked = HashSet::new();
        let mut held_hosts = HashMap::new();
        if let Some(coverage) = &mut self.coverage {
            self.served = coverage.served(now);
        }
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
            let can = ways.can(relay);
            let held = self.parts.board.url(relay).filter(|u| {
                let waits = !(can || self.down(relay) || self.own_fault(relay));
                waits || self.parts.table.paused(u).is_some()
            });
            if let Some(u) = &held {
                held_hosts.insert(relay, u.host().to_owned());
            } else if can
                && !(self.probing.contains(&relay)
                    || self.asked.get(&relay).is_some_and(|a| a.late)
                    || self.ladder.waits(relay, u64::try_from(now_ms).unwrap_or(0)))
            {
                asked.insert(relay);
            }
            let sent = self.sent.values().filter(|s| s.relay == relay);
            let of = self
                .coverage
                .as_ref()
                .map(|c| c.of(relay, sent))
                .unwrap_or_default();
            let rows = self.parts.board.wanted_rows(relay);
            relays.push(plan::Relay {
                id: relay,
                class,
                top: of.top(),
                served: self.served.get(&relay).copied().unwrap_or(0),
                room: share::starts(self.setup.wanted, rows, all.saturating_sub(rows)),
                depth_limit: p.depth_limit.and_then(|d| u64::try_from(d).ok()),
                covered: of.covered,
                revisited: of.revisited,
                broad_filters: p.probe.broad_filters_refused == Some(true),
                probed_at: p.probe.probed_at.map(unix_ms),
                refused: of.refused,
                recovered: of.recovered,
                range: self.ranges.of(relay),
                walks_history: !self.walked.contains(&relay),
            });
        }
        let (relays, live): (Vec<_>, Vec<_>) =
            relays.into_iter().partition(|r| r.class != Class::Live);
        let mut inputs = Inputs {
            clock,
            since,
            relays,
            busy: (self.runs.values().map(|r| r.relay))
                .chain(self.coming.keys().copied())
                .collect(),
            credit: self.parts.credit.get(),
            ways,
            nip77: *self.parts.neg.borrow() == Neg::MayStart,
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
        let mut months = plan::Months::default();
        for relay in &inputs.relays {
            months += plan::months(relay, &inputs);
        }
        self.parts.tally.history(
            inputs.relays.iter().map(|r| r.id).collect(),
            left.keys().copied().collect(),
            holding,
            months,
        );
        let of_revisits = self.revisit(&mut inputs, &live, &left, &mut asked);
        let mut relays = std::mem::take(&mut inputs.relays);
        relays.retain(|r| asked.contains(&r.id));
        for r in &mut relays {
            self.ladder
                .turn(r, &inputs, u64::try_from(now_ms).unwrap_or(0));
        }
        inputs.relays = relays;
        let mut lacks = HashSet::new();
        for start in plan::next(&inputs) {
            // The sessions come in the order of the plan: one that has no room is not passed by a smaller one, or a
            // large relay would never have its turn.
            if lacks.contains(&start.class) {
                continue;
            }
            let of = inputs.relays.iter().find(|r| r.id == start.relay);
            let of = of.map_or(start.class, |r| r.class);
            if !self.start(&start, of).await {
                lacks.insert(start.class);
            }
        }
        lacks.extend(of_revisits);
        self.lacks = lacks;
        Ok(())
    }

    /// The first second of `month` that history asks, after the first read of the bottom.
    fn asks_from(&self, month: Partition) -> u64 {
        month.start().max(self.bottom.1.unwrap_or(0))
    }

    /// `plan` at `clock`: read from the record when there is none, its partitions again after `PRUNES_READ_S`.
    async fn audit_plan(
        &self,
        plan: Option<AuditPlan>,
        clock: u64,
    ) -> Result<AuditPlan, bigbrotr_store::Error> {
        let of_relay = match plan {
            Some(p) if p.read.saturating_add(PRUNES_READ_S) > clock => return Ok(p),
            Some(p) => Some(p.of_relay),
            None => None,
        };
        let until_now = Window {
            t_from: 0,
            t_to: clock.saturating_add(1),
        };
        let months: Vec<Partition> = until_now.months().collect();
        let store = &self.parts.store;
        let of_relay = match of_relay {
            Some(of_relay) => of_relay,
            None => {
                let from = UNIX_EPOCH + Duration::from_secs(clock.saturating_sub(audit::ROUND_S));
                let bottoms: Vec<u64> = months.iter().map(|m| self.asks_from(*m)).collect();
                let mut of_relay: HashMap<RelayId, audit::Audits> = HashMap::new();
                for (relay, bottom, started) in store.compared_since(from, &bottoms).await? {
                    let audits = of_relay.entry(relay).or_default();
                    audits.passed(Partition::of(bottom), started, clock);
                }
                of_relay
            }
        };
        let (mut pruned, below) = store.pruned_partitions().await?;
        let of_kinds = months.iter().map(|m| m.value());
        pruned.extend(of_kinds.filter(|p| *p < below));
        Ok(AuditPlan {
            of_relay,
            pruned,
            read: clock,
        })
    }

    /// Starts the history session `start` of a relay whose class is `of`, or the read of its local set; `false` when
    /// the memory of the sessions has no room for it now: a later step starts it.
    async fn start(&mut self, start: &Start, of: Class) -> bool {
        let &Start {
            relay,
            window,
            class,
        } = start;
        let alone = self.alone(class, false);
        let Some((charge, most)) = self.charge(relay, class, alone) else {
            return false;
        };
        if class == Class::Nip77 {
            let coming = Coming {
                window,
                of,
                revisit: None,
            };
            self.prepare(relay, coming, charge, most);
        } else {
            self.launch(relay, (window, window), (class, of), None, charge, None)
                .await;
        }
        true
    }

    /// No other session of the method of `class` has its actor at work or its set in the making: of the revisits, or of
    /// history without `revisit`. Such a one starts whatever memory the others hold, so neither the sessions that only
    /// wait for their bodies, for days maybe, nor those of the other kind stop it for good.
    fn alone(&self, class: Class, revisit: bool) -> bool {
        let neg = class == Class::Nip77;
        let comes = |c: &Coming| c.revisit.is_some() == revisit && c.neg() == neg;
        let works = |r: &Run| {
            r.ended.is_none() && r.revisit.is_some() == revisit && (r.class == Class::Nip77) == neg
        };
        !self.coming.values().any(comes) && !self.runs.values().any(works)
    }

    /// What a session of `relay` by the method of `class` takes at its start, and the most ids of its local set; `None`:
    /// the memory of the sessions has no room for it now.
    fn charge(&self, relay: RelayId, class: Class, alone: bool) -> Option<(Charge, usize)> {
        let account = self.parts.hub.account();
        let of = match class {
            Class::Nip77 => Lists::Neg,
            Class::Paged | Class::Live => Lists::Walks,
        };
        let mut charge = account.charge(of);
        let most = match of {
            Lists::Neg => charge.set_room(alone),
            Lists::Walks => charge.starts(memory::WALK, alone).then_some(0),
        };
        if most.is_none() && !self.lacks.contains(&class) {
            tracing::debug!(
                relay_id = relay.0,
                ?class,
                held = account.lists(of),
                "history waits for memory of its sessions"
            );
        }
        most.map(|most| (charge, most))
    }

    /// Gives a session of `relay` on `window`, all or the newest part of `range`, to its actor, by the method of the
    /// first class; the second is that of the relay. `local` is the local set of a NIP-77 session, which `charge`
    /// counts. `false`: the relay has no actor, or the cut sessions above the window were not read; a later step starts
    /// it.
    async fn launch(
        &mut self,
        relay: RelayId,
        (window, range): (Window, Window),
        (class, of): (Class, Class),
        local: Option<(Vec<(u64, EventId)>, HistoryAsks)>,
        mut charge: Charge,
        revisit: Option<Revisit>,
    ) -> bool {
        if let Some((set, _)) = &local {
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
        let local = local.map(|(ids, asks)| {
            let board = &self.parts.board;
            let own = board.wanted_rows(relay);
            let cap = share::cap(self.setup.wanted, board.wanted_all().saturating_sub(own));
            LocalSet {
                ids,
                asks: Some(asks),
                room: actor::Room {
                    ids: cap.saturating_sub(own).min(hub.for_wanted(session)),
                    first: above.and_then(|(_, first)| first),
                },
            }
        });
        let sent = read_actors(&self.parts.actors)
            .get(&relay)
            .map(|h| match &revisit {
                Some(r) if r.audit => h.audit(window, session, local.unwrap_or_default()),
                Some(r) => h.recent(window, class, session, local, r.pages),
                None => h.history(window, class, session, local),
            });
        if sent.is_none() {
            self.parts.hub.end(session);
            return false;
        }
        tracing::debug!(
            relay_id = relay.0,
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
                range,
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

    /// Starts the revisits that are due, then the audits, before the sessions of the plan: each takes its place in
    /// `inputs`, its memory and its relay out of `asked`, as does one that runs. `live` holds the relays of class `live`,
    /// `left` what history still asks: while there is some, the audits take at most half of the history pool. The relays
    /// come in the order of the plan, and one that waits for its turn waits for the next step. Returns the methods that had
    /// no memory for one.
    fn revisit(
        &mut self,
        inputs: &mut Inputs,
        live: &[plan::Relay],
        left: &BTreeMap<RelayId, Window>,
        asked: &mut HashSet<RelayId>,
    ) -> HashSet<Class> {
        let mut lacks = HashSet::new();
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
        let coming = self.coming.iter().map(|(r, c)| (*r, c.revisit.as_ref()));
        let runs = (self.runs.values()).filter(|r| r.revisit.is_some());
        for (relay, revisit) in coming.chain(runs.map(|r| (r.relay, r.revisit.as_ref()))) {
            asked.remove(&relay);
            hosts.extend(revisit.and_then(|r| r.walks.clone()));
        }
        if inputs.credit == 0 {
            return lacks;
        }
        let runs: HashSet<RelayId> = self.runs.values().map(|r| r.relay).collect();
        let may: Vec<&plan::Relay> = inputs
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
            .collect();
        let mut audits = self.audits.take();
        let mut due: Vec<(&plan::Relay, Window, bool)> = may
            .into_iter()
            .filter_map(|r| {
                let revisited = self.revisited.as_ref().and_then(|all| all.get(&r.id));
                let of_history = left.contains_key(&r.id);
                let last = revisit::Last::of(r, revisited, of_history);
                let whole = self.wholes.get(&r.id).copied();
                let last = revisit::Last {
                    whole: whole.filter(|top| self.live_reads(r.id, *top, last.top)),
                    ..last
                };
                let recent = revisit::due(r.class, self.live_brings(r.id, r.class), last, clock);
                if let Some(window) = recent {
                    return Some((r, window, false));
                }
                let plan = audits.as_mut().filter(|_| r.class == Class::Nip77)?;
                let is_pruned = |month: Partition| plan.pruned.contains(&month.value());
                let audits = plan.of_relay.entry(r.id).or_default();
                let window = audits.due(r, inputs.since, is_pruned, of_history, clock)?;
                Some((r, window, true))
            })
            .collect();
        self.audits = audits;
        due.sort_by_key(|(r, _, audit)| (*audit, !inputs.ways.visits(r.id), r.served, r.id));
        // Every month can be due at once, on every relay: while history has a backlog on one, it keeps half of its pool.
        let mut free = if left.is_empty() {
            usize::MAX
        } else {
            (self.history_pool() / 2)
                .max(1)
                .saturating_sub(self.auditing())
        };
        for (r, window, audit) in due {
            if audit && free == 0 {
                break;
            }
            let host = (r.class != Class::Nip77)
                .then(|| self.parts.board.url(r.id))
                .flatten()
                .map(|url| url.host().to_owned());
            let pages = match (&host, self.parts.board.url(r.id)) {
                (Some(host), Some(url)) => {
                    let pace = u64::from(self.parts.table.pace_of(&url));
                    self.walks.left(host, revisit::quarter(pace), clock)
                }
                _ => 0,
            };
            if host
                .as_ref()
                .is_some_and(|h| pages == 0 || hosts.contains(h))
                || !inputs.ways.fits(r.id)
            {
                continue;
            }
            let class = host.as_ref().map_or(Class::Nip77, |_| Class::Paged);
            let alone = self.alone(class, true);
            let Some((charge, most)) = self.charge(r.id, class, alone) else {
                lacks.insert(class);
                continue;
            };
            inputs.ways.take(r.id);
            free = free.saturating_sub(usize::from(audit));
            asked.remove(&r.id);
            hosts.extend(host.clone());
            let revisit = Revisit {
                audit,
                window,
                at: clock,
                walks: host,
                pages,
            };
            let coming = Coming {
                window,
                of: class,
                revisit: Some(revisit),
            };
            self.prepare(r.id, coming, charge, most);
        }
        lacks
    }

    /// The audits that have a place of the history pool, or wait for their local set with one.
    fn auditing(&self) -> usize {
        let coming = self.coming.values().filter_map(|c| c.revisit.as_ref());
        let runs = self.runs.values().filter(|r| r.ended.is_none());
        let of_runs = runs.filter_map(|r| r.revisit.as_ref());
        coming.chain(of_runs).filter(|r| r.audit).count()
    }

    /// Whether live has read `relay` with no break since `second`, so each event that came to it since then came to
    /// collect too, also with an older date (docs/spec/collect.md#hourly-window). A relay that gave no event since `top`,
    /// the top of its last revisit, is not known to send any: it can answer each ping and be mute.
    fn live_reads(&self, relay: RelayId, second: u64, top: Option<u64>) -> bool {
        let ms = |s: u64| i64::try_from(s.saturating_mul(1000)).unwrap_or(i64::MAX);
        let (since, top) = (ms(second), ms(top.map_or(second, |t| t.max(second))));
        let status = read_actors(&self.parts.actors)
            .get(&relay)
            .map(|a| a.status());
        status.is_some_and(|s| {
            !s.limit_zero_ignored
                && s.live_since_ms.is_some_and(|began| began <= since)
                && s.live_event_at_ms.is_some_and(|at| at >= top)
        })
    }

    /// Whether a relay that is not of class `nip77` needs no daily walk: it has a live place, and as a `paged` relay it
    /// does not ignore `limit:0` (docs/spec/collect.md#live).
    fn live_brings(&self, relay: RelayId, class: Class) -> bool {
        self.placed.live.contains(&relay)
            && !(class == Class::Paged
                && read_actors(&self.parts.actors)
                    .get(&relay)
                    .is_some_and(|a| a.status().limit_zero_ignored))
    }

    /// Gets what `coming` needs before its session, on a task of its own: its local set of at most `most` ids
    /// (`newest_set`), or the `COUNT` of its relay. `charge` is what the session takes so far, and goes with what the task
    /// got.
    fn prepare(&mut self, relay: RelayId, coming: Coming, charge: Charge, most: usize) {
        self.coming.insert(relay, coming.clone());
        let tx = self.ready_tx.clone();
        let window = coming.window;
        if !coming.neg() {
            let counted = read_actors(&self.parts.actors)
                .get(&relay)
                .map(|h| h.count(window));
            tokio::spawn(async move {
                let ready = match counted {
                    Some(counted) => counted.await.map_or(Ready::Nothing, Ready::Count),
                    None => Ready::Nothing,
                };
                let _ = tx.send((relay, coming, ready, charge));
            });
            return;
        }
        let (store, reads) = (Arc::clone(&self.parts.store), Arc::clone(&self.set_reads));
        let provenance = self.setup.provenance;
        let asks = read_actors(&self.parts.actors)
            .get(&relay)
            .map(|h| h.asks());
        tokio::spawn(async move {
            let Some(asks) = asks else {
                let _ = tx.send((relay, coming, Ready::Nothing, charge));
                return;
            };
            let _read = reads.acquire().await;
            let ready = match newest_set(&store, window, relay, provenance, asks.kinds(), most)
                .await
            {
                Ok(set) => {
                    let from = window.t_from.max(set.from);
                    let part = Window {
                        t_from: from,
                        ..window
                    };
                    Ready::Set(part, set.ids, asks)
                }
                Err(e) => {
                    tracing::warn!(error = %e, relay_id = relay.0, "local set not read; the session waits for the next step");
                    Ready::Nothing
                }
            };
            let _ = tx.send((relay, coming, ready, charge));
        });
    }

    /// The session of `coming` starts: a NIP-77 one on the part of its window that `ready` has the set of, a daily walk on
    /// the part that the quarter of its host leaves (`revisit::part`). In a pause of the host that came since, and at
    /// credit 0, none starts, as in the plan. A `COUNT` that did not go out for a failed dial is a failure of the
    /// history wait, but for a fault of this installation. `false`: none started.
    async fn prepared(
        &mut self,
        relay: RelayId,
        coming: Coming,
        ready: Ready,
        charge: Charge,
    ) -> bool {
        // Another one, or none: the actor that this one asked has stopped.
        if self.coming.get(&relay) != Some(&coming) {
            return false;
        }
        self.coming.remove(&relay);
        let paused = |u| self.parts.table.paused(&u).is_some();
        let may = self.parts.credit.get() > 0 && !self.parts.board.url(relay).is_some_and(paused);
        let Coming {
            window,
            of,
            revisit,
        } = coming;
        match (ready, revisit) {
            (Ready::Set(part, set, asks), revisit) if may => {
                let class = (Class::Nip77, of);
                let local = Some((set, asks));
                self.launch(relay, (part, window), class, local, charge, revisit)
                    .await
            }
            (Ready::Count(count), Some(revisit)) if may => {
                self.walk(relay, revisit, count, charge).await;
                true
            }
            (Ready::Nothing, Some(revisit))
                if revisit.walks.is_some() && !self.own_fault(relay) =>
            {
                let failed = read_actors(&self.parts.actors)
                    .get(&relay)
                    .is_some_and(|a| matches!(a.status().outcome, Some(Outcome::Failed(_))));
                let nothing = Window {
                    t_from: window.t_to,
                    ..window
                };
                let of = ladder::Of::Revisit(nothing);
                self.ladder_end(relay, Status::Interrupted, of, (false, failed));
                self.revisited(
                    (relay, Access::Anon),
                    &revisit,
                    Status::Interrupted,
                    nothing,
                );
                false
            }
            _ => false,
        }
    }

    /// A NIP-77 session had no room at the last step, and every set of that step is read: each took the room of the most
    /// ids that it could have, and has given back what it did not need.
    fn room_is_back(&self) -> bool {
        self.lacks.contains(&Class::Nip77) && !self.coming.values().any(Coming::neg)
    }

    /// The daily walk `revisit` starts on the part that the quarter of its host leaves of its `count`.
    async fn walk(
        &mut self,
        relay: RelayId,
        mut revisit: Revisit,
        count: Option<u64>,
        charge: Charge,
    ) {
        let page = read_actors(&self.parts.actors)
            .get(&relay)
            .and_then(|a| a.status().page);
        let page = page.map_or(PAGE_START, |cut| usize::try_from(cut).unwrap_or(usize::MAX));
        let Some((part, pages)) = revisit::part(revisit.window, count, page, revisit.pages) else {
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
        let class = (Class::Paged, Class::Paged);
        self.launch(relay, (part, part), class, None, charge, Some(revisit))
            .await;
    }

    /// The last revisit of `relay` is `revisit`, which read by `access`, ended `status` and covered `written`
    /// (`revisit::Last`).
    fn revisited(
        &mut self,
        (relay, access): (RelayId, Access),
        revisit: &Revisit,
        status: Status,
        written: Window,
    ) {
        let last = Revisited {
            status,
            asked: revisit.window,
            written,
            started: revisit.at,
            ended: unix_s(self.now),
        };
        match revisit::whole(&last) {
            // The hourly NIP-77 revisits read with no login: what came behind one says nothing of their window.
            _ if access == Access::Auth => {
                self.wholes.remove(&relay);
            }
            Some(top) => {
                self.wholes.insert(relay, top);
            }
            None => {}
        }
        self.revisited.get_or_insert_default().insert(relay, last);
    }

    /// The audit `revisit` of `relay` ended `status` and covered `written`.
    fn audited(&mut self, relay: RelayId, revisit: &Revisit, status: Status, written: Window) {
        let end = audit::End::of(status, written);
        let ran = (revisit.at, unix_s((self.setup.clock)()));
        if let Some(plan) = &mut self.audits {
            let audits = plan.of_relay.entry(relay).or_default();
            audits.ended(revisit.window, ran, end);
        }
    }

    /// A NIP-77 session of the history of `relay` compared `window`, or the relay refused it: it is a pass over each month
    /// down to whose bottom it went.
    fn compared(&mut self, relay: RelayId, window: Window, started: u64) {
        let now = unix_s(self.now);
        let mut months: Vec<Partition> = window.months().collect();
        months.retain(|m| window.contains(self.asks_from(*m)));
        if let Some(plan) = &mut self.audits {
            let audits = plan.of_relay.entry(relay).or_default();
            (months.into_iter()).for_each(|m| audits.passed(m, started, now));
        }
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
        }
    }

    /// The actor ended a session. A NEG session that reconciled `ok` with wanted ids waits on them, and one that
    /// failed a check on the delete of its void rows; every other session writes its final row now.
    async fn ended(&mut self, e: SessionEnd) {
        let own_fault = self.own_fault(e.relay);
        let Some(run) = self.runs.get_mut(&e.session) else {
            return;
        };
        if e.status == Status::Interrupted && !run.stopped && !own_fault {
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
        if void.is_none() && ids.is_empty() {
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

    /// The final row of a session, through the stage; then the ladder and the range of the relay get its end.
    async fn finish(&mut self, session: SessionId, mut e: SessionEnd) {
        let Some(run) = self.runs.remove(&session) else {
            return;
        };
        // Out of the hub first: no failure and no sighting reaches the Tally after its count.
        let tally = self.parts.hub.tally(session).unwrap_or_default();
        let (wants, tally_oldest) = (tally.wants(), tally.oldest());
        if e.method == Method::Neg {
            let end = tally.end(e.status, e.window, e.asked_from, &self.parts.unserved);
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
        let audited = self.parts.hub.take_audited(session);
        let covered = !e.window.is_empty();
        let history = run.revisit.is_none();
        // The stage writes no row of a session that asked nothing and covers nothing.
        if e.asked || covered {
            let sent = Closed {
                id: session,
                relay: run.relay,
                method: match e.method {
                    Method::Neg => SessionMethod::Neg,
                    _ => SessionMethod::Req,
                },
                status: e.status,
                revisit: !history,
                retry: e.retry.is_some(),
                since: Some(e.asked_from),
                window: e.window,
                started_ms: e.started_ms,
                ended_ms: e.ended_ms,
                bytes: e.bytes,
            };
            self.sent.insert(session, sent);
        }
        if covered && e.method == Method::Neg && e.status == Status::NoCredit {
            self.parts.hub.widen(run.relay, self.setup.wanted.per_relay);
            self.cuts.entry(run.relay).or_default().push(Cut {
                window: e.window,
                missing: e.missing,
                remote_ids: e.remote_ids,
                ended_ms: e.ended_ms,
            });
        }
        tracing::debug!(
            relay_id = run.relay.0,
            session = session.0,
            status = e.status.as_str(),
            t_from = e.window.t_from,
            t_to = e.window.t_to,
            missing = e.missing,
            "history session ends"
        );
        let retry = e.retry;
        // The `AUTH` did not go out, or nobody read its answer: the relay said nothing of the window.
        let unread = matches!(retry, Some(Retry::Clock | Retry::Unread));
        let status = if unread {
            Status::Interrupted
        } else {
            e.status
        };
        // A fault of this installation left the window with no answer: it is asked again as soon as that is over.
        let unanswered =
            !covered && status == Status::Interrupted && (unread || self.own_fault(run.relay));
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
            // The session behind the login asks the window once more, and says how it went; and what a fault of this
            // installation cut is due at once.
            let is_last = !matches!(retry, Some(Retry::Auth(_))) && !unanswered;
            if is_last && revisit.audit {
                self.audited(run.relay, &revisit, status, e.window);
            } else if is_last {
                self.revisited((run.relay, e.access), &revisit, status, e.window);
            }
        }
        let (written, asked, pages) = (e.window, e.asked, e.pages);
        // A range of several months that covers nothing says nothing of the relay, but for forged or false data: the
        // newest month is asked at once, and its end counts (docs/spec/collect.md#ranges). A refusal that is not the
        // last word on the range (`Retry`) is no such end.
        let in_the_end = Window {
            t_from: e.asked_from,
            ..run.range
        };
        let of_length = history
            && asked
            && !covered
            && status != Status::Violation
            && retry.is_none()
            && in_the_end.spans_months();
        if history && e.method == Method::Neg {
            let started = u64::try_from(e.started_ms.div_euclid(1_000)).unwrap_or(0);
            match status {
                Status::Ok => self.compared(run.relay, written, started),
                // It would refuse the audit of the month too, which a walk then covers.
                Status::RefusedAge | Status::RefusedAuth | Status::RefusedSize if !of_length => {
                    self.compared(run.relay, in_the_end, started);
                }
                _ => {}
            }
        }
        if history && asked && !run.stopped && !matches!(retry, Some(Retry::Auth(_))) {
            self.ranges.end(
                run.relay,
                range::End {
                    range: run.range,
                    asked: in_the_end,
                    status,
                    fit: e.fit,
                    covered: written,
                    holes: self.parts.hub.take_holes(session),
                    own_close: run.own_close,
                },
            );
        }
        if matches!(status, Status::Violation | Status::Inconsistent) {
            let ended = u64::try_from(e.ended_ms.div_euclid(1_000)).unwrap_or(0);
            self.failed.insert(run.relay, ended);
        }
        match audited.filter(|_| status == Status::Ok) {
            Some(audited) => self.gone(session, e, run.range, (audited, tally_oldest)),
            None => self.close(session, e).await,
        }
        if let Some(Retry::Auth(next)) = retry {
            // The same window with `access = auth`: what it takes and what waits for it goes on.
            let revisit = run.revisit.map(|r| Revisit {
                pages: r.pages.saturating_sub(pages),
                ..r
            });
            self.runs.insert(next, Run { revisit, ..run });
            return;
        }
        if e_is_neg(run.class) {
            let errors = self.neg_errors.entry(run.relay).or_default();
            match status {
                Status::Ok => *errors = 0,
                Status::Interrupted if run.own_close && asked && !of_length => *errors += 1,
                _ => {}
            }
        }
        if !run.stopped && !of_length {
            let of = if history {
                ladder::Of::History(run.of, in_the_end)
            } else {
                ladder::Of::Revisit(written)
            };
            self.ladder_end(run.relay, status, of, (covered, run.own_close));
        }
    }

    /// The final row of `session` goes to the stage.
    async fn close(&self, session: SessionId, e: SessionEnd) {
        self.parts.hub.end(session);
        if self.parts.stage.send(Report::SessionEnd(e)).await.is_err() {
            tracing::warn!(session = session.0, "the stage has ended: no final row");
        }
    }

    /// The final row of the audit `session` waits for the read of what it proves gone, on a task of its own: the ids of a
    /// month can be many. The read waits until what came before the end is in the record: a version that the relay no
    /// longer lists has its newer one among the events that this audit got. `asked`: its window. `came`: the oldest
    /// `created_at` of the bodies that came for it.
    fn gone(
        &mut self,
        session: SessionId,
        end: SessionEnd,
        asked: Window,
        (mut audited, came): (Audited, Option<u64>),
    ) {
        let (store, reads) = (Arc::clone(&self.parts.store), Arc::clone(&self.gone_reads));
        let (relay, access, ended_ms) = (end.relay, end.access, end.ended_ms);
        let (window, done) = (end.window, self.gone_tx.clone());
        if let Some(came) = came {
            audited.holds(came);
        }
        if !self.parts.hub.checked(session) {
            audited.have = Vec::new();
        }
        let lost = !audited.have.is_empty();
        let settled = lost.then(|| self.parts.hub.in_the_record(relay, end.ended_ms));
        let read = tokio::spawn(async move {
            if let Some(settled) = settled {
                // A stage that has ended takes no row of this audit either.
                let _ = settled.await;
            }
            let _read = reads.acquire().await;
            audited.reads();
            let (have, claims) = (&audited.have, (access, &audited.kinds, ended_ms));
            let proved = removals::gone(&store, relay, window, have, &audited.held, claims).await;
            let proved = match proved {
                Ok(p) => Some(audited.proves(p)),
                Err(e) => {
                    tracing::warn!(error = %e, relay_id = relay.0, "the ids that an audit proves gone were not read; it ends interrupted");
                    None
                }
            };
            // A runner that has ended reads nothing.
            let _ = done.send((session, proved));
        });
        let month = asked.t_from;
        self.closing.insert(session, Closing { end, month, read });
    }

    /// What the audit `session` proves is read, and its final row goes; `None`: it was not, and the session covers nothing.
    async fn proved(&mut self, session: SessionId, proved: Option<Proved>) {
        let Some(Closing {
            mut end,
            month,
            read,
        }) = self.closing.remove(&session)
        else {
            return;
        };
        match proved {
            Some(more) => self.parts.hub.proves(session, |p| {
                p.compared = more.compared;
                p.gone = more.gone;
                p.horizons = more.horizons;
                p.charge = more.charge;
            }),
            None => {
                read.abort();
                end.status = Status::Interrupted;
                end.window.t_from = end.window.t_to;
                let audits = self.audits.as_mut();
                if let Some(audits) = audits.and_then(|p| p.of_relay.get_mut(&end.relay)) {
                    audits.again(Partition::of(month), unix_s((self.setup.clock)()));
                }
            }
        }
        self.close(session, end).await;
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
        // asked again: for `Fetch` it came, and no body is stored (docs/spec/collect.md#skipped-id). Its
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
        if !refused && !budget {
            self.reached(relay, unsent.is_empty());
        }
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
        let own_fault = self.own_fault(relay);
        if let Some(run) = self.runs.get_mut(&session) {
            run.came = run.came.saturating_add(first);
            if !unsent.is_empty() && relay == run.relay && !refused && !budget && !own_fault {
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

    /// The relays with a NIP-77 session, also one that waits on its ids or, before its start, on its local set: it has
    /// bodies to ask of its own, and a third failure in the sweep would take a row that the session then counts afresh.
    fn busy(&self) -> HashSet<RelayId> {
        let neg = self.runs.values().filter(|r| r.class == Class::Nip77);
        let coming = self.coming.iter().filter(|(_, c)| c.neg());
        neg.map(|r| r.relay)
            .chain(coming.map(|(r, _)| *r))
            .collect()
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
        if self.parts.credit.get() == 0 {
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
        let credit = self.parts.credit.get() > 0;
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
    /// The start of collect, Unix milliseconds.
    since_ms: i64,
    /// The last session of each relay that got targets, and these: no later check of it asks them again.
    targets: HashMap<RelayId, (SessionId, HashSet<EventId>)>,
    store: Arc<Store>,
    hub: Hub,
    actors: Actors,
    provenance: bool,
    spread: RandomState,
    pools: Elsewhere,
}

impl Checker {
    /// Runs until the runner ends it.
    async fn run(mut self, mut checks: mpsc::UnboundedReceiver<SpotCheck>) {
        while let Some(check) = checks.recv().await {
            let (mut known, mut elsewhere) = match self.ids(&check).await {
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
            let named = check.of_neg.as_ref().map(|n| n.sampled.ids(SpotKind::Need));
            if self.provenance
                && let Err(e) = self
                    .targets(
                        &check,
                        (&named.unwrap_or_default(), &mut known, &mut elsewhere),
                    )
                    .await
            {
                tracing::warn!(error = %e, session = check.session.0, "targets of deletion requests not read; a later session asks them");
            }
            let SpotCheck {
                session,
                relay,
                of_neg,
                ..
            } = check;
            match of_neg {
                Some(neg) => {
                    let NegCheck {
                        mut sampled, reply, ..
                    } = neg;
                    sampled.0.push((SpotKind::Have, known));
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

    /// The targets that the session of `check` asks after its checks, once a session: of the deletion requests that the
    /// relay gave first at least `TARGET_AFTER_S` before its start and since the last ones asked, at most a sample at
    /// random (docs/spec/collect.md#spot-checks). The need sample `named` keeps its ids; a target leaves the two others.
    async fn targets(
        &mut self,
        check: &SpotCheck,
        (named, known, elsewhere): (&[EventId], &mut Vec<Known>, &mut Vec<Known>),
    ) -> Result<(), bigbrotr_store::Error> {
        let (session, relay) = (check.session, check.relay);
        if self
            .targets
            .get(&relay)
            .is_none_or(|(of, _)| *of != session)
        {
            let started = check.stretch.started.saturating_sub(TARGET_AFTER_S);
            let to_ms = i64::try_from(started.saturating_mul(1_000)).unwrap_or(i64::MAX);
            let (asked, newest) = self.hub.targets_since(relay);
            let from_ms = match asked {
                Some(at) => at,
                None => {
                    let last = self.store.last_ok(relay, check.stretch.started).await?;
                    let oldest = started.saturating_sub(TARGETS_BACK_S);
                    let last = last.map_or(oldest, |at| at.saturating_sub(TARGET_AFTER_S));
                    i64::try_from(last.max(oldest).saturating_mul(1_000)).unwrap_or(i64::MAX)
                }
            };
            // The read costs the sightings of its days: none for a relay that gave no request since the last one.
            let none = from_ms >= self.since_ms && newest.is_none_or(|at| at <= from_ms);
            let ids: Vec<Known> = if none || from_ms >= to_ms {
                Vec::new()
            } else {
                let at =
                    |ms: i64| UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0));
                let seed = self.spread.hash_one(("targets", session.0));
                let most = u32::try_from(samples::SAMPLE + named.len()).unwrap_or(u32::MAX);
                let targets = (self.store)
                    .deletion_targets(relay, at(from_ms), at(to_ms), (most, seed), check.access)
                    .await?;
                (targets.into_iter())
                    .filter(|t| !named.contains(&t.id))
                    .take(samples::SAMPLE)
                    .map(|t| Known {
                        id: t.id,
                        kind: t.kind,
                        created_at: t.created_at,
                    })
                    .collect()
            };
            if ids.is_empty() {
                self.hub.targeted(relay, to_ms);
            } else {
                let asked: Vec<EventId> = ids.iter().map(|k| k.id).collect();
                self.targets
                    .insert(relay, (session, asked.iter().copied().collect()));
                let sampled = Sampled(vec![(SpotKind::DeletedTarget, ids)]);
                self.hub.targets(session, spot::Targets { sampled, to_ms });
                if let Some(h) = read_actors(&self.actors).get(&relay) {
                    h.targets(session, asked);
                }
            }
        }
        if let Some((of, ids)) = self.targets.get(&relay)
            && *of == session
        {
            known.retain(|k| !ids.contains(&k.id));
            elsewhere.retain(|k| !ids.contains(&k.id));
        }
        Ok(())
    }

    /// The ids of a spot check: of a walk a sample of the missing known ids of its stretch, from a read of the known
    /// ids of the stretch at the check (`relay_set`), so a walk holds none of them between two checks; of a NIP-77 session
    /// a sample of its have ids; and of each session the ids held elsewhere. None with provenance `off`, which keeps no
    /// relay's ids.
    async fn ids(
        &mut self,
        check: &SpotCheck,
    ) -> Result<(Vec<Known>, Vec<Known>), bigbrotr_store::Error> {
        if !self.provenance {
            return Ok((Vec::new(), Vec::new()));
        }
        let window = check.stretch.settled();
        let seed = self.spread.hash_one((check.session.0, window.t_from));
        let of_neg = check.of_neg.as_ref();
        let gone = match of_neg {
            Some(neg) => neg.have.clone(),
            None if window.is_empty() => Vec::new(),
            None => {
                let of_relay = relay_set(&self.store, window, (check.relay, check.access)).await?;
                check.stretch.missing(&of_relay).copied().collect()
            }
        };
        // The ids of a local set were read before its session began.
        let by_ms = of_neg.map_or_else(|| check.stretch.given_by(), |_| i64::MAX);
        let gone = self
            .store
            .given_by(check.relay, &gone, by_ms, check.access)
            .await?;
        let gone = gone.into_iter().map(|(created_at, id, kind)| Known {
            id,
            kind,
            created_at,
        });
        let gone = gone.collect();
        let known = if of_neg.is_some() {
            let known = spot::have_sample(gone, &check.stretch.kinds, seed);
            if !known.is_empty() {
                self.hub.proves(check.session, |p| p.checked = true);
            }
            known
        } else {
            let (count, known) = spot::missing_known(gone, &check.stretch, seed);
            self.hub.missing_known(check.session, count);
            known
        };
        let back = self.returned(check).await?;
        if !back.is_empty() {
            self.hub.proves(check.session, |p| p.back.extend(back));
        }
        if window.is_empty() {
            return Ok((known, Vec::new()));
        }
        let claimed = |id: &EventId| self.hub.open_in(check.session, id);
        let stretch = (&check.stretch, window);
        let elsewhere = self
            .pools
            .sample(check.relay, stretch, claimed, (seed, now_ms()))
            .await?;
        Ok((known, elsewhere))
    }

    /// The ids that the session of `check` got or that its relay named, and that the record says the relay lost: they are
    /// back (docs/spec/collect.md#audit, "Returns").
    async fn returned(
        &self,
        check: &SpotCheck,
    ) -> Result<Vec<(u64, EventId)>, bigbrotr_store::Error> {
        let (window, named) = (check.stretch.window, &check.stretch.named);
        let seconds = || {
            let mut seconds = named.seconds();
            seconds.retain(|at| window.contains(*at));
            seconds
        };
        let range = (window.t_from, window.t_to);
        let mut lost =
            dedupe::lost_ids(&self.store, (check.relay, check.access), range, seconds).await?;
        let found = named.among(lost.iter().map(|(_, id)| *id));
        lost.retain(|(_, id)| found.contains(id));
        Ok(lost)
    }
}

/// The spans that `relay_set` reads `window` in, in order: each `KNOWN_READ_S` long, or 1/`KNOWN_READS` of a longer
/// window, so the reads of a window are at most `KNOWN_READS`, whatever its length. A month is read by days, so no read
/// of it is longer than one of a day. The month before 2020, 18,262 days that hold 1,026,522 ids in the corpus, fewer
/// than its worst day, is read in 32 spans, as a range of several months is: a read for each day kept the runner on
/// empty reads for most of a minute.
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

/// The ids that `relay` gave this installation in `window`, with their `created_at`, in that order: one read of each span
/// of `read_spans`, which gets the rows of this relay alone. Only with provenance `all`: with `off` the record holds no
/// ids of a relay.
async fn relay_set(
    store: &Store,
    window: Window,
    of: (RelayId, Access),
) -> Result<Vec<(u64, EventId)>, bigbrotr_store::Error> {
    let mut set = Vec::new();
    for span in read_spans(window) {
        let read = (span.t_from, span.t_to);
        let part = dedupe::relay_ids(store, read, of, None, usize::MAX).await?;
        set.extend(part.ids);
    }
    Ok(set)
}

/// The local set of a NIP-77 session of `relay` that asks only `kinds`: the ids of the newest part of `window` that has at
/// most `most` of them, or of its top second. With provenance `off` the set is every id of the part.
async fn newest_set(
    store: &Store,
    window: Window,
    relay: RelayId,
    provenance: bool,
    kinds: Option<Arc<[Kind]>>,
    most: usize,
) -> Result<NewestIds, bigbrotr_store::Error> {
    let (range, kinds) = ((window.t_from, window.t_to), kinds.as_deref());
    if provenance {
        // A NIP-77 session answers no challenge.
        let of = (relay, Access::Anon);
        dedupe::relay_ids(store, range, of, kinds, most).await
    } else {
        dedupe::stored_ids(store, range, kinds, most).await
    }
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
    // Before the map: a body whose known read is out is in no map yet, and leaves this set only once the map has it.
    let leaving = hub.leaving(ids);
    let map = super::admit::read_map(map);
    Ok(ids
        .iter()
        .filter(|id| seen.insert(**id) && !leaving.contains(id))
        .filter_map(|id| {
            // Its body came since: nothing to fetch. Its row goes with its sighting, which can still wait for the
            // samples of the session (`spot::Claims::hold`), so the row can still be there. So does a copy of a kind
            // at `skip` with its id: present, as at the need split (docs/spec/collect.md#skipped-id).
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

/// The window of one second.
fn second(t: u64) -> Window {
    Window {
        t_from: t,
        t_to: t.saturating_add(1),
    }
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

fn e_is_neg(class: Class) -> bool {
    class == Class::Nip77
}

#[cfg(test)]
pub(crate) mod tests;
