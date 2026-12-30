//! The history runner of collect (docs/spec/collect.md#scheduler, #sessions, #nip77, #relays, #class, #backoff): one
//! task that runs the pure functions of `scheduler` on what the store and the actors say, and applies their result.
//!
//! Every `READ_EVERY` (`Setup::every`), and at once when history may start more than before (`flow::Steer::credit`), it
//! reads the registry, the probe fields and the coverage, stops the actor of each relay that is no longer `active`
//! (`registry::stops`), gives the live places (`relays::place`), starts an actor for each relay that has none, also at
//! the start of the role, probes each relay with no class, and runs `plan::next`. Each `plan::Start` becomes
//! `Handle::history`; a NIP-77 session first gets its local set, on a task of its own (`Runner::prepare`). `AGAIN` after the
//! end of a session or of a probe the plan alone runs, on what the last step read (`Runner::plan_again`).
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
//! The admission stage gives the runner the end of each of its sessions (`admit::Toward`), and the runner writes the
//! final row through the stage. A NIP-77 session asks the bodies of its pieces itself, between its actor and the stage
//! (docs/spec/collect.md#nip77, "Bodies"): nothing of it waits here. The bodies of a refetch are the runner's
//! (`refetch::Refetch`).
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
//! The sessions, the probes and the requests of a refetch share the history pool. `Runner::ways` says, before each
//! choice of one of them, which relays can get work and how many places are free: a relay whose work would wait for a
//! new connection gets none (docs/spec/collect.md#limits, "History sockets").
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
//! also a relay that this step gives no session (paused, in the wait of the ladder, probed), and the months that history
//! asks them and those of them that are done (docs/spec/flow.md#status).

mod progress;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, RandomState};
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bigbrotr_core::doc::{HistoryState, Limitation, RelayState};
use bigbrotr_core::permit::Credit;
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::url::{Network, RelayUrl, canonical};
use bigbrotr_core::{Access, Class, EventId, Kind, Method, RelayId, SessionId, Window, refusal};
use bigbrotr_jobs::io::keep::{self, Keep};
use bigbrotr_net::actor::status::{NoLive, Outcome, Socket};
use bigbrotr_net::actor::{
    self, HistoryAsks, Ids, LocalSet, OwnFault, Report, Retry, SessionEnd, Sinks, Stop, Stored,
};
use bigbrotr_net::addr::{LIVE_SOCKETS, Reach, Table};
use bigbrotr_net::dial::DialError;
use bigbrotr_net::probe::{End as StepEnd, Probed, Step};
use bigbrotr_net::walk::PAGE_START;
use bigbrotr_store::Store;
use bigbrotr_store::config_log::ConfigStart;
use bigbrotr_store::coverage::{Closed, Coverage, HistoryEnd, Revisited};
use bigbrotr_store::dedupe::{self, NewestIds};
use bigbrotr_store::kind_lists::Asked;
use bigbrotr_store::pg::rows::job;
use bigbrotr_store::writer::{Acked, SessionMethod};
use bigbrotr_store::{governor, pg};
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, MissedTickBehavior, sleep_until};

use super::admit::{self, Hub, NegCheck, SpotCheck, Toward};
use super::elsewhere::Elsewhere;
use super::flow::{Acting, Actors, Shares, read_actors};
use super::live_cap::{self, Choice};
use super::memory::{self, Charge, Lists};
use super::refetch::Refetch;
use super::relays::{self, Candidate, Given, Placement, Reason, Standing};
use super::removals::{self, Audited, Proved};
use super::requests;
use super::rows::Board;
use super::scheduler::audit;
use super::scheduler::ladder::{self, Ladder};
use super::scheduler::plan::{self, Inputs, Part, Start};
use super::scheduler::range::{self, Ranges};
use super::scheduler::registry;
use super::scheduler::revisit;
use super::scheduler::samples::{self, After, Known, Reservoir};
use super::scheduler::ways::Ways;
use super::spot::{self, Sampled};
use super::stages;
use super::sync::{Came, Syncs};
use crate::config::live_cap::{LiveTraffic, Priced};
use crate::config::{self, Demand};
use crate::date::{now_ms, unix_ms, unix_s};
use crate::metrics::{SpotKind, SpotResult};
use crate::probe;

/// The registry, the probe fields and the coverage are read, and the plan runs, this often
/// (docs/spec/collect.md#relays, start value).
pub(super) const READ_EVERY: Duration = Duration::from_secs(30);
/// The plan runs again this long after the end of a session or of a probe, on what the last read gave: the pace of the
/// fastest host is one request a second (docs/spec/flow.md#history-start, start value).
pub(super) const AGAIN: Duration = Duration::from_secs(1);
/// The time between two such plans is at least this many times what the last one took.
const PLAN_SHARE: u32 = 20;
/// The shortest span of one read of a relay's known ids (`relay_set`): one day of the record.
const KNOWN_READ_S: u64 = 86_400;
/// The reads of one `relay_set`, at most: a window longer than this many days is read in this many equal spans.
const KNOWN_READS: u64 = 32;
/// NIP-77 sessions in a row that end `interrupted` by the relay: the relay is probed again
/// (docs/spec/collect.md#class).
const NEG_ERRORS: u32 = 3;
/// A relay of class `nip77` that asked for a login since its last probe is probed again this long after that probe
/// (docs/spec/collect.md#class; start value).
const LOGIN_AGAIN: Duration = Duration::from_secs(86_400);
/// And this long after it asked for the login first (start value): a short refusal would else give it another class for a
/// week.
const LOGIN_LASTS_S: u64 = 3_600;
/// A relay that did not serve too many of the ids that it listed is asked again after this long, the first time
/// (docs/spec/collect.md#nip77, "Unserved ids"; start value).
const UNSERVED_WAIT: Duration = Duration::from_secs(3_600);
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
/// The first check waits at most this long for the deletion requests that came before the start of collect (start value),
/// and not for a second try: a session whose check comes before they are read asks no target, and leaves them to a later
/// one.
const BEFORE_WAIT: Duration = Duration::from_secs(10);
/// A read of them that failed is tried again after this long (start value).
const BEFORE_AGAIN: Duration = Duration::from_secs(60);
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

/// What the runner reads beside the store: the relays of `[collect] relays`, the networks, `since` and provenance, and
/// how often it reads and plans, on which clock.
#[derive(Clone)]
pub(super) struct Setup {
    /// `None`: `"discovered"`, every relay of the registry.
    pub(super) listed: Option<BTreeSet<String>>,
    pub(super) networks: Vec<Network>,
    /// The line of each URL in the seed list, for the order of the live places.
    pub(super) seeds: Arc<HashMap<String, usize>>,
    /// `transfer_per_month`, and what each relay is expected to send live.
    pub(super) traffic: LiveTraffic,
    /// `since` as a `created_at`; `None`: `"none"`, history asks nothing.
    pub(super) since: Option<u64>,
    /// History asks nothing below the bottom that it sets (docs/spec/collect.md#history-asks).
    pub(super) keep: Keep,
    /// The policy keeps a kind of the present state of people (docs/spec/collect.md#present-state).
    pub(super) present: bool,
    /// The `config_log` row of the file, but its time and its bottom (`Setup::log`).
    pub(super) logged: ConfigStart,
    pub(super) provenance: bool,
    /// `[collect] auth` is on: the actors have a key to answer a challenge with.
    pub(super) auth: bool,
    /// `READ_EVERY` in the role.
    pub(super) every: Duration,
    /// `AGAIN` in the role; `None`: an end of a session gives no plan of its own.
    pub(super) again: Option<Duration>,
    pub(super) clock: Clock,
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

/// The connections for the relays of now (`share::Share::follow`).
pub(super) type Follow = Box<dyn Fn(Demand) -> config::Collect + Send + Sync>;

/// The parts of the role that the runner drives.
pub(super) struct Parts {
    pub(super) follow: Follow,
    pub(super) store: Arc<Store>,
    /// The first second that history asks, as the start wrote it; `None`: not read, or it asks nothing.
    pub(super) bottom: Option<u64>,
    pub(super) hub: Hub,
    pub(super) toward: mpsc::UnboundedReceiver<Toward>,
    /// The report channels of the stage: the final rows of the runner's sessions go on that of history.
    pub(super) stage: Sinks,
    pub(super) actors: Actors,
    /// The URL of each actor; the runner also tells the relay status rows the ids of a refetch by relay, the last
    /// snapshot of each actor it stops, and holds their lock for its probe writes.
    pub(super) board: Board,
    pub(super) spawn: Spawn,
    pub(super) lookup: Lookup,
    pub(super) shares: Shares,
    pub(super) ids: Arc<dyn Ids>,
    /// The history credit of the pool: at 0 the plan starts no session, and a refetch asks nothing.
    pub(super) credit: Credit,
    pub(super) table: Table,
    /// The tally of the stage summary.
    pub(super) tally: stages::Tally,
    /// The credit rose from 0, so history may start: the runner wakes (docs/spec/flow.md#history-start).
    pub(super) wake: watch::Receiver<()>,
    /// What each acknowledged epoch tells (`chain::run`).
    pub(super) acked: mpsc::UnboundedReceiver<Acked>,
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
    /// What it takes at its start: `memory::WALK`, or `memory::FIRST` with its local set.
    _charge: Charge,
    /// Its actor reported its end `interrupted`, and nothing of this installation caused it.
    own_close: bool,
    /// The registry or the stop of collect ended it.
    stopped: bool,
    /// The session is a revisit, no session of the plan.
    revisit: Option<Revisit>,
    part: Part,
}

/// An `ok` audit whose rows of what is gone are read: its final row waits for them.
struct Closing {
    end: SessionEnd,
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
    what: Again,
    /// What it is to cover: with its session on a part of it, the rest is asked next.
    window: Window,
    /// The plan clock at its start.
    at: u64,
    /// The host of a daily walk, one of which runs there at a time.
    walks: Option<String>,
    /// The requests that its host has left for a daily walk.
    pages: u64,
}

impl Revisit {
    fn is_audit(&self) -> bool {
        self.what == Again::Audit
    }

    /// It asks the kinds that joined a list alone, so it says nothing of a window.
    fn joins(&self) -> bool {
        matches!(self.what, Again::Joined(..))
    }
}

/// What a revisit asks again.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Again {
    /// The recent window (docs/spec/collect.md#recent-walk).
    Recent,
    /// The newest part of it that `NEWEST_PAGES` requests read, for the kinds that the list of live does not name
    /// (docs/spec/collect.md#joined-kinds).
    Newest,
    /// The kinds that joined the list of the relay, and up to which end of a session its lists are counted
    /// (`Runner::asked_kinds`), Unix milliseconds.
    Joined(HistoryAsks, i64),
    /// A month that history covered (docs/spec/collect.md#audit).
    Audit,
}

/// The requests of a day for the newest events of every kind of a relay that live reads by a list (start value): at 500
/// events a page all that comes to a relay of up to 1,000 a day.
const NEWEST_PAGES: u64 = 3;

/// A session that ended so long before a read of the record (start value) can be missing in it, as its row waits for its
/// epoch: the next read counts it once more.
const ROW_LATE_MS: i64 = 3_600_000;

/// A session that waits for what it needs before its start: a local set, or the `COUNT` of a daily walk.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Coming {
    window: Window,
    /// The class of its relay.
    of: Class,
    /// `None`: a session of the plan.
    revisit: Option<Revisit>,
    part: Part,
    /// The bytes that it takes for its local set before the read, which gives back what the set does not need.
    set: u64,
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

pub(super) struct Runner {
    parts: Parts,
    setup: Setup,
    /// The relays that collect reads, and why each of them without a live place has none, at the last read of the
    /// registry.
    placed: Placement,
    /// The most connections of history, for the relays of that read.
    history_pool: usize,
    /// The relays that `transfer_per_month` takes out of live; `None` before the first read of the month.
    live_cap: Option<Choice>,
    /// The first read of the registry has started its actors, which "collect starts" counts: from now on the start of
    /// an actor is a change, with a line of its own.
    started: bool,
    full: HashMap<RelayId, Full>,
    /// What each relay refuses of what live asks (docs/spec/collect.md#no-live), by its last actor of this run, and
    /// before one by its last probe.
    refuses: HashMap<RelayId, Option<NoLive>>,
    ending: HashMap<RelayId, Ending>,
    ended_tx: mpsc::UnboundedSender<RelayId>,
    ended_rx: mpsc::UnboundedReceiver<RelayId>,
    looked_tx: mpsc::UnboundedSender<(RelayId, Vec<IpAddr>)>,
    looked_rx: mpsc::UnboundedReceiver<(RelayId, Vec<IpAddr>)>,
    /// The probe fields of the last step and of the probes since, for the plans before the next one.
    probes: BTreeMap<RelayId, pg::Probed>,
    /// When the plan runs again for the sessions that ended since the last one.
    again_at: Option<Instant>,
    /// What the last plan took, and whether it left a relay with history to ask.
    planned: (Duration, bool),
    /// The windows that the operator asks.
    syncs: Syncs,
    /// The methods whose sessions found no memory at the last step.
    lacks: HashSet<Class>,
    runs: BTreeMap<SessionId, Run>,
    refetch: Refetch,
    ladder: Ladder,
    ranges: Ranges,
    neg_errors: HashMap<RelayId, u32>,
    /// The relays that refused a NIP-77 session of any kind for a login since their last probe, each with the first time,
    /// Unix seconds.
    logins: HashMap<RelayId, u64>,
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
    popular: Arc<probe::Popular>,
    probed_tx: mpsc::UnboundedSender<(RelayId, Option<Probed>)>,
    probed_rx: mpsc::UnboundedReceiver<(RelayId, Option<Probed>)>,
    /// The audits whose final row waits (`Closing`), and those whose rows are read.
    closing: HashMap<SessionId, Closing>,
    gone_tx: mpsc::UnboundedSender<(SessionId, Option<Proved>)>,
    gone_rx: mpsc::UnboundedReceiver<(SessionId, Option<Proved>)>,
    gone_reads: Arc<Semaphore>,
    /// `None` before the first step that read it, and with provenance `off`.
    audits: Option<AuditPlan>,
    /// What the closed sessions of the record say of each relay; `None` before the first step that read them.
    coverage: Option<Coverage>,
    /// What the lists of each relay asked it, read with the clock of the plan beside it once a day; a relay whose joined kinds
    /// a walk asks leaves it until the next read.
    asked_kinds: Option<(SystemTime, HashMap<RelayId, Asked>)>,
    /// The runner's own ends that went to the stage and whose epoch is not acknowledged.
    sent: BTreeMap<SessionId, Closed>,
    served: BTreeMap<RelayId, u64>,
    /// The relays that walk no history at the last read of the registry (`plan::walked_by_reference`).
    walked: HashSet<RelayId>,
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
    /// The time of the last read of the limits that the relays state, for every actor; `None` before the first.
    stated_at: Option<SystemTime>,
    /// The events of the last closed day by relay, and the time of their last read; `None` before the first.
    gave: (Option<SystemTime>, HashMap<RelayId, u64>),
    /// When this run read the first second that history asks, and that second (`bottom`).
    bottom: (Option<SystemTime>, Option<u64>),
    /// The clock at the last plan.
    now: SystemTime,
    spread: RandomState,
}

impl Runner {
    pub(super) fn new(parts: Parts, setup: Setup) -> Runner {
        let (probed_tx, probed_rx) = mpsc::unbounded_channel();
        let (gone_tx, gone_rx) = mpsc::unbounded_channel();
        let (ended_tx, ended_rx) = mpsc::unbounded_channel();
        let (looked_tx, looked_rx) = mpsc::unbounded_channel();
        let (ready_tx, ready_rx) = mpsc::unbounded_channel();
        let bottom = parts.bottom;
        Runner {
            parts,
            setup,
            placed: Placement::default(),
            history_pool: 0,
            live_cap: None,
            started: false,
            full: HashMap::new(),
            refuses: HashMap::new(),
            ending: HashMap::new(),
            ended_tx,
            ended_rx,
            looked_tx,
            looked_rx,
            ranges: Ranges::default(),
            probes: BTreeMap::new(),
            again_at: None,
            planned: (Duration::ZERO, false),
            syncs: Syncs::default(),
            lacks: HashSet::new(),
            runs: BTreeMap::new(),
            refetch: Refetch::default(),
            ladder: Ladder::default(),
            neg_errors: HashMap::new(),
            logins: HashMap::new(),
            classed: HashSet::new(),
            probing: HashSet::new(),
            unprobed: BTreeSet::new(),
            unreached: Ladder::default(),
            failed: BTreeMap::new(),
            probe_reads: Arc::new(Semaphore::new(PROBE_READS)),
            popular: Arc::default(),
            probed_tx,
            probed_rx,
            closing: HashMap::new(),
            gone_tx,
            gone_rx,
            gone_reads: Arc::new(Semaphore::new(GONE_READS)),
            audits: None,
            coverage: None,
            asked_kinds: None,
            sent: BTreeMap::new(),
            served: BTreeMap::new(),
            walked: HashSet::new(),
            coming: HashMap::new(),
            set_reads: Arc::new(Semaphore::new(SET_READS)),
            ready_tx,
            ready_rx,
            revisited: None,
            wholes: HashMap::new(),
            walks: revisit::Walks::default(),
            cut_walks: 0,
            stated_at: None,
            gave: (None, HashMap::new()),
            bottom: (None, bottom),
            now: UNIX_EPOCH,
            spread: RandomState::new(),
        }
    }

    /// Runs, with the `Checker` of `checks` beside it, until `stop` fires: then the stage writes the end of each session
    /// as its actor reports it (`Hub::close`), also one that its actor reported before and the runner did not read. The
    /// role stops the actors after.
    pub(super) async fn run(
        mut self,
        mut stop: oneshot::Receiver<()>,
        checks: mpsc::UnboundedReceiver<SpotCheck>,
    ) {
        let spread = RandomState::new();
        let checker = Checker {
            targets: HashMap::new(),
            store: Arc::clone(&self.parts.store),
            hub: self.parts.hub.clone(),
            actors: Arc::clone(&self.parts.actors),
            provenance: self.setup.provenance,
            pools: Elsewhere::new(
                (Arc::clone(&self.parts.store), self.parts.hub.clone()),
                spread.hash_one("pools"),
            ),
            spread,
        };
        // A set aborts its task when it is dropped: the checker never outlives the runner.
        let mut checking = JoinSet::new();
        checking.spawn(checker.run(checks));
        let mut tick = tokio::time::interval(self.setup.every);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            // With `since = "none"` a credit lets history start nothing but a window of the operator.
            let history = self.setup.since.is_some() || !self.syncs.is_empty();
            let again = self.again_at.filter(|_| history && stop.is_empty());
            tokio::select! {
                _ = &mut stop => break,
                // No step once the stop came: its reads can take seconds.
                _ = tick.tick(), if stop.is_empty() => self.step().await,
                Ok(()) = self.parts.wake.changed(), if history && stop.is_empty() => self.step().await,
                () = sleep_until(again.unwrap_or_else(Instant::now)), if again.is_some() => {
                    self.time_goes_on();
                    self.plan_again().await;
                }
                Some(t) = self.parts.toward.recv() => self.toward(t).await,
                Some((relay, probed)) = self.probed_rx.recv() => self.probed(relay, probed).await,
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
        let closing: Vec<SessionId> = self.closing.keys().copied().collect();
        for session in closing {
            self.proved(session, None).await;
        }
        self.parts.hub.close();
        // The ends that the stage gave before that and no loop read: the stage writes them as those that come now.
        while let Ok(t) = self.parts.toward.try_recv() {
            if let Toward::End { end, .. } = t
                && self
                    .parts
                    .stage
                    .history
                    .send(Report::SessionEnd(*end))
                    .await
                    .is_err()
            {
                tracing::warn!("the stage has ended: no final row");
            }
        }
    }

    /// One read of the registry, the probes and the coverage, then one step of the plan.
    async fn step(&mut self) {
        // Before the step reads the credit: one that comes later gives the next step.
        self.parts.wake.mark_unchanged();
        while let Ok(acked) = self.parts.acked.try_recv() {
            self.acknowledged(acked);
        }
        self.time_goes_on();
        let now = self.now;
        let at = now_ms();
        if let Err(e) = self.registry(at).await {
            tracing::warn!(error = %e, "registry not read; the actors stay until the next read");
        }
        self.syncs().await;
        self.probes = match self.probes(now).await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(error = %e, "probe fields not read; no history in this step");
                return;
            }
        };
        self.plan_again().await;
        self.refetch().await;
    }

    /// It is now. What passed is no time of the failures of a relay that a fault of this installation holds.
    fn time_goes_on(&mut self) {
        let now = (self.setup.clock)();
        let passed = now.duration_since(self.now).unwrap_or_default();
        self.now = now;
        let actors = read_actors(&self.parts.actors);
        let held = |r| actors.get(&r).is_some_and(|a| a.own_fault().is_some());
        self.ladder.lost(passed, held);
        self.unreached.lost(passed, held);
    }

    /// One plan at `now`, on the probe fields of the last step: a relay whose session ended goes on with no wait for the
    /// next step (docs/spec/flow.md#history-start).
    async fn plan_again(&mut self) {
        self.again_at = None;
        let first = Instant::now();
        // Before the sessions, or they take each place that comes free between two steps.
        self.probe_next(self.now);
        let mut probes = std::mem::take(&mut self.probes);
        self.judge(&mut probes).await;
        self.expire(&probes);
        self.unserved_syncs(&probes).await;
        if self.setup.since.is_none() {
            let actors = read_actors(&self.parts.actors);
            let states = actors.keys().map(|r| (*r, HistoryState::NotAsked));
            self.parts.board.history(states.collect());
        }
        let since = self.bottom().await;
        if (since.is_some() || !self.syncs.is_empty())
            && let Err(e) = self.plan(self.now, since, &probes).await
        {
            tracing::warn!(error = %e, "the plan did not run in this step");
        }
        self.probes = probes;
        self.planned.0 = first.elapsed();
    }

    /// Reads the windows that the operator asks. Those of a relay that collect reads no more end `failed`.
    async fn syncs(&mut self) {
        match job::syncs(&self.parts.store).await {
            Ok(rows) => self.syncs.read(rows),
            Err(e) => {
                tracing::warn!(error = %e, "the windows of relay sync are not read; read again at the next step");
                return;
            }
        }
        // Before the first read of the registry nobody knows what collect reads.
        if self.started {
            let placed = &self.placed;
            let reads = |r| placed.live.contains(&r) || placed.revisit.contains_key(&r);
            self.syncs.fail(|r| !reads(r));
        }
        self.end_syncs().await;
    }

    /// The windows of the operator on a relay whose class serves no history end `failed`: one that waits for its probe
    /// can get another class.
    async fn unserved_syncs(&mut self, probes: &BTreeMap<RelayId, pg::Probed>) {
        let waits = |r| self.probing.contains(&r) || self.unprobed.iter().any(|(_, of)| *of == r);
        let unserved = |r| {
            let probe = probes.get(&r).map(|p| &p.probe).filter(|_| !waits(r));
            probe.is_some_and(|p| match p.class {
                Some(Class::Live) => true,
                Some(Class::Paged) => p.broad_filters_refused == Some(true),
                Some(Class::Nip77) | None => false,
            })
        };
        self.syncs.fail(unserved);
        self.end_syncs().await;
    }

    /// The rows of the windows that ended say so. One that is not written stays, for the next step.
    async fn end_syncs(&mut self) {
        for (id, end) in self.syncs.ends() {
            match job::sync_ends(&self.parts.store, id, end, self.now).await {
                Ok(()) => {
                    self.syncs.ended(id);
                    let (done, last) = (end.0, end.1.map(Status::as_str));
                    tracing::info!(job = id, done, last, "a window of relay sync ended");
                }
                Err(e) => {
                    tracing::warn!(error = %e, job = id, "the end of a window of relay sync is not written; written at the next step");
                }
            }
        }
    }

    /// The plan runs again soon, once for all that ends until then.
    fn soon(&mut self) {
        if let Some(again) = self.setup.again {
            let wait = again.max(self.planned.0 * PLAN_SHARE);
            self.again_at.get_or_insert_with(|| Instant::now() + wait);
        }
    }

    /// What the stopped sessions left leaves when no session goes on with it soon (docs/spec/collect.md#nip77, "An open
    /// piece"): of a relay that is no `nip77` one any more, of one whose host has a longer pause than `admit::PARKED`, of
    /// each one that long after its pause, and of all while the memory of collect is short.
    fn expire(&self, probes: &BTreeMap<RelayId, pg::Probed>) {
        let hub = &self.parts.hub;
        let held = hub.account().held();
        let pause = |relay| {
            let url = self.parts.board.url(relay)?;
            self.parts.table.paused(&url)
        };
        let stays = |relay| {
            let class = probes.get(&relay).and_then(|p| p.probe.class);
            let soon = |p: u32| Duration::from_secs(p.into()) <= admit::PARKED;
            !held && class == Some(Class::Nip77) && pause(relay).is_none_or(|p| soon(p.wait_s))
        };
        let paused = |relay| pause(relay).is_some();
        self.forget(hub.expire(self.now, stays, paused));
    }

    /// Tells the actors of `gone` that the ids of their stopped session are here no more.
    fn forget(&self, gone: Vec<(RelayId, bool)>) {
        let actors = read_actors(&self.parts.actors);
        for (relay, revisit) in gone {
            if let Some(actor) = actors.get(&relay) {
                actor.forget(revisit);
            }
        }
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
        for e in self.ending.values_mut() {
            e.next = None;
        }
        self.full.retain(|r, _| collected.contains_key(r));
        self.refusals(&collected).await?;
        self.choose_live(&collected).await?;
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
            || self.runs.values().any(|r| r.relay == relay)
    }

    /// Reads what each of `collected` refuses of what live asks: from its actor; from the last probe for one that had no
    /// actor in this run. With a key such a one is asked again, as the user can have changed what the relay grants it.
    async fn refusals(
        &mut self,
        collected: &BTreeMap<RelayId, (RelayUrl, u32)>,
    ) -> Result<(), bigbrotr_store::Error> {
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
            let login = !self.setup.auth && p.probe.auth_required == Some(true);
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

    /// Chooses which of `collected` are live under `transfer_per_month`, when a choice is due (docs/spec/flow.md#live-cap).
    /// One that refuses what live asks costs nothing live, so it is in no choice.
    async fn choose_live(
        &mut self,
        collected: &BTreeMap<RelayId, (RelayUrl, u32)>,
    ) -> Result<(), bigbrotr_store::Error> {
        let cap = self.setup.traffic.cap;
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
        let ids: Vec<RelayId> = collected.keys().copied().collect();
        let probes = store.probes(&ids).await?;
        let classes: HashMap<RelayId, Class> = (probes.into_iter())
            .filter_map(|p| Some((p.relay, p.probe.class?)))
            .collect();
        let measured = store.live_day_bytes().await?;
        let shares = self.parts.shares.week(unix_ms(now)).unwrap_or_default();
        let seed = |url: &RelayUrl| self.setup.seeds.get(url.as_str()).copied();
        let seeds: Vec<Option<usize>> = collected.values().map(|url| seed(url)).collect();
        let days = self.setup.traffic.days(&seeds);
        let said: Vec<(RelayId, u64)> = collected.keys().copied().zip(days).collect();
        let days = live_cap::day_bytes(&said, &measured);
        let relays = collected.iter().filter_map(|(relay, url)| {
            let (day, is_measured) = *days.get(relay)?;
            Some(Priced {
                relay: *relay,
                day,
                is_measured,
                class: classes.get(relay).copied(),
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
                seed: self.setup.seeds.get(url.as_str()).copied(),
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

    /// Starts the actor of each of `new`, with a live part or without. The live part starts from the start of the
    /// relay's gap: the one that its last actor of this run reported, else its live `pos`
    /// (docs/spec/collect.md#live, "Recovery after a gap"), or for the first live session of a relay from where its walks
    /// stopped (#first-live); and with what the relay refuses of what live asks (`refusals`).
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
        let of_live = new.iter().filter(|(.., live)| *live);
        let of_live: Vec<RelayId> = of_live.map(|(relay, ..)| *relay).collect();
        let firsts = self.parts.store.first_gaps(&of_live).await?;
        for (relay, url, live) in new {
            let probed = probes.get(&relay);
            let mut stored = Stored {
                gap_from_ms: None,
                no_live: self.refused_by(relay),
                unproven: probed.is_none_or(|p| p.probe.broad_filters_refused.is_none()),
                history_filter: probed
                    .and_then(|p| p.probe.history_filter)
                    .map(probe::filter_of),
                ladder: probed
                    .and_then(|p| p.backoff.as_ref())
                    .map_or_else(actor::Ladder::default, ladder_of),
                page: probed.and_then(|p| p.page),
                stated: stated.get(&relay).copied().unwrap_or_default(),
            };
            // Also of a relay with no live place: its revisits go on from there (`unread`).
            let gap_from_ms = match (firsts.get(&relay), self.parts.board.gap_of(relay)) {
                (Some(first), _) => Some(*first),
                (None, Some(from)) => from,
                (None, None) => self.parts.store.cursor(relay).await?,
            };
            self.parts.board.gap(relay, gap_from_ms);
            if live {
                stored.gap_from_ms = gap_from_ms;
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
        hub.forget(relay);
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
            return;
        }
        // A step that ran while the relay had no actor read no probe fields of it, and planned nothing for it.
        if !self.probes.contains_key(&relay) {
            self.read_probe(relay).await;
        }
        self.soon();
    }

    /// The actor of `stop` stops, and its open sessions end `interrupted` at the instant read.
    async fn stop_relay(&mut self, stop: registry::Stop) {
        let handle = self
            .parts
            .actors
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&stop.relay);
        self.refetch.stop_relay(stop.relay);
        self.probing.remove(&stop.relay);
        self.coming.remove(&stop.relay);
        self.unprobed.retain(|(_, r)| *r != stop.relay);
        // Each ends in the actor, by its stop.
        for session in stop.interrupted {
            if let Some(run) = self.runs.get_mut(&session) {
                run.stopped = true;
            }
        }
        if let Some(h) = handle {
            self.end_actor(stop.relay, h);
        }
    }

    /// Stops `actor` and waits for its end on a task of its own, then for the stage: the stage drops the reply of a
    /// session that it does not know, in the order of the reports of a channel, so with one on each it has taken every
    /// report of the actor by then, also the start of the gap that the next actor of the relay starts from.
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
            for sink in [stage.history, stage.live] {
                let (reply, echo) = oneshot::channel();
                let samples = Report::Samples {
                    session: NO_SESSION,
                    window: second(0),
                    reply,
                };
                if sink.send(samples).await.is_ok() {
                    let _ = echo.await;
                }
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
        self.fault(relay).is_some()
    }

    fn fault(&self, relay: RelayId) -> Option<OwnFault> {
        read_actors(&self.parts.actors).get(&relay)?.own_fault()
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

    /// The ways to `relays` now. The places in use are those of the relays with a session, a probe or a request of a
    /// refetch: a socket that is open for no work closes for the next dial.
    fn ways(&self, relays: impl IntoIterator<Item = RelayId>) -> Ways {
        let mut ways = Ways::new(self.history_pool);
        let works: BTreeSet<RelayId> = (self.runs.values().map(|r| r.relay))
            .chain(self.refetch.asked.keys().copied())
            .chain(self.probing.iter().copied())
            .chain(self.coming.keys().copied())
            .collect();
        for relay in works {
            if let Some((reach, host)) = self.reach(relay) {
                ways.works(relay, reach, &host);
            }
        }
        for relay in relays {
            if let Some((reach, host)) = self.reach(relay) {
                ways.add(relay, reach, &host);
            }
        }
        ways
    }

    /// The probe fields of the running relays; a probe waits (`unprobed`) for each relay with no class, an old probe, a run
    /// of NIP-77 errors, or with a key the class `live` of an earlier run (docs/spec/collect.md#class).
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
            .map(|p| (p.relay, self.judged(p)))
            .collect();
        self.unprobed.clear();
        for relay in relays {
            let p = probes.get(&relay);
            let probed_at = p.and_then(|p| p.probe.probed_at);
            let since = |d| probed_at.is_none_or(|at| now.duration_since(at).is_ok_and(|s| s >= d));
            let refused = p.and_then(|p| p.probe.broad_filters_refused);
            let old = since(probe::again(refused, self.setup.provenance));
            let class = p.and_then(|p| p.probe.class);
            // It can still serve pages, or have closed all of its history: the probe finds which.
            let first = self.logins.get(&relay);
            let lasts = first.is_some_and(|at| unix_s(now) >= at.saturating_add(LOGIN_LASTS_S));
            let closed = class == Some(Class::Nip77) && lasts && since(LOGIN_AGAIN);
            // A class that says that the relay gives no history can come from a run with no key, or from before the
            // relay let the key read: with one it holds for a run, as the answer to live (`refusals`).
            let unasked =
                self.setup.auth && class == Some(Class::Live) && !self.classed.contains(&relay);
            if class.is_some() && !unasked {
                self.classed.insert(relay);
            }
            let due = class.is_none()
                || old
                || closed
                || unasked
                || self.neg_errors.get(&relay).copied().unwrap_or(0) >= NEG_ERRORS;
            if due && !self.probing.contains(&relay) {
                self.unprobed
                    .insert((self.unreached.failures(relay), relay));
            }
        }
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
        let popular = Arc::clone(&self.popular);
        let seed = self.spread.hash_one(relay.0);
        tokio::spawn(async move {
            let ids = {
                let _read = reads.acquire().await;
                probe::step_ids((&store, &popular), Some(relay), now, seed).await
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
                self.logins.remove(&relay);
                self.ranges.probed(relay);
                tracing::debug!(relay_id = relay.0, class = ?p.probe.class, "relay probed");
                // Its new class holds from the next plan on, and that plan comes soon.
                self.read_probe(relay).await;
                self.soon();
            }
            Err(e) => {
                tracing::warn!(error = %e, relay_id = relay.0, "probe not written; probed again")
            }
        }
    }

    /// `p` with what `judge` found: the tick of the relay status rows writes it, and until then the row has the old values.
    fn judged(&self, mut p: pg::Probed) -> pg::Probed {
        if let Some(after) = self.parts.board.judged_of(p.relay) {
            apply(after, &mut p);
        }
        p
    }

    /// The probe fields of `relay` for the plans until the next step reads those of every one.
    async fn read_probe(&mut self, relay: RelayId) {
        match self.parts.store.probes(&[relay]).await {
            Ok(read) => {
                let read = read.into_iter().map(|p| (p.relay, self.judged(p)));
                self.probes.extend(read.collect::<Vec<_>>());
            }
            Err(e) => {
                self.probes.remove(&relay);
                tracing::warn!(error = %e, relay_id = relay.0, "probe fields not read; read again at the next step");
            }
        }
    }

    /// One step of `plan::next` on the inputs of now, applied in order. `since`: `None` with `since = "none"`, when only the
    /// windows of the operator are asked.
    async fn plan(
        &mut self,
        now: SystemTime,
        since: Option<u64>,
        probes: &BTreeMap<RelayId, pg::Probed>,
    ) -> Result<(), bigbrotr_store::Error> {
        let clock = unix_s(now);
        let now_ms = unix_ms(now);
        if self.coverage.is_none() {
            self.coverage = Some(self.parts.store.coverage(now).await?);
        }
        let read = self
            .asked_kinds
            .as_ref()
            .map(|(at, _)| *at + Duration::from_secs(revisit::DAY_S));
        if read.is_none_or(|next| next <= now) {
            let since = since.unwrap_or(u64::MAX);
            self.asked_kinds = Some((now, self.parts.store.asked_kinds(since).await?));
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
        let mut relays = Vec::new();
        // The relays that this step may give a session: none in its host pause, whose session would wait for a new
        // connection, in the wait of the ladder, or probed.
        let mut asked = HashSet::new();
        let mut held_hosts = HashMap::new();
        let mut waits = HashMap::new();
        if let Some(coverage) = &mut self.coverage {
            self.served = coverage.served(now);
        }
        let ways = self.ways(actors.iter().copied());
        let syncs = self.syncs.turns();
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
            }
            if let Some(wait) = self.wait_of(relay, can, held.as_ref(), now_ms) {
                waits.insert(relay, wait);
            }
            if held.is_none()
                && can
                && !(self.probing.contains(&relay)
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
            let probed_at = p.probe.probed_at.map(unix_ms);
            let broad_filters = p.probe.broad_filters_refused == Some(true);
            // The record alone knows of a session before the start of collect.
            let mut logins = of.refused.iter().filter(|r| {
                r.status == Status::RefusedAuth && probed_at.is_none_or(|at| r.started_ms >= at)
            });
            if class == Class::Nip77
                && let Some(r) = logins.next()
            {
                let at = u64::try_from(r.started_ms.div_euclid(1_000)).unwrap_or(0);
                self.logins.entry(relay).or_insert(at);
            }
            // A window that it refused so waits for the probe, which says how to ask it.
            let closed = class == Class::Nip77 && self.logins.contains_key(&relay);
            let sync = syncs.get(&relay).copied();
            let sync = sync.filter(|(id, _)| !(closed && self.syncs.is_refused(*id, clock)));
            // The rest of the revisits: history asks what is older than the recent window.
            let recent = plan::newest(class, clock).saturating_sub(revisit::RECENT_S);
            let (rest, old) = of.left(recent, probed_at);
            let recovered = [&of.recovered, old].concat();
            relays.push(plan::Relay {
                id: relay,
                class,
                top: of.top(),
                served: self.served.get(&relay).copied().unwrap_or(0),
                depth_limit: p.depth_limit.and_then(|d| u64::try_from(d).ok()),
                covered: of.covered(probed_at, broad_filters),
                present: of.present(probed_at, broad_filters),
                revisited: of.revisited,
                rest: rest.map(|(w, _)| w),
                denied: rest.and_then(|(_, denied)| denied),
                broad_filters,
                probed_at,
                refused: of.refused,
                recovered,
                range: self.ranges.of(relay),
                walks_history: !self.walked.contains(&relay),
                sync,
            });
        }
        let (relays, live): (Vec<_>, Vec<_>) =
            relays.into_iter().partition(|r| r.class != Class::Live);
        let mut inputs = Inputs {
            clock,
            // No second is above it, so no range is left.
            since: since.unwrap_or(u64::MAX),
            present: self.setup.present && since.is_some(),
            relays,
            busy: (self.runs.values().map(|r| r.relay))
                .chain(self.coming.keys().copied())
                .collect(),
            credit: self.parts.credit.get(),
            ways,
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
        self.planned.1 = !left.is_empty() || !syncs.is_empty();
        let (mut progress, mut of_revisits) = (None, HashSet::new());
        if since.is_some() {
            let states = (inputs.relays.iter().chain(&live))
                .map(|r| (r.id, plan::state(r, &inputs, left.contains_key(&r.id))));
            self.parts.board.history(states.collect());
            progress = Some(self.progress(&inputs, &left, holding, now_ms));
            of_revisits = self.revisit(&mut inputs, &live, &left, &mut asked);
        }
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
        if let Some(mut progress) = progress {
            let class = |r: &RelayId| probes.get(r).and_then(|p| p.probe.class);
            let credit = inputs.credit;
            let runs: HashSet<RelayId> = self.runs.values().map(|r| r.relay).collect();
            // As the starts of this step left them.
            let ways = self.ways(left.keys().copied());
            progress.left = (left.into_keys())
                .map(|r| (r, self.wait(r, (&runs, &ways), &waits, class(&r), credit)))
                .collect();
            self.parts.tally.history(progress);
        }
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
                for (relay, part, started) in store.audited_parts(from, &bottoms).await? {
                    let audits = of_relay.entry(relay).or_default();
                    audits.covered(part, started, clock);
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
            part,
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
                part,
                set: 0,
            };
            self.prepare(relay, coming, charge, most);
        } else {
            let of = (class, of, part);
            self.launch(relay, (window, window), of, None, charge, None)
                .await;
        }
        true
    }

    /// No other session of the method of `class` has its actor at work or its set in the making: of the revisits, or of
    /// history without `revisit`. Such a one starts whatever memory the others hold, so neither what the sessions left
    /// that a pause stopped nor those of the other kind stop it for good.
    fn alone(&self, class: Class, revisit: bool) -> bool {
        let neg = class == Class::Nip77;
        let comes = |c: &Coming| c.revisit.is_some() == revisit && c.neg() == neg;
        let works = |r: &Run| r.revisit.is_some() == revisit && (r.class == Class::Nip77) == neg;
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
            Lists::Neg => {
                if !alone && !account.held() {
                    let back = self.coming.values().map(|c| c.set).sum();
                    self.parts.hub.make_room(relay, memory::LEAST, back);
                }
                charge.set_room(alone)
            }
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
    /// first class; the second is that of the relay. `local` is the local set of a NIP-77 session, which `charge` counts.
    /// `false`: the relay has no actor; a later step starts it.
    async fn launch(
        &mut self,
        relay: RelayId,
        (window, range): (Window, Window),
        (class, of, part): (Class, Class, Part),
        local: Option<(Vec<(u64, EventId)>, HistoryAsks)>,
        mut charge: Charge,
        revisit: Option<Revisit>,
    ) -> bool {
        if let Some((set, _)) = &local {
            charge.set(memory::of_set(set.len()));
        }
        let session = self.parts.ids.next().await;
        let hub = &self.parts.hub;
        hub.run(session);
        // Before its first copy: a read after it finds in the record what the session itself brought. A walk of joined kinds
        // has no check that asks for it.
        let joins = revisit.as_ref().is_some_and(Revisit::joins);
        if local.is_none() && self.setup.provenance && !joins {
            let (store, hub) = (Arc::clone(&self.parts.store), hub.clone());
            tokio::spawn(async move {
                if let Err(e) = hub.months().read(&store, relay, window).await {
                    tracing::debug!(error = %e, relay_id = relay.0, "months of a walk not read; its check reads them");
                }
            });
        }
        // An audit goes on with nothing.
        if class == Class::Nip77 && !revisit.as_ref().is_some_and(Revisit::is_audit) {
            self.forget(hub.goes_on(relay, revisit.is_some(), session));
        }
        let local = local.map(|(ids, asks)| LocalSet {
            ids,
            asks: Some(asks),
            room: hub.account().of_piece(),
        });
        let sent = read_actors(&self.parts.actors)
            .get(&relay)
            .map(|h| match &revisit {
                Some(r) => match &r.what {
                    Again::Audit => h.audit(window, session, local.unwrap_or_default()),
                    Again::Joined(kinds, at) => {
                        h.joined(window, session, (kinds.clone(), *at), r.pages);
                    }
                    Again::Recent | Again::Newest => {
                        h.recent(window, class, session, local, r.pages);
                    }
                },
                None => match part {
                    Part::Every => h.history(window, class, session, local),
                    Part::Present => h.present(window, class, session, local),
                    Part::Sync(_) => h.sync(window, class, session, local),
                },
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
            ?part,
            "history session starts"
        );
        if let Part::Sync(id) = part
            && self.syncs.starts(id)
            && let Err(e) = job::sync_runs(&self.parts.store, id, self.now).await
        {
            tracing::warn!(error = %e, job = id, "the row of a window of relay sync does not say that it runs");
        }
        self.runs.insert(
            session,
            Run {
                relay,
                class,
                of,
                range,
                _charge: charge,
                own_close: false,
                stopped: false,
                revisit,
                part,
            },
        );
        true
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
            .filter(|r| r.class == Class::Nip77 || !r.broad_filters)
            // The next session of history goes up to the newest second: it is the first walk of the recent window.
            .filter(|r| {
                let newest = plan::newest(r.class, clock);
                left.get(&r.id).is_none_or(|gap| gap.t_to < newest)
            })
            .collect();
        let mut audits = self.audits.take();
        let mut due: Vec<(&plan::Relay, (Class, Window), Again)> = may
            .into_iter()
            .filter_map(|r| {
                let revisited = self.revisited.as_ref().and_then(|all| all.get(&r.id));
                let of_history = left.contains_key(&r.id);
                let last = revisit::Last::of(r, revisited, of_history || r.sync.is_some());
                let whole = self.wholes.get(&r.id).copied();
                let last = revisit::Last {
                    whole: whole.filter(|top| self.live_reads(r.id, *top, last.top)),
                    unread: self.unread(r.id, last.top),
                    early: match self.setup.traffic.cap {
                        0 => 0,
                        _ => revisit::EARLY_S,
                    },
                    ..last
                };
                let live = self.live_brings(r.id, r.class);
                let (by_list, joined) = self.beside_the_list(r, inputs);
                if let Some(recent) = revisit::due(r.class, live && !by_list, last, clock) {
                    let what = if live && by_list {
                        Again::Newest
                    } else {
                        Again::Recent
                    };
                    return Some((r, recent, what));
                }
                if let Some((window, what)) = joined {
                    return Some((r, (Class::Paged, window), what));
                }
                // The window of the operator comes before an audit. Where the pass goes on depends on whether the rows of the
                // last audit are read.
                if r.sync.is_some() || self.closing.values().any(|c| c.end.relay == r.id) {
                    return None;
                }
                // Of a relay that refuses broad filters no set is shown whole (docs/spec/collect.md#set-proof).
                let compares = r.class == Class::Nip77 && !r.broad_filters;
                let plan = audits.as_mut().filter(|_| compares)?;
                let is_pruned = |month: Partition| plan.pruned.contains(&month.value());
                let audits = plan.of_relay.entry(r.id).or_default();
                let window = audits.due(r, inputs.since, is_pruned, of_history, clock)?;
                Some((r, (r.class, window), Again::Audit))
            })
            .collect();
        self.audits = audits;
        due.sort_by_key(|(r, _, what)| {
            let audit = *what == Again::Audit;
            (audit, !inputs.ways.visits(r.id), r.served, r.id)
        });
        // Every month can be due at once, on every relay: while history has a backlog on one, it keeps half of its pool.
        let mut free = if left.is_empty() {
            usize::MAX
        } else {
            (self.history_pool / 2)
                .max(1)
                .saturating_sub(self.auditing())
        };
        for (r, (class, window), what) in due {
            let audit = what == Again::Audit;
            if audit && free == 0 {
                break;
            }
            let host = (class != Class::Nip77)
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
            let pages = match what {
                Again::Newest => pages.min(NEWEST_PAGES),
                _ => pages,
            };
            let revisit = Revisit {
                what,
                window,
                at: clock,
                walks: host,
                pages,
            };
            let coming = Coming {
                window,
                of: class,
                revisit: Some(revisit),
                part: Part::Every,
                set: 0,
            };
            self.prepare(r.id, coming, charge, most);
        }
        lacks
    }

    /// What `relay`, asked by a list of kinds, is asked once a day beside it (docs/spec/collect.md#joined-kinds): whether the
    /// newest events of every kind, as live alone names a list; and the window of the kinds that joined its list, which goes
    /// on below what the last such walk read. The hourly NIP-77 revisits of a relay whose history names no list ask every
    /// kind already.
    fn beside_the_list(
        &self,
        relay: &plan::Relay,
        inputs: &Inputs,
    ) -> (bool, Option<(Window, Again)>) {
        let actors = read_actors(&self.parts.actors);
        let Some(actor) = actors.get(&relay.id) else {
            return (false, None);
        };
        let history = actor.asks().list().cloned();
        let (live, known) = match relay.class {
            Class::Nip77 => (None, None),
            // A relay that no list reads now lacks the kinds that joined since one read it.
            _ => (actor.status().live_list, actor.known()),
        };
        let by_list = history.is_none() && live.is_some();
        let joined = history.or(live).or(known).and_then(|list| {
            let (at, lists) = self.asked_kinds.as_ref()?;
            let asked = lists.get(&relay.id)?;
            let kinds = HistoryAsks::joined(&list, &asked.kinds)?;
            let t_from = asked.since.max(inputs.since);
            let rest = asked.rest.filter(|(to, _)| t_from < *to);
            let (t_to, at) = rest.unwrap_or((inputs.clock, unix_ms(*at) - ROW_LATE_MS));
            let window = Window { t_from, t_to };
            (!window.is_empty()).then_some((window, Again::Joined(kinds, at)))
        });
        (by_list, joined)
    }

    /// The audits that have a place of the history pool, or wait for their local set with one.
    fn auditing(&self) -> usize {
        let coming = self.coming.values().filter_map(|c| c.revisit.as_ref());
        let of_runs = self.runs.values().filter_map(|r| r.revisit.as_ref());
        coming.chain(of_runs).filter(|r| r.is_audit()).count()
    }

    /// `revisit::Last::unread` of `relay`, whose sessions covered up to `top`; `None` with a live place, whose gap a
    /// recovery asks, and before any session.
    fn unread(&self, relay: RelayId, top: Option<u64>) -> Option<u64> {
        let top = top.filter(|_| !self.placed.live.contains(&relay))?;
        let live = self.parts.board.gap_of(relay).flatten();
        let live = live.and_then(|ms| u64::try_from(ms / 1_000).ok());
        Some(top.max(live.unwrap_or(0)).saturating_sub(3_600))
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
    fn prepare(&mut self, relay: RelayId, mut coming: Coming, charge: Charge, most: usize) {
        if coming.neg() {
            coming.set = charge.bytes().saturating_sub(memory::FIRST);
        }
        self.coming.insert(relay, coming.clone());
        let tx = self.ready_tx.clone();
        let window = coming.window;
        if !coming.neg() {
            // A count says how much of the recent window the quarter of the host holds. The other walks end at their few pages,
            // or ask few kinds.
            let counts = (coming.revisit.as_ref()).is_some_and(|r| r.what == Again::Recent);
            let counted = read_actors(&self.parts.actors)
                .get(&relay)
                .filter(|_| counts)
                .map(|h| h.count(window));
            tokio::spawn(async move {
                let ready = match counted {
                    Some(counted) => counted.await.map_or(Ready::Nothing, Ready::Count),
                    None if !counts => Ready::Count(None),
                    None => Ready::Nothing,
                };
                let _ = tx.send((relay, coming, ready, charge));
            });
            return;
        }
        let (store, reads) = (Arc::clone(&self.parts.store), Arc::clone(&self.set_reads));
        let (provenance, hub) = (self.setup.provenance, self.parts.hub.clone());
        let asks = read_actors(&self.parts.actors)
            .get(&relay)
            .map(|h| match coming.part {
                Part::Present => h.asks_present(),
                Part::Every | Part::Sync(_) => h.asks(),
            });
        tokio::spawn(async move {
            let Some(asks) = asks else {
                let _ = tx.send((relay, coming, Ready::Nothing, charge));
                return;
            };
            let set = async {
                if provenance {
                    hub.months().read(&store, relay, window).await?;
                    if hub.months().given().none(relay, window, i64::MAX) {
                        return Ok(NewestIds {
                            from: window.t_from,
                            ids: Vec::new(),
                        });
                    }
                }
                let _read = reads.acquire().await;
                newest_set(&store, window, relay, provenance, asks.kinds(), most).await
            };
            let ready = match set.await {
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
        if coming.neg() && matches!(ready, Ready::Nothing) {
            self.rest(relay);
        }
        let paused = |u| self.parts.table.paused(&u).is_some();
        let may = self.parts.credit.get() > 0 && !self.parts.board.url(relay).is_some_and(paused);
        let Coming {
            window,
            of,
            revisit,
            part: what,
            ..
        } = coming;
        match (ready, revisit) {
            (Ready::Set(part, set, asks), revisit) if may => {
                if matches!(&revisit, Some(r) if r.what == Again::Recent) {
                    // The room of the set holds the newest part alone.
                    self.leave(relay, window.t_from, part.t_from);
                }
                let class = (Class::Nip77, of, what);
                let local = Some((set, asks));
                self.launch(relay, (part, window), class, local, charge, revisit)
                    .await
            }
            (Ready::Count(count), Some(revisit)) if may => {
                if revisit.joins()
                    && let Some((_, lists)) = &mut self.asked_kinds
                {
                    lists.remove(&relay);
                }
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

    /// A revisit of `relay` did not ask `[t_from, t_to)` of its window (`Coverage::leave`).
    fn leave(&mut self, relay: RelayId, t_from: u64, t_to: u64) {
        if let Some(coverage) = &mut self.coverage {
            coverage.leave(relay, Window { t_from, t_to });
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
        let class = (Class::Paged, Class::Paged, Part::Every);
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
                relay,
                missed,
                unsent,
                refused,
                budget,
                violation,
            } => {
                if violation {
                    self.violated(relay);
                }
                // The connection of the relay did not bring the answer: neither a refusal nor credit 0 kept it back.
                if !refused && !budget {
                    self.reached(relay, unsent.is_empty());
                }
                let ended = self.refetch.came(relay, &missed, &unsent);
                self.end_refetch(&ended).await;
            }
            Toward::End { end, unserved } => self.ended(*end, unserved).await,
        }
    }

    /// The actor ended a session: its final row goes now.
    async fn ended(&mut self, e: SessionEnd, unserved: bool) {
        let own_fault = self.own_fault(e.relay);
        let Some(run) = self.runs.get_mut(&e.session) else {
            return;
        };
        // At a place that no request gets past the relay did not close anything.
        let closed = e.status == Status::Interrupted && !unserved && e.unclaimed.is_none();
        run.own_close = closed && !run.stopped && !own_fault;
        if unserved {
            let wait = u64::try_from(UNSERVED_WAIT.as_millis()).unwrap_or(u64::MAX);
            let now = u64::try_from(unix_ms(self.now)).unwrap_or(0);
            self.ladder.rest(run.relay, now.saturating_add(wait));
        }
        self.finish(e.session, e).await;
    }

    /// The final row of a session, through the stage; then the ladder and the range of the relay get its end.
    async fn finish(&mut self, session: SessionId, mut e: SessionEnd) {
        let Some(run) = self.runs.remove(&session) else {
            return;
        };
        // While no relay has history left, the steps alone plan.
        if self.planned.1 {
            self.soon();
        }
        let unproved = self.parts.hub.cut_unproved(&mut e);
        let audited = self.parts.hub.take_audited(session);
        let covered = !e.window.is_empty();
        // The relay answered down to here: what the session covers, and what it read below that and does not claim.
        let through = Window {
            t_from: (e.unclaimed)
                .filter(|w| w.t_to >= e.window.t_from)
                .map_or(e.window.t_from, |w| w.t_from),
            t_to: e.window.t_to,
        };
        let answered = !through.is_empty() || e.cut.is_some();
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
                audit: run.revisit.as_ref().is_some_and(Revisit::is_audit),
                present: run.part == Part::Present,
                sync: matches!(run.part, Part::Sync(_)),
                retry: e.retry.is_some(),
                since: (!run.revisit.as_ref().is_some_and(Revisit::joins)).then_some(e.asked_from),
                window: e.window,
                unclaimed: e.unclaimed,
                cut: e.cut,
                started_ms: e.started_ms,
                ended_ms: e.ended_ms,
                found: e.found,
                bytes: e.bytes,
                missing: e.missing,
            };
            self.sent.insert(session, sent);
        }
        // Where no live socket brings what a cut set lacks, pages ask it (docs/spec/collect.md#set-proof).
        let is_cut = e.cut.is_some() || e.status == Status::RefusedSize;
        if run.class == Class::Nip77
            && is_cut
            && matches!(&run.revisit, Some(r) if r.what == Again::Recent)
            && !self.live_brings(run.relay, run.of)
        {
            self.leave(run.relay, e.asked_from, e.window.t_to);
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
        // A fault of this installation cut the session: what it left with no answer is asked again as soon as that is over.
        let by_us = status == Status::Interrupted && (unread || self.own_fault(run.relay));
        let unanswered = by_us && !covered;
        if let Some(mut revisit) = run.revisit.clone() {
            if let Some(host) = &revisit.walks {
                self.walks.takes(host, revisit.at, e.pages);
                if e.status == Status::NoCredit && e.pages >= revisit.pages {
                    if revisit.what == Again::Recent {
                        self.walks.cuts(run.relay, revisit.at);
                    }
                    if covered {
                        // As its row (`net::actor::Handle::recent`): what the quarter cut stays unknown.
                        revisit.window = e.window;
                    }
                } else if e.status == Status::NoCredit {
                    self.walks.stopped(host, revisit.at, e.pages);
                }
            }
            // The session behind the login asks the window once more, and says how it went; and what a fault of this
            // installation cut is due at once.
            let is_last = !matches!(retry, Some(Retry::Auth(_))) && !unanswered;
            match revisit.what {
                // Its row says how far down it came: the next one goes on from there after the next read of the lists.
                Again::Joined(..) => {}
                Again::Audit if is_last => self.audited(run.relay, &revisit, status, e.window),
                Again::Recent | Again::Newest if is_last => {
                    self.revisited((run.relay, e.access), &revisit, status, e.window);
                }
                _ => {}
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
            && !answered
            && status != Status::Violation
            && retry.is_none()
            && in_the_end.spans_months();
        // It can close NIP-77 alone: the next probe says so. A refused range of several months says nothing of the relay.
        let login = status == Status::RefusedAuth && e.method == Method::Neg && !of_length;
        if login {
            self.logins.entry(run.relay).or_insert(unix_s(self.now));
        }
        if let Part::Sync(id) = run.part
            && !matches!(retry, Some(Retry::Auth(_)))
        {
            let probe = self.probes.get(&run.relay).map(|p| &p.probe);
            // The plan asks this window by pages (docs/spec/collect.md#history-asks).
            let by_pages = e.cut.is_some()
                || status == Status::RefusedSize
                    && run.class == Class::Nip77
                    && probe.is_some_and(|p| p.broad_filters_refused != Some(true));
            let ours = run.stopped || by_us || unproved || !asked;
            let came = Came {
                status,
                covered: through,
                again: ours || of_length || by_pages || login || e.unclaimed.is_some(),
                at: unix_s(self.now),
            };
            self.syncs.came(id, came);
            self.end_syncs().await;
        } else if status == Status::Refused {
            self.syncs.refuses(run.relay, unix_s(self.now));
            self.end_syncs().await;
        }
        // A window of the operator is no pass: only an audit writes what the relay lost, and history asks no month twice.
        if run.part == Part::Every && history && e.method == Method::Neg {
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
                    status: e.unclaimed.map_or(status, |_| Status::Ok),
                    fit: e.fit,
                    covered: through,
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
            Some(audited) => self.gone(session, e, audited),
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
                _ if answered => *errors = 0,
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
            self.ladder_end(run.relay, status, of, (answered, run.own_close));
        }
        if unproved {
            self.rest(run.relay);
        }
    }

    /// Our own store did not give what a session of `relay` needs: the next one waits as long as a step, as its read can
    /// fail too.
    fn rest(&mut self, relay: RelayId) {
        // The clock of now: the last plan can be up to a step ago.
        let until = unix_ms((self.setup.clock)() + self.setup.every);
        self.ladder.rest(relay, u64::try_from(until).unwrap_or(0));
    }

    /// The final row of `session` goes to the stage.
    async fn close(&self, session: SessionId, e: SessionEnd) {
        self.parts.hub.end(session);
        let sink = &self.parts.stage.history;
        if sink.send(Report::SessionEnd(e)).await.is_err() {
            tracing::warn!(session = session.0, "the stage has ended: no final row");
        }
    }

    /// The final row of the audit `session` waits for the read of what it proves gone, on a task of its own: the ids of a
    /// month can be many. The read waits until what came before the end is in the record: a version that the relay no
    /// longer lists has its newer one among the events that this audit got.
    fn gone(&mut self, session: SessionId, end: SessionEnd, mut audited: Audited) {
        let (store, reads) = (Arc::clone(&self.parts.store), Arc::clone(&self.gone_reads));
        let (relay, access, ended_ms) = (end.relay, end.access, end.ended_ms);
        let (window, done) = (end.window, self.gone_tx.clone());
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
            let held = std::mem::take(&mut audited.held);
            let (have, claims) = (&audited.have, (access, &audited.kinds, ended_ms));
            let proved = removals::gone(&store, relay, window, have, held, claims).await;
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
        self.closing.insert(session, Closing { end, read });
    }

    /// What the audit `session` proves is read, and its final row goes; `None`: it was not, and the session covers nothing.
    async fn proved(&mut self, session: SessionId, proved: Option<Proved>) {
        let Some(Closing { mut end, read }) = self.closing.remove(&session) else {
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
                let audits = self.audits.as_mut();
                if let Some(audits) = audits.and_then(|p| p.of_relay.get_mut(&end.relay)) {
                    audits.again(end.window, unix_s((self.setup.clock)()));
                }
                end.status = Status::Interrupted;
                end.takes_back(end.window.t_to);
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

    /// A request of a refetch to `relay` broke the 1% rule (docs/spec/collect.md#verification): it is of no session of
    /// the relay, so the relay gets its violation wait here, as from a session (docs/spec/collect.md#history-wait).
    fn violated(&mut self, relay: RelayId) {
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

    /// The bodies of a refetch at a plan step (`refetch::Refetch`): the rows that are done go, then the ids of the
    /// others are asked at the relays that can get work. A request goes behind the session of its relay, if one runs.
    async fn refetch(&mut self) {
        let credit = self.parts.credit.get() > 0;
        self.refetch.credited(self.now, credit);
        let stored = self.parts.hub.take_stored();
        self.end_refetch(&stored).await;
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
        if !credit {
            return;
        }
        let can = ways.clone();
        let can = |relay: RelayId| {
            let url = self.parts.board.url(relay);
            can.can(relay) && url.is_some_and(|u| self.parts.table.paused(&u).is_none())
        };
        let step = self.refetch.step(can, |relay| ways.take(relay));
        for (relay, ids) in step.requests {
            let session = match self.refetch.sessions.get(&relay) {
                Some(s) => *s,
                None => {
                    let s = self.parts.ids.next().await;
                    self.parts.hub.refetch(s);
                    self.refetch.sessions.insert(relay, s);
                    s
                }
            };
            self.refetch.asked.insert(relay, ids.clone());
            match read_actors(&self.parts.actors).get(&relay) {
                Some(h) => h.fetch(ids, session),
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
    async fn end_refetch(&mut self, ids: &[EventId]) {
        if ids.is_empty() {
            return;
        }
        if let Err(e) = self.parts.store.end_refetch(ids).await {
            tracing::warn!(error = %e, ids = ids.len(), "rows of a refetch not deleted; asked again");
        }
    }
}

/// Answers the spot checks (docs/spec/collect.md#spot-checks), one at a time in the order they come, on a task beside
/// the runner: a session holds permits for the answer until it has its ids, so the answer waits for no plan step and no
/// end of a session (docs/spec/flow.md#idle-pools).
struct Checker {
    /// The last session of each relay that got targets, and these: no later check of it asks them again.
    targets: HashMap<RelayId, (SessionId, HashSet<EventId>)>,
    store: Arc<Store>,
    hub: Hub,
    actors: Actors,
    provenance: bool,
    spread: RandomState,
    pools: Elsewhere,
}

/// What a spot check asks, and what its session says of the targets of deletion requests.
#[derive(Debug, Default)]
struct Asks {
    /// The sample of the have ids, or of the missing known ids of a walk.
    known: Vec<Known>,
    elsewhere: Vec<Known>,
    /// The targets that the relay served by id before and that its lists leave out now.
    again: Vec<Known>,
    /// Every target of the window that the relay served by id before.
    served: HashSet<EventId>,
}

/// The targets of new deletion requests that a session asks.
#[derive(Debug, Default)]
struct Due {
    ids: Vec<Known>,
    /// The first sighting of the last request that they are of; `None`: not read.
    to_ms: Option<i64>,
    /// Those that the relay lost, as the record says.
    lost: HashSet<EventId>,
}

impl Checker {
    /// Runs until the runner ends it.
    async fn run(mut self, mut checks: mpsc::UnboundedReceiver<SpotCheck>) {
        // A set aborts its task when it is dropped: the read never outlives the checker.
        let mut before = JoinSet::new();
        let mut is_first = self.provenance;
        while let Some(check) = checks.recv().await {
            if std::mem::take(&mut is_first) {
                let parts = (Arc::clone(&self.store), self.hub.clone());
                let (tried, answer) = oneshot::channel();
                before.spawn(requests_before(parts, check.stretch.started, tried));
                let _ = tokio::time::timeout(BEFORE_WAIT, answer).await;
            }
            let mut asks = match self.ids(&check).await {
                Ok(asks) => asks,
                Err(e) => {
                    // Nothing tested proves nothing: the session covers no part of this stretch or below it. It goes
                    // on, as no answer fails the check but a served id.
                    let top = check.stretch.window.t_to;
                    self.hub.unproved(check.session, top);
                    let why =
                        "ids of a spot check not read; the session covers nothing from here down";
                    tracing::warn!(error = %e, session = check.session.0, top, "{why}");
                    Asks::default()
                }
            };
            if self.provenance {
                self.targets(&check, &mut asks).await;
            }
            let Asks {
                known, elsewhere, ..
            } = asks;
            if check.of_neg.is_some() && !known.is_empty() {
                self.hub.proves(check.session, |p| p.checked = true);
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

    /// The targets that the session of `check` asks after its checks, once a session and at most a sample
    /// (docs/spec/collect.md#spot-checks, "Deleted targets"): those that are due, then those of `asks.again`, at random. The
    /// others are of no other sample either.
    async fn targets(&mut self, check: &SpotCheck, asks: &mut Asks) {
        let (session, relay) = (check.session, check.relay);
        if self
            .targets
            .get(&relay)
            .is_none_or(|(of, _)| *of != session)
        {
            let due = match self.due(check).await {
                Ok(due) => due,
                Err(e) => {
                    tracing::warn!(error = %e, session = session.0, "targets of deletion requests not read; a later session asks them");
                    Due::default()
                }
            };
            let Due {
                mut ids,
                mut to_ms,
                lost,
            } = due;
            if ids.is_empty()
                && let Some(to_ms) = to_ms.take()
            {
                self.hub.targeted(session, relay, to_ms);
            }
            let of_due: HashSet<EventId> = ids.iter().map(|k| k.id).collect();
            let seed = self.spread.hash_one(("again", session.0));
            let mut rest = Reservoir::of(samples::SAMPLE.saturating_sub(ids.len()), seed);
            let again = asks.again.iter().filter(|k| !of_due.contains(&k.id));
            again.for_each(|k| rest.offer(*k));
            ids.extend(rest.ids());
            let asked: HashSet<EventId> = ids.iter().map(|k| k.id).collect();
            if !asked.is_empty() || !asks.served.is_empty() {
                let missed = asks.known.iter().chain(&asks.again).map(|k| k.id);
                let targets = spot::Targets {
                    sampled: Sampled(vec![(SpotKind::DeletedTarget, ids)]),
                    to_ms,
                    served: std::mem::take(&mut asks.served),
                    missed: match check.of_neg {
                        Some(_) => HashSet::new(),
                        None => missed.filter(|id| asked.contains(id)).collect(),
                    },
                    lost,
                };
                let named = targets.sampled.ids(SpotKind::DeletedTarget);
                self.hub.targets(session, targets);
                if !named.is_empty()
                    && let Some(h) = read_actors(&self.actors).get(&relay)
                {
                    h.targets(session, named);
                }
            }
            if !asked.is_empty() {
                self.targets.insert(relay, (session, asked));
            }
        }
        if let Some((of, ids)) = self.targets.get(&relay)
            && *of == session
        {
            asks.known.retain(|k| !ids.contains(&k.id));
            asks.elsewhere.retain(|k| !ids.contains(&k.id));
        }
    }

    /// The targets of the deletion requests that the relay of `check` gave first at least `TARGET_AFTER_S` before the start
    /// of the session and since the last ones asked, at most a sample at random. The need sample keeps its ids.
    async fn due(&self, check: &SpotCheck) -> Result<Due, bigbrotr_store::Error> {
        let (relay, access) = (check.relay, check.access);
        let started = check.stretch.started.saturating_sub(TARGET_AFTER_S);
        let to_ms = i64::try_from(started.saturating_mul(1_000)).unwrap_or(i64::MAX);
        let Some((from_ms, given)) = self.hub.requests_due(relay, to_ms) else {
            return Ok(Due::default());
        };
        let mut due = Due {
            to_ms: Some(to_ms),
            ..Due::default()
        };
        if given.is_empty() {
            return Ok(due);
        }
        let named = check.of_neg.as_ref();
        let named = named.map_or_else(Vec::new, |n| n.sampled.ids(SpotKind::Need));
        let from = UNIX_EPOCH + Duration::from_millis(u64::try_from(from_ms).unwrap_or(0));
        let seed = self.spread.hash_one(("targets", check.session.0));
        let most = u32::try_from(samples::SAMPLE + named.len()).unwrap_or(u32::MAX);
        let targets = (self.store)
            .deletion_targets(relay, &given, from, (most, seed), access)
            .await?;
        let targets = targets.into_iter().filter(|t| !named.contains(&t.id));
        let targets = targets.take(samples::SAMPLE).map(|t| Known {
            id: t.id,
            kind: t.kind,
            created_at: t.created_at,
        });
        due.ids = targets.collect();
        let seconds: BTreeSet<u64> = due.ids.iter().map(|k| k.created_at).collect();
        if let (Some(first), Some(last)) = (seconds.first(), seconds.last()) {
            let range = (*first, last.saturating_add(1));
            let lost = dedupe::lost_ids(&self.store, (relay, access), range, || seconds.clone());
            due.lost = lost.await?.into_iter().map(|(_, id)| id).collect();
        }
        Ok(due)
    }

    /// Takes out of `gone`, ids that a list of the session of `check` leaves out, the targets of deletion requests that the
    /// relay served by id before, `served`, and gives those that it can ask again.
    async fn again(
        &self,
        check: &SpotCheck,
        gone: &mut Vec<Known>,
        served: &HashSet<EventId>,
    ) -> Result<Vec<Known>, bigbrotr_store::Error> {
        let mut again: Vec<Known> = gone.extract_if(.., |k| served.contains(&k.id)).collect();
        let stretch = &check.stretch;
        if check.of_neg.is_none() {
            again.retain(|k| samples::checked(k.kind) && stretch.claims(k.created_at, k.kind));
            return Ok(again);
        }
        // A list has the newest version alone, so the absence of another one says nothing of it.
        again.retain(|k| stretch.kinds.claimed(k.kind));
        let versions = again.iter().filter(|k| k.kind.has_versions());
        let versions: Vec<(u64, EventId)> = versions.map(|k| (k.created_at, k.id)).collect();
        if !versions.is_empty() {
            let newest = self.store.newest_versions(&versions).await?;
            again.retain(|k| !k.kind.has_versions() || newest.contains(&k.id));
        }
        Ok(again)
    }

    /// The ids of a spot check: of a walk a sample of the missing known ids of its stretch, from a read of the known
    /// ids of the stretch at the check (`relay_set`), so a walk holds none of them between two checks; of a NIP-77 session
    /// a sample of its have ids; and of each session the ids held elsewhere. None with provenance `off`, which keeps no
    /// relay's ids.
    async fn ids(&mut self, check: &SpotCheck) -> Result<Asks, bigbrotr_store::Error> {
        if !self.provenance {
            return Ok(Asks::default());
        }
        let window = check.stretch.settled();
        let seed = self.spread.hash_one((check.session.0, window.t_from));
        let of_neg = check.of_neg.as_ref();
        let months = self.hub.months();
        months
            .read(&self.store, check.relay, check.stretch.window)
            .await?;
        // What came since the session began is no id that it misses, and none that the relay lost before.
        let gave_none = |of| {
            let given = months.given();
            given.none(check.relay, of, check.stretch.given_by())
        };
        let gone = match of_neg {
            Some(neg) => neg.have.clone(),
            None if window.is_empty() => Vec::new(),
            None => {
                let given = |span| !gave_none(span);
                let of = (check.relay, check.access);
                let of_relay = relay_set(&self.store, window, of, given).await?;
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
        let mut gone: Vec<Known> = gone.collect();
        let served = if gone.is_empty() {
            HashSet::new()
        } else {
            let range = (check.stretch.window.t_from, check.stretch.window.t_to);
            let mut served = self.store.served_targets(check.relay, range).await?;
            self.hub.serves(check.relay, &mut served);
            served
        };
        let again = self.again(check, &mut gone, &served).await?;
        let known = if of_neg.is_some() {
            spot::have_sample(gone, &check.stretch.kinds, seed)
        } else {
            let (count, known) = spot::missing_known(gone, &check.stretch, seed);
            self.hub.missing_known(check.session, count);
            known
        };
        let back = if gave_none(check.stretch.window) {
            Vec::new()
        } else {
            self.returned(check).await?
        };
        if !back.is_empty() {
            self.hub.proves(check.session, |p| p.back.extend(back));
        }
        // A pool that holds no id to ask is read on over its whole month.
        let elsewhere = if window.is_empty() || !check.stretch.kinds.has_checked() {
            Vec::new()
        } else {
            let stretch = (&check.stretch, window);
            self.pools
                .sample(check.relay, stretch, (seed, now_ms()))
                .await?
        };
        Ok(Asks {
            known,
            elsewhere,
            again,
            served,
        })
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

/// Gives `hub` the deletion requests that every relay gave before this process and whose targets no session asked, those of
/// `TARGETS_BACK_S` at most before the session of the first check, which started at the second `started`: one read for all
/// the relays, tried until the record answers. `tried` falls after the first try, good or not.
async fn requests_before(
    (store, hub): (Arc<Store>, Hub),
    started: u64,
    tried: oneshot::Sender<()>,
) {
    let mut tried = Some(tried);
    let at = |second| UNIX_EPOCH + Duration::from_secs(second);
    let oldest = at(started.saturating_sub(TARGET_AFTER_S + TARGETS_BACK_S));
    // Of each request the two rows that two methods can give it, and one more.
    let most = 2 * requests::NEW + 1;
    let cut = (u32::try_from(most).unwrap_or(u32::MAX), hub.request_seed());
    loop {
        match store.deletion_requests((oldest, at(started)), cut).await {
            Ok(before) => {
                hub.requests_before(before, most, (unix_ms(oldest), now_ms()));
                return;
            }
            Err(e) => {
                tracing::warn!(error = %e, "deletion requests before the start not read; no session asks their targets yet");
                tried.take();
                tokio::time::sleep(BEFORE_AGAIN).await;
            }
        }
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
/// of `read_spans` that `given` says the relay gave something of, which gets the rows of this relay alone. Only with
/// provenance `all`: with `off` the record holds no ids of a relay.
async fn relay_set(
    store: &Store,
    window: Window,
    of: (RelayId, Access),
    given: impl Fn(Window) -> bool,
) -> Result<Vec<(u64, EventId)>, bigbrotr_store::Error> {
    let spans = read_spans(window).filter(|span| given(*span));
    let spans: Vec<(u64, u64)> = spans.map(|span| (span.t_from, span.t_to)).collect();
    if spans.is_empty() {
        return Ok(Vec::new());
    }
    dedupe::relay_set(store, (window.t_from, window.t_to), spans, of).await
}

/// The local set of a NIP-77 session of `relay` that asks only `kinds`: the ids of the newest part of `window` that has at
/// most `most` of them, or of its top second. With provenance `off` the set is every id of the part.
pub(crate) async fn newest_set(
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
