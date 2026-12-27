//! The admission stage (docs/spec/code.md#interfaces, `admit::stage`): the reports of the actors become the rows of
//! the chain, and the stage sets W, the receive time up to which it has sent every row that the actors read.
//!
//! Each admitted copy is checked against the filter of its session (`out_of_filter`, docs/spec/code.md#admitted), then
//! the dedupe map decides whether it brings its body (docs/spec/collect.md#dedupe-map): a known id is only a sighting;
//! an id that the map does not know waits for the known read, which calls it known when the record has it and new when
//! not, or goes to the chain unread when it is live. Every verdict is counted once in `bb_collect_admitted_total`, and
//! each copy that goes to the chain once in the tally of the stage summary, with how the map decided it
//! (`stages::Decided`).
//!
//! The stage is the only writer of the map; the actors read the fingerprints of their copies from it
//! (`fingerprints`, docs/spec/collect.md#verification, step 8). The need ids of a NIP-77 session become held
//! `KnownId` values or `wanted` rows here (docs/spec/collect.md#nip77, "need"); the stage answers the samples of the
//! session from what it holds, and at the end that its actor reports hands the held ids to the writer as `neg`
//! sightings when the samples passed, else drops them (docs/spec/collect.md#spot-checks, `spot::Claims`).
//!
//! No report waits for PostgreSQL: the statements on `wanted` go one at a time through a line of their own beside the
//! reports (`Step`, docs/spec/collect.md#wanted-line).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::permit::{Permit, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, Event, EventId, Method, RelayId, SessionId};
use bigbrotr_net::actor::{
    CheckedId, Fingerprints, IdOutcome, Judged, Report, Retry, Samples, SessionEnd, SessionOpen,
    Sinks, Skipped, Took,
};
use bigbrotr_net::addr;
use bigbrotr_net::neg::ListPermit;
use bigbrotr_store::Store;
use bigbrotr_store::chain::{Clock, Item, Rows as ToChains};
use bigbrotr_store::dedupe::fallback::{self, Key, Stored};
use bigbrotr_store::dedupe::known;
use bigbrotr_store::dedupe::{KnownId, Recent, Seen};
use bigbrotr_store::governor::Neg;
use bigbrotr_store::writer::{
    Ack, Change, CheckRow, Claim, ColdBytes, Lane, Lanes, SampleOutcome, SampleRow, SessionMethod,
    SessionRow, Stream,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, MissedTickBehavior};

use super::evidence::Evidence;
use super::flow::{New, Shares, changed};
use super::memory::{self, Account, Charge, Lists};
use super::metrics::AdmitMetrics;
use super::removals::{Audited, Proved};
use super::rows::Board;
use super::scheduler::unserved::{Sums, Tallies, Tally, WANTED_BYTES};
use super::scheduler::{fetch, share};
use super::spot::{self, AskedKinds, Claims, Named, Sampled, Stretch, Targets, Verdict};
use super::stages::{self, Decided};
use crate::config::WantedRows;
use crate::metrics::{SpotKind, SpotResult};

/// How often the stage moves W.
const WATERMARK_EVERY: Duration = Duration::from_millis(500);
/// W stays this far behind the time of the mark that came back: an actor stamps a frame, admits it on the verify pool
/// (its turn behind at most one copy of each other socket part, then one parse, one id and one signature check: 90 ms
/// for 4,000 parts on 4 threads, `bigbrotr_net::verify`, well under this) and sends the copy. So a copy that asked for
/// its place on the channel after the mark has a receive time after W.
const GRACE_MS: i64 = 1_000;
/// A failed read of the record is sent again after this wait, doubled at each failure up to `READ_RETRY_MAX`: the
/// copies wait, as the epochs do while ClickHouse does not answer.
const READ_RETRY_FIRST: Duration = Duration::from_millis(100);
const READ_RETRY_MAX: Duration = Duration::from_secs(5);
/// A known read has a cost of its own beside that of its ids: on a month of 12 M events in 11 parts an id costs 0.7 ms of
/// CPU in a read of 10, 130 us in one of 100 and 37 us in one of 1,000 (measured). So the next read waits for this many
/// copies, or for this many times as long as the last one took: then a trickle of copies keeps a read at work for a
/// tenth of the time at most, and a stream of them never waits for a clock. A read holds its retries while the engine is
/// away, so the rest after it is never longer than `READ_RETRY_MAX`.
const READ_IDS: usize = 1_000;
const READ_REST: u32 = 9;
/// The key of the copies that the filter of their session did not ask for: a count of the session rows and a result
/// of `bb_collect_admitted_total` (docs/spec/collect.md#verification).
pub(super) const OUT_OF_FILTER: &str = "out_of_filter";

/// The kinds of the requests to delete: a deletion (NIP-09) and a request to vanish (NIP-62).
const REQUESTS: [u16; 2] = [5, 62];

/// One known read (docs/spec/collect.md#dedupe-map): the ids of the first list whose body is stored, and what `events`
/// holds of the second, the keys of the bodies that a refetch asked. It answers once the engine answered; the role's read
/// tries again until then.
pub(super) type Read = Arc<dyn Fn(Vec<Key>, Vec<Key>) -> InFlight + Send + Sync>;

type InFlight = Pin<Box<dyn Future<Output = (HashSet<EventId>, Vec<Stored>)> + Send>>;

/// The known read of the ids that a relay listed: those with a stored body. As `Read` else.
pub(super) type Listed =
    Arc<dyn Fn(Vec<EventId>) -> Pin<Box<dyn Future<Output = Vec<KnownId>> + Send>> + Send + Sync>;

/// A mark of W on its way to a place on the channel of live (`Stage::mark`).
type Marking = Pin<Box<dyn Future<Output = ()> + Send>>;

/// One write of the `wanted` rows of NIP-77 need ids that `relay` announced and whose body is not in hand. It
/// answers with the rows added once PostgreSQL holds them; the role's write tries again until then.
pub(super) type Want =
    Arc<dyn Fn(RelayId, Vec<EventId>) -> Pin<Box<dyn Future<Output = u64> + Send>> + Send + Sync>;

/// One read of the relays that announced each id of the first list, and of those with a row of a refetch for each id of
/// the second, as (id, relay) pairs. It answers once PostgreSQL answered; the role's read tries again until then.
pub(super) type Announcers = Arc<
    dyn Fn(Vec<EventId>, Vec<EventId>) -> Pin<Box<dyn Future<Output = Rows> + Send>> + Send + Sync,
>;

/// The answer of `Announcers`: the rows of NIP-77 ids, then those of refetches.
type Rows = (Vec<(EventId, RelayId)>, Vec<(EventId, RelayId)>);

/// The dedupe map of the role. The stage is its only writer; the actors only read it, through `fingerprints`.
pub(super) type SharedMap = Arc<RwLock<Recent>>;

/// The fingerprint lookup of the actors (docs/spec/collect.md#verification, step 8): the fingerprint of the verified
/// signature of an id that the map knows. It never waits: while the stage writes the map, the copy gets the full
/// check, which is always right, so no actor waits on the stage for a copy. A fingerprint read here and gone from the
/// map before the copy reaches the stage is still right: it is the fingerprint of a signature that passed the full
/// check for the same id.
pub(super) fn fingerprints(map: &SharedMap) -> Fingerprints {
    let map = Arc::clone(map);
    Arc::new(move |id| map.try_read().ok()?.fingerprint(id))
}

/// What the stage gives the history runner of a history session that the runner named (`Hub::run`), in the order
/// of the reports of its actor and after the rows of its need ids (`Stage::in_line`).
#[derive(Debug)]
pub(super) enum Toward {
    /// The end of a body request (`Report::Fetched`), less its counts, which the stage took.
    Fetched {
        session: SessionId,
        relay: RelayId,
        missed: Vec<EventId>,
        unsent: Vec<EventId>,
        refused: bool,
        budget: bool,
        violation: bool,
    },
    /// The actor ended the session: the runner writes its final row (`Hub::end`).
    End(SessionEnd),
}

/// `session` of `relay` waits for the ids of the spot check of `stretch`, with permits for their answer in its hands.
/// It goes to `history::Checker` and not to the runner, whose plan step can take minutes.
#[derive(Debug)]
pub(super) struct SpotCheck {
    pub(super) session: SessionId,
    pub(super) relay: RelayId,
    pub(super) access: Access,
    pub(super) stretch: Stretch,
    /// `None` for a walk (`Handle::check`).
    pub(super) of_neg: Option<NegCheck>,
}

/// What a check of a NIP-77 session has of its own.
#[derive(Debug)]
pub(super) struct NegCheck {
    /// Its need sample.
    pub(super) sampled: Sampled,
    /// The have ids that their sample is drawn from (`spot::have_sample`), with their `created_at`.
    pub(super) have: Vec<(u64, EventId)>,
    /// The reply of `Report::Samples`.
    pub(super) reply: oneshot::Sender<Samples>,
}

/// A body whose `wanted` rows go: `server` served it, at `at_ms`; `None`: it was here when the sweep found the rows
/// (`Hub::known`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Body {
    id: EventId,
    server: Option<RelayId>,
    at_ms: i64,
    /// A refetch asked it (`Hub::refetch`): only the rows of a refetch go, with no `neg` sighting, as no relay
    /// announced the id in one of them.
    refetch: bool,
}

/// Deletes of `wanted` rows that the chain has and no acknowledged epoch is known to hold.
struct Deletes {
    /// The lane whose acknowledgement they wait for: first that of live, which can still have the body of an id, then
    /// that of history, which holds them (`Stage::confirm`).
    lane: Lane,
    /// The W that the stage had sent before that wait: an acknowledged epoch of the lane whose W is above it ends the
    /// wait, once their relays have no cold row in the lane received at or before `at_ms`.
    w_ms: i64,
    at_ms: i64,
    relays: BTreeSet<RelayId>,
    ids: Vec<EventId>,
}

/// The read of what an audit proves gone waits (`Hub::in_the_record`).
struct Settling {
    /// The lane whose acknowledgement it waits for, as in `Deletes`.
    lane: Lane,
    relay: RelayId,
    /// The end of the audit.
    at_ms: i64,
    told: oneshot::Sender<()>,
}

/// Where the stage and the history runner meet. The runner names its history sessions; the stage then gives it their
/// reports (`Toward`) in place of writing their final row, and sends the ids that the runner attaches to a final row
/// right after that row (docs/spec/collect.md#nip77). The Tallies of the runner's NEG sessions live here, under one lock, so
/// that the stage gives a Tally its wanted ids before their `wanted` rows exist and each sighting as it hands it to
/// the chain, and the runner each third failure, in the order in which they happen (docs/spec/collect.md#nip77,
/// "Unserved ids"). Clones share the state.
#[derive(Clone)]
pub(super) struct Hub {
    tx: mpsc::UnboundedSender<Toward>,
    checks: mpsc::UnboundedSender<SpotCheck>,
    state: Arc<Mutex<HubState>>,
    /// The memory of the sessions, of the stage and of the runner (docs/spec/flow.md#history-memory).
    account: Account,
}

#[derive(Default)]
struct HubState {
    /// The runner has ended (`Hub::close`).
    closed: bool,
    /// The sessions of the sweep that ask the ids of a refetch (`Hub::refetch`).
    refetches: HashSet<SessionId>,
    /// The bodies that are in the chain or in the record and whose rows no delivery (`Delivery`) has taken yet: those
    /// that a body fetch brought, and those of `Hub::known`.
    came: VecDeque<Body>,
    /// Each id whose rows go, from `came` until an acknowledged epoch holds its delete, with the number of bodies that
    /// hold it: the sweep leaves its rows (`Hub::leaving`).
    leaving: HashMap<EventId, u32>,
    /// The bodies in `leaving` whose deletes the chain does not have yet: they wait for a batch or for PostgreSQL.
    waiting: usize,
    deletes: Vec<Deletes>,
    /// The ids that left `leaving` while the sweep reads a page (`Hub::page`); `None`: it reads none.
    left: Option<HashSet<EventId>>,
    sessions: HashSet<SessionId>,
    /// Those of the runner that their actor has not begun: no `SessionOpen` of them came.
    queued: HashSet<SessionId>,
    /// The most ids that a NIP-77 session may want of each relay whose connections ended before its bodies came
    /// (`Hub::narrow`).
    rooms: HashMap<RelayId, u64>,
    tallies: Tallies,
    /// The void `wanted` rows of each NIP-77 session that failed its checks, with its relay, in id order, until the
    /// runner takes its Tally (`Hub::void`).
    void: HashMap<SessionId, (RelayId, Arc<[EventId]>)>,
    /// The top of the highest stretch of each history session whose ids were not read for its spot check
    /// (`Hub::unproved`), until its end takes it.
    unproved: HashMap<SessionId, u64>,
    /// The missing known ids of the stretches of each walk so far (`Hub::missing_known`), until its final row takes them.
    missing_known: HashMap<SessionId, u64>,
    /// The ids of the last spot check of each session that waits for its result (`Hub::sampled`).
    sampled: HashMap<SessionId, Sampled>,
    /// The targets of each session that its actor has, until they are answered or the session ends.
    targets: HashMap<SessionId, Targets>,
    /// Of each relay, the first sighting of a deletion request, Unix milliseconds, up to which a session asked the targets
    /// (`Hub::targets_since`).
    targeted: HashMap<RelayId, i64>,
    /// The newest arrival of a deletion request from each relay in this process.
    requested: HashMap<RelayId, i64>,
    /// What each session proves of the ids that its relay gave before (`Hub::proves`), until its final row takes it.
    proved: HashMap<SessionId, Proved>,
    /// The reconciliation of each audit whose samples passed, until the runner ends it (`Hub::take_audited`).
    audited: HashMap<SessionId, Audited>,
    /// The months of the ids that the relay served to the checks of each session (`Hub::take_holes`).
    holes: HashMap<SessionId, BTreeSet<Partition>>,
    settling: Vec<Settling>,
}

impl HubState {
    /// The rows of `ids` go: a delivery takes each of them once.
    fn leaves<'a>(&mut self, ids: impl Iterator<Item = &'a EventId>) {
        for id in ids {
            *self.leaving.entry(*id).or_default() += 1;
            self.waiting += 1;
        }
    }

    /// The rows of `ids` stay: no delivery takes them.
    fn stay<'a>(&mut self, ids: impl ExactSizeIterator<Item = &'a EventId>) {
        self.waiting -= ids.len();
        self.left(ids);
    }

    /// One body of each of `ids` holds its rows no more.
    fn left<'a>(&mut self, ids: impl Iterator<Item = &'a EventId>) {
        for id in ids {
            if let Some(n) = self.leaving.get_mut(id) {
                *n -= 1;
                if *n == 0 {
                    self.leaving.remove(id);
                    if let Some(left) = self.left.as_mut() {
                        left.insert(*id);
                    }
                }
            }
        }
    }

    /// The rows of `body` go with the next batch (`Stage::came_rows`).
    fn comes(&mut self, body: Body) {
        self.leaves(std::iter::once(&body.id));
        self.came.push_back(body);
    }
}

impl Hub {
    /// The hub, what it gives the runner, and the checks that it gives `history::Checker`.
    pub(super) fn new() -> (
        Hub,
        mpsc::UnboundedReceiver<Toward>,
        mpsc::UnboundedReceiver<SpotCheck>,
    ) {
        let (tx, toward) = mpsc::unbounded_channel();
        let (checks_tx, checks) = mpsc::unbounded_channel();
        let hub = Hub {
            tx,
            checks: checks_tx,
            state: Arc::default(),
            account: Account::default(),
        };
        (hub, toward, checks)
    }

    /// The hub whose sessions `account` counts, set before any of them starts.
    pub(super) fn with_account(self, account: Account) -> Hub {
        Hub { account, ..self }
    }

    pub(super) fn account(&self) -> &Account {
        &self.account
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The runner started `session` of `relay`: its reports go to the runner from now on. `neg`: a NEG session, which
    /// has its Tally, with the sums of the cut sessions right above it.
    pub(super) fn run(&self, session: SessionId, relay: RelayId, neg: Option<Sums>) {
        let mut s = self.state();
        s.sessions.insert(session);
        s.queued.insert(session);
        if let Some(above) = neg {
            s.tallies
                .start(session, relay, above, self.account.charge(Lists::Neg));
        }
    }

    /// The runner runs `session`: its reports go to the runner.
    fn runs(&self, session: SessionId) -> bool {
        self.state().sessions.contains(&session)
    }

    /// The actor of `session` begins it.
    fn begins(&self, session: SessionId) {
        self.state().queued.remove(&session);
    }

    /// No actor has begun `session`.
    pub(super) fn queued(&self, session: SessionId) -> bool {
        self.state().queued.contains(&session)
    }

    /// The ids that the NIP-77 session `session` may still want, by the memory of history
    /// (docs/spec/flow.md#history-memory) and by what its relay can serve (`narrow`).
    pub(super) fn for_wanted(&self, session: SessionId) -> u64 {
        let (own, served) = {
            let s = self.state();
            let own = s.tallies.bytes(session);
            let relay = s.tallies.relay(session);
            let room = relay.and_then(|r| s.rooms.get(&r));
            let left = |room: &u64| room.saturating_sub(own / WANTED_BYTES);
            (own, room.map_or(u64::MAX, left))
        };
        self.account.for_wanted(own).min(served)
    }

    /// `relay` could be asked no more after `came` bodies of a NIP-77 session, which covers nothing: its next one wants
    /// at most half as many, but `ROOM_LEAST` in any case (docs/spec/collect.md#nip77, "What the relay can serve").
    pub(super) fn narrow(&self, relay: RelayId, came: u64) {
        let room = (came / 2).max(ROOM_LEAST);
        self.state().rooms.insert(relay, room);
    }

    /// Each body of a NIP-77 session of `relay` that its room cut came: the next one may want twice as many, and with
    /// `most`, the part of the relay in `wanted`, this room binds no more.
    pub(super) fn widen(&self, relay: RelayId, most: u64) {
        let mut s = self.state();
        if let Some(room) = s.rooms.get_mut(&relay) {
            *room = room.saturating_mul(2);
            if *room >= most {
                s.rooms.remove(&relay);
            }
        }
    }

    /// `session` is the sweep session of a relay, with no row of its own: its fetch reports go to the runner.
    pub(super) fn sweep(&self, session: SessionId) {
        self.state().sessions.insert(session);
    }

    /// `session` asks one relay for the bodies of a refetch: ids that the store holds at a lower level
    /// (docs/spec/collect.md#refetch).
    pub(super) fn refetch(&self, session: SessionId) {
        self.sweep(session);
        self.state().refetches.insert(session);
    }

    pub(super) fn refetches(&self, session: SessionId) -> bool {
        self.state().refetches.contains(&session)
    }

    /// The sweep reads a page of `wanted` from now on, until it asks `leaving`; `false`: `most` bodies or more wait for
    /// PostgreSQL, and it reads none, so the ones that its pages find (`known`) do not grow the line without a bound.
    pub(super) fn page(&self, most: usize) -> bool {
        let mut s = self.state();
        let may = s.waiting < most;
        if may {
            s.left = Some(HashSet::new());
        }
        may
    }

    /// The ids of the page `ids` whose rows go: their bodies wait for a batch or for PostgreSQL, or no acknowledged
    /// epoch held their deletes when `page` was called, before the page was read (docs/spec/collect.md#sweep).
    pub(super) fn leaving(&self, ids: &[EventId]) -> HashSet<EventId> {
        let mut s = self.state();
        let left = s.left.take().unwrap_or_default();
        let goes = |id: &&EventId| s.leaving.contains_key(id) || left.contains(id);
        ids.iter().filter(goes).copied().collect()
    }

    /// The sweep found rows of `ids`, whose bodies the map holds: each relay that announced one gets its `neg`
    /// sighting, then its row goes, as with a body that comes (docs/spec/collect.md#sweep).
    pub(super) fn known(&self, ids: Vec<EventId>, at_ms: i64) {
        let mut s = self.state();
        for id in ids {
            s.comes(Body {
                id,
                server: None,
                at_ms,
                refetch: false,
            });
        }
    }

    /// The runner gives the final row of `session` to the stage itself.
    pub(super) fn end(&self, session: SessionId) {
        let mut s = self.state();
        s.sessions.remove(&session);
        s.queued.remove(&session);
        s.holes.remove(&session);
        s.tallies.take(session);
    }

    /// The Tally of the NEG session `session`, which leaves the hub: the runner ends the session with it. Its rows are
    /// void no more: the runner deleted them, or it ends the session `interrupted`, whose rows stay claims of the
    /// relay.
    pub(super) fn tally(&self, session: SessionId) -> Option<Tally> {
        let mut s = self.state();
        s.void.remove(&session);
        s.tallies.take(session)
    }

    /// The NEG session `session` of `relay` failed its checks, or a body request to its relay ends it `violation`: its
    /// `wanted` rows are void, but for those that another session of the relay wanted too, which are that session's
    /// claim. The runner deletes the void rows before the final row of the session (`void_rows`); until then a body of
    /// one of them gives the relay no `neg` sighting, only the delete of that row (docs/spec/collect.md#spot-checks,
    /// "What a failed check does"; #sessions, the status `violation`).
    pub(super) fn void(&self, relay: RelayId, session: SessionId) {
        let mut s = self.state();
        let mut ids = s.tallies.own(session);
        if !ids.is_empty() {
            ids.sort_unstable();
            s.void.insert(session, (relay, ids.into()));
        }
    }

    /// The void rows of `session`: the runner deletes exactly these, so the stage and the runner read one list.
    pub(super) fn void_rows(&self, session: SessionId) -> Option<Arc<[EventId]>> {
        let s = self.state();
        s.void.get(&session).map(|(_, ids)| Arc::clone(ids))
    }

    /// The void rows among `ids`, each with its relay.
    fn voided(&self, ids: &[EventId]) -> HashSet<(RelayId, EventId)> {
        let s = self.state();
        s.void
            .values()
            .flat_map(|(relay, void)| {
                ids.iter()
                    .filter(|id| void.binary_search(id).is_ok())
                    .map(|id| (*relay, *id))
            })
            .collect()
    }

    /// The NEG session `session` finished a piece, where the set of its relay holds `remote` ids that no other piece
    /// counted, and wants `ids`, its need ids without a body, before their rows exist.
    pub(super) fn wants(&self, session: SessionId, remote: u64, ids: &[EventId]) {
        let mut s = self.state();
        s.tallies.remote(session, remote);
        s.tallies.wanted(session, ids);
    }

    /// The ids that `session` waits on: wanted, with no third failure and no sighting so far. When the runner reads the
    /// end that the actor reported, their rows are on disk (`Stage::in_line`).
    pub(super) fn open_ids(&self, session: SessionId) -> Vec<EventId> {
        self.state().tallies.open(session)
    }

    /// The Tally of `session` holds `id` open.
    pub(super) fn open_in(&self, session: SessionId, id: &EventId) -> bool {
        self.state().tallies.open_in(session, id)
    }

    /// Each open NEG session that holds one of `ids` open, with its relay and that id.
    pub(super) fn holding(&self, ids: &[EventId]) -> Vec<(SessionId, RelayId, EventId)> {
        self.state().tallies.holding(ids)
    }

    /// The last attempt of each id failed for its NEG session.
    pub(super) fn failed(&self, ids: &[(SessionId, EventId)]) {
        if !ids.is_empty() {
            self.state().tallies.failed(ids);
        }
    }

    /// The runner has ended: the reports go the usual way. A NEG session that it started and its actor still runs
    /// covers nothing then: its wanted ids are not fetched, so its final row ends `interrupted`
    /// (docs/spec/collect.md#nip77).
    pub(super) fn close(&self) {
        let mut s = self.state();
        s.closed = true;
        s.tallies = Tallies::default();
        s.void.clear();
    }

    /// Gives `t` to the runner when it runs `session`: else nobody waits for it. The end of a body request goes
    /// also when its session has ended: the runner sent the request to a holder that it holds busy until that end, as
    /// `Runner::stop_relay` ends a session of the stopped relay while its request is open at another relay.
    fn give(&self, session: SessionId, t: Toward) {
        let s = self.state();
        if !s.closed && (s.sessions.contains(&session) || matches!(t, Toward::Fetched { .. })) {
            // A runner that has ended reads nothing.
            let _ = self.tx.send(t);
        }
    }

    /// Gives `check` to `history::Checker`; gives it back when the checker has ended or the runner does not run its
    /// session.
    fn spot_check(&self, check: SpotCheck) -> Option<SpotCheck> {
        let s = self.state();
        if s.closed || !s.sessions.contains(&check.session) {
            return Some(check);
        }
        self.checks.send(check).err().map(|unsent| unsent.0)
    }

    /// The ids of a check of `session` by their claims, before the actor gets them: the stage counts what came of them.
    pub(super) fn sampled(&self, session: SessionId, sampled: Sampled) {
        let mut s = self.state();
        if s.sessions.contains(&session) {
            s.sampled.insert(session, sampled);
        }
    }

    fn take_sampled(&self, session: SessionId) -> Option<Sampled> {
        self.state().sampled.remove(&session)
    }

    /// The months in which the absence that `session` claims is false: its relay served an id of them by id.
    fn holes(&self, session: SessionId, months: BTreeSet<Partition>) {
        let mut s = self.state();
        if s.sessions.contains(&session) && !months.is_empty() {
            s.holes.entry(session).or_default().extend(months);
        }
    }

    pub(super) fn take_holes(&self, session: SessionId) -> BTreeSet<Partition> {
        self.state().holes.remove(&session).unwrap_or_default()
    }

    /// The ids of a stretch of `session` with the top `top` were not read for its spot check: a stretch of a walk, or
    /// the window of a NIP-77 session. Said before the check is answered, so before the end of the session, whoever
    /// writes it.
    pub(super) fn unproved(&self, session: SessionId, top: u64) {
        let mut s = self.state();
        if s.sessions.contains(&session) {
            let t = s.unproved.entry(session).or_default();
            *t = top.max(*t);
        }
    }

    /// A stretch of the walk of `session` has `count` missing known ids. Said before the check is answered, as
    /// `unproved`, so also when no request of the check goes out.
    pub(super) fn missing_known(&self, session: SessionId, count: u64) {
        let mut s = self.state();
        if s.sessions.contains(&session) && count > 0 {
            *s.missing_known.entry(session).or_default() += count;
        }
    }

    /// The missing known ids of all stretches of the walk `session`, for its final row, which takes them.
    pub(super) fn take_missing(&self, session: SessionId) -> u64 {
        self.state().missing_known.remove(&session).unwrap_or(0)
    }

    /// Adds to what `session` proves of the ids that its relay gave before. Said before its final row.
    pub(super) fn proves(&self, session: SessionId, add: impl FnOnce(&mut Proved)) {
        let mut s = self.state();
        if s.sessions.contains(&session) {
            add(s.proved.entry(session).or_default());
        }
    }

    /// The have ids that `session` could check, some at least, were asked by id (`Proved::checked`).
    pub(super) fn checked(&self, session: SessionId) -> bool {
        self.state().proved.get(&session).is_some_and(|p| p.checked)
    }

    /// Resolves once every copy that came from `relay` before `at_ms` is in the record, and with an error when the
    /// stage ends before.
    pub(super) fn in_the_record(&self, relay: RelayId, at_ms: i64) -> oneshot::Receiver<()> {
        let (told, wait) = oneshot::channel();
        self.state().settling.push(Settling {
            lane: Lane::Live,
            relay,
            at_ms,
            told,
        });
        wait
    }

    /// The first sighting up to which the targets of the deletion requests of `relay` were asked, and the newest arrival
    /// of such a request in this process.
    pub(super) fn targets_since(&self, relay: RelayId) -> (Option<i64>, Option<i64>) {
        let s = self.state();
        (
            s.targeted.get(&relay).copied(),
            s.requested.get(&relay).copied(),
        )
    }

    /// The targets of the deletion requests of `relay` up to `to_ms` were asked, or there are none.
    pub(super) fn targeted(&self, relay: RelayId, to_ms: i64) {
        let mut s = self.state();
        let to = s.targeted.entry(relay).or_insert(to_ms);
        *to = to_ms.max(*to);
    }

    /// The targets that `session` asks after its checks, said before its actor gets them.
    pub(super) fn targets(&self, session: SessionId, targets: Targets) {
        let mut s = self.state();
        if s.sessions.contains(&session) {
            s.targets.insert(session, targets);
        }
    }

    fn take_targets(&self, session: SessionId) -> Option<Targets> {
        self.state().targets.remove(&session)
    }

    fn take_proved(&self, session: SessionId) -> Option<Proved> {
        self.state().proved.remove(&session)
    }

    /// The reconciliation of the audit `session`, once.
    pub(super) fn take_audited(&self, session: SessionId) -> Option<Audited> {
        self.state().audited.remove(&session)
    }

    /// Takes out of the end `e` of a session what `unproved` said of it: the session covers only what lies above that
    /// top, so a NIP-77 session nothing, and is not `ok`.
    pub(super) fn cut_unproved(&self, e: &mut SessionEnd) {
        if let Some(top) = self.state().unproved.remove(&e.session)
            && e.window.t_from < top
        {
            e.window.t_from = top.min(e.window.t_to);
            if e.status == Status::Ok {
                e.status = Status::Interrupted;
            }
        }
    }

    /// The end that the actor reported: `None` when it went to the runner, else the end to write. It is sent under the
    /// lock, so every end of a runner that is not closed is in its channel when `close` returns (`Runner::run`). With
    /// it the session that asks the window again after an `AUTH` is one of the runner, before its actor opens it.
    fn ended(&self, mut e: SessionEnd) -> Option<SessionEnd> {
        let mut s = self.state();
        if !s.sessions.contains(&e.session) {
            return Some(e);
        }
        if !s.closed {
            if let Some(Retry::Auth(next)) = e.retry {
                s.sessions.insert(next);
                s.queued.insert(next);
            }
            match self.tx.send(Toward::End(e)) {
                Ok(()) => return None,
                Err(back) => {
                    let Toward::End(back) = back.0 else {
                        return None;
                    };
                    e = back;
                }
            }
        }
        s.sessions.remove(&e.session);
        drop(s);
        self.cut_unproved(&mut e);
        Some(interrupted(e))
    }
}

/// The change of the live `pos` that the final row of a session carries: the gap start that its end leaves, NULL when
/// it leaves none; a session that is no live session and no recovery changes nothing (docs/spec/collect.md#live).
fn live_pos(gap_from_ms: Option<Option<i64>>) -> Change {
    match gap_from_ms {
        None => Change::Keep,
        Some(Some(t)) => Change::Set(t),
        Some(None) => Change::Clear,
    }
}

/// A runner's session that the runner no longer ends: a NEG session covers nothing. One that failed a check ends
/// `interrupted` too: the runner deletes none of its `wanted` rows, and a final row with the status of the failed
/// check goes only after that delete (`Hub::void`).
fn interrupted(mut e: SessionEnd) -> SessionEnd {
    let unended = matches!(
        e.status,
        Status::Ok | Status::Inconsistent | Status::Violation
    );
    if e.method == Method::Neg && unended {
        e.status = Status::Interrupted;
        e.window = bigbrotr_core::Window {
            t_from: e.window.t_to,
            t_to: e.window.t_to,
        };
    }
    e
}

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The smallest room of a NIP-77 session (`Hub::narrow`, start value): fewer bodies than a relay that closes early gives
/// on one connection, as its connections come back one at a time.
const ROOM_LEAST: u64 = 50;
/// A piece of one second is not cut: it is taken past the room of its session with up to this many ids without a body
/// (docs/spec/collect.md#nip77, "Pieces"; start value: the densest second of the test corpus holds 2,180 events).
const SECOND_MOST: u64 = 2_500;

/// The bounds on what the need ids of the NIP-77 sessions add to `wanted` (docs/spec/collect.md#wanted-room).
#[derive(Clone)]
pub(super) struct Bounds {
    /// The most rows of all relays, and of one beside none (`share::cap`), which is also the most need ids of all
    /// sessions that wait for PostgreSQL in the stage.
    pub(super) rows: WantedRows,
    /// The governor's `neg`: at `hold` a session adds no row.
    pub(super) neg: watch::Receiver<Neg>,
}

#[cfg(test)]
impl Default for Bounds {
    fn default() -> Bounds {
        Bounds {
            rows: WantedRows::of(u64::MAX),
            neg: watch::channel(Neg::MayStart).1,
        }
    }
}

/// What the stage needs beside its channels.
pub(super) struct Admission {
    pub(super) read: Read,
    pub(super) listed: Listed,
    pub(super) want: Want,
    pub(super) announcers: Announcers,
    pub(super) bounds: Bounds,
    pub(super) metrics: AdmitMetrics,
    /// The copies that wait for a known read, that in flight included: `fallback::BATCH` in the role.
    pub(super) queue_max: usize,
    pub(super) map: SharedMap,
    /// The seen-on-no-other share of each relay: the live state `no_other_closed` closes the relays above its value.
    pub(super) shares: Shares,
    /// The history runner, when one runs.
    pub(super) hub: Option<Hub>,
    /// Where each `Report::Refused` goes: the relay status rows write the pause of its host (`rows::Rows::refused`).
    pub(super) refused: Option<mpsc::UnboundedSender<RelayId>>,
    /// The board of the relay status rows: the reject counts of each session end go there (`Board::rejected`).
    pub(super) board: Board,
    /// The tally of the stage summary: each copy sent to the chain, and the copies that wait here.
    pub(super) tally: stages::Tally,
    /// The `checks` rows of collect's own connections (`Report::Dial`, `Report::Answered`); `None`: none are written.
    pub(super) evidence: Option<Evidence>,
    /// `[collect] provenance` is `all`: with `off` no `neg` sighting and no sample leaves the stage (`Stage::send`).
    pub(super) provenance: bool,
    /// The clock of the stage: the time at which it sends each copy (the tally, the seen-on-no-other shares), of its
    /// ticks (W). The wall clock in the role.
    pub(super) clock: Arc<dyn Clock>,
    /// The cold bytes of the writer of each lane (`Writer::cold`): the `pinned` time of each relay tells which cold
    /// rows an acknowledged epoch has written (`Stage::confirm`).
    pub(super) cold: Lanes<watch::Receiver<ColdBytes>>,
}

/// `step` until it succeeds: after each error a warning with `failed` and the wait, which doubles from
/// `READ_RETRY_FIRST` up to `READ_RETRY_MAX`. The stage waits on an engine that is away, as the epochs do.
pub(super) async fn retry<T, F: Future<Output = Result<T, bigbrotr_store::Error>>>(
    ids: usize,
    failed: &'static str,
    mut step: impl FnMut() -> F,
) -> T {
    let mut wait = READ_RETRY_FIRST;
    loop {
        match step().await {
            Ok(done) => return done,
            Err(e) => {
                tracing::warn!(error = %e, ids, wait_ms = wait.as_millis(), "{failed}");
                tokio::time::sleep(wait).await;
                wait = (wait * 2).min(READ_RETRY_MAX);
            }
        }
    }
}

/// The two known reads of the role, as the user of the store, each sent again until ClickHouse answers. They take the
/// store whole: each asks PostgreSQL for a running import, and its one connection answers in the order asked, so a long
/// read of the history runner or a `wanted` row that waits would hold every copy of history, and its bytes with it.
pub(super) fn reads_of(store: Store, provenance: Provenance) -> (Read, Listed) {
    let store = Arc::new(store);
    let of_listed = Arc::clone(&store);
    let failed = "known read failed; read again after the wait";
    let read: Read = Arc::new(move |keys: Vec<Key>, refetched: Vec<Key>| {
        let store = Arc::clone(&store);
        Box::pin(async move {
            let known = || known::stored(&store, provenance, &keys);
            let known = retry(keys.len(), failed, known).await;
            let levels = || fallback::resolve_levels(&store, &refetched);
            (known, retry(refetched.len(), failed, levels).await)
        })
    });
    let listed: Listed = Arc::new(move |ids: Vec<EventId>| {
        let store = Arc::clone(&of_listed);
        Box::pin(async move {
            let known = || known::known_ids(&store, provenance, &ids);
            retry(ids.len(), failed, known).await
        })
    });
    (read, listed)
}

/// The reads of a stage whose test starts it, as the role starts its own.
#[cfg(test)]
pub(super) fn reads_at_start(store: Store) -> (Read, Listed) {
    reads_of(store, Provenance::All)
}

/// The `wanted` write and read of the role, each sent again until PostgreSQL answers. They take the store whole: its
/// one PostgreSQL connection answers in the order asked, so a long read of the history runner on it would hold them.
pub(super) fn wanted_of(store: Store) -> (Want, Announcers) {
    let store = Arc::new(store);
    let of_want = Arc::clone(&store);
    let want: Want = Arc::new(move |relay: RelayId, ids: Vec<EventId>| {
        let store = Arc::clone(&of_want);
        Box::pin(async move {
            let at = SystemTime::now();
            let failed = "wanted rows not written; written again after the wait";
            retry(ids.len(), failed, || store.want(relay, at, &ids)).await
        })
    });
    let announcers: Announcers = Arc::new(move |ids: Vec<EventId>, refetched: Vec<EventId>| {
        let store = Arc::clone(&store);
        Box::pin(async move {
            let failed = "announcers of bodies not read; read again after the wait";
            let announced = retry(ids.len(), failed, || store.announcers(&ids)).await;
            let rows = || store.refetched(&refetched);
            (announced, retry(refetched.len(), failed, rows).await)
        })
    });
    (want, announcers)
}

/// The chain has ended: only a panic ends it before the rows do.
struct Closed;

/// Where the reports of the actors come in (`bigbrotr_net::actor::Sinks`).
pub(super) struct Inbox {
    pub(super) live: mpsc::Receiver<Report>,
    pub(super) history: mpsc::Receiver<Report>,
    /// The place of the stage on the channel of live, for its marks (`Report::Mark`). It keeps that channel open until
    /// the stop.
    pub(super) own: mpsc::Sender<Report>,
}

impl Inbox {
    /// The inbox and the sinks of the actors, of `reports` places each.
    pub(super) fn new(reports: usize) -> (Sinks, Inbox) {
        let (live, live_rx) = mpsc::channel(reports);
        let (history, history_rx) = mpsc::channel(reports);
        let inbox = Inbox {
            live: live_rx,
            history: history_rx,
            own: live.clone(),
        };
        (Sinks { live, history }, inbox)
    }

    /// All reports on the one channel of `reports`, whose sender is `own`: a test then chooses the order of all of them.
    #[cfg(test)]
    pub(super) fn one(reports: mpsc::Receiver<Report>, own: mpsc::Sender<Report>) -> Inbox {
        Inbox {
            live: reports,
            history: mpsc::channel(1).1,
            own,
        }
    }
}

/// The sinks of an actor whose reports all go to `sink` (`Inbox::one`).
#[cfg(test)]
pub(super) fn one_sink(sink: mpsc::Sender<Report>) -> Sinks {
    Sinks {
        live: sink.clone(),
        history: sink,
    }
}

/// Runs until every actor has ended and `stopping` has fired. Then the stage drains both channels, the queue of the
/// known read and the line of PostgreSQL, sets W to the end of the last session, and closes the rows of the chain,
/// which commits the last epoch.
///
/// Live comes first: a history report is read only when no live report waits. W speaks of live alone: every
/// `WATERMARK_EVERY` the stage puts a mark on the channel of live, behind the reports that are on it or wait for a
/// place, and W moves when the mark comes back. So neither a history that never pauses nor a live channel that is never
/// empty holds it. The rows go to the chain of their lane (docs/spec/flow.md#lanes), and a report is read only when the
/// lane of its channel has room: a slow chain of history holds nothing of live, and one of live stops only the sockets
/// of live.
pub(super) async fn stage(
    inbox: Inbox,
    rows: ToChains,
    mut acks: Lanes<watch::Receiver<Option<Ack>>>,
    admission: Admission,
    mut stopping: oneshot::Receiver<()>,
) {
    let Inbox {
        mut live,
        mut history,
        own,
    } = inbox;
    let mut s = Stage::new(rows.clone(), admission);
    let mut own = Some(own);
    let (mut live_open, mut history_open) = (true, true);
    let mut read: Option<InFlight> = None;
    let mut statement: Option<Statement> = None;
    let mut tick = tokio::time::interval(WATERMARK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // The mark that waits for its place on the channel, and whether one is on its way.
    let mut mark: Option<Marking> = None;
    let mut marked = false;
    loop {
        let open = live_open || history_open;
        if read.is_none() {
            match s.next_read(!open).await {
                Ok(next) => read = next,
                Err(Closed) => return,
            }
        }
        if statement.is_none() {
            match s.next_statement().await {
                Ok(next) => statement = next,
                Err(Closed) => return,
            }
        }
        if !open && read.is_none() && statement.is_none() {
            break;
        }
        let done = tokio::select! {
            // The answer of the known read first: it frees the queue, and live copies never wait for it.
            biased;
            found = async { match read.as_mut() { Some(r) => r.await, None => std::future::pending().await } },
                if read.is_some() => {
                read = None;
                s.answered(found).await
            }
            // Before the reports, which can always wait: they would hold an answer for good.
            answer = async { match statement.as_mut() { Some(s) => s.await, None => std::future::pending().await } },
                if statement.is_some() => {
                statement = None;
                s.executed(answer).await
            }
            // The rest after a read is over: the loop starts the next one.
            () = tokio::time::sleep_until(s.read_at), if read.is_none() && s.rests() => Ok(()),
            // What comes at a pace of its own goes before the reports too: they can come without a pause.
            (lane, ack) = changed(&mut acks) => {
                if let Some(a) = ack {
                    acknowledged(&s.tally, &s.metrics, s.clock.now_ms(), lane, &a);
                    s.confirm(lane, a.w_ms);
                }
                Ok(())
            }
            _ = &mut stopping, if own.is_some() => {
                (own, mark) = (None, None);
                Ok(())
            }
            _ = tick.tick(), if own.is_some() && !marked => {
                mark = own.clone().map(|own| s.mark(own));
                marked = true;
                Ok(())
            }
            () = async { match mark.as_mut() { Some(m) => m.await, None => std::future::pending().await } },
                if mark.is_some() => {
                mark = None;
                Ok(())
            }
            report = async { rows.room(Lane::Live).await; live.recv().await }, if live_open => match report {
                Some(Report::Mark { at_ms }) => {
                    marked = false;
                    s.tick(at_ms).await
                }
                Some(r) => s.take(r).await,
                None => {
                    live_open = false;
                    Ok(())
                }
            },
            report = async { rows.room(Lane::Bulk).await; history.recv().await }, if history_open => match report {
                Some(r) => s.take(r).await,
                None => {
                    history_open = false;
                    Ok(())
                }
            },
        };
        if done.is_err() {
            return;
        }
    }
    // Every actor has ended, and with it every session: each row it read is above, so W is the end of the last
    // session, and every session closes at W or before (docs/spec/collect.md#live, "Clean stop of collect"). The
    // bodies that came last delete their rows before it.
    // The `live` row of each bucket in progress: every actor reported its own at its end.
    let last = s.last_end_ms;
    let rest = s.evidence.as_mut().map(Evidence::rest);
    s.came_rows();
    if s.line_out().await.is_ok() && s.checks(rest).await.is_ok() && s.advance(last).await.is_ok() {
        // The rows of the last final rows.
        let _ = s.line_out().await;
    }
    if let Some(sessions) = s.tally.sessions(s.clock.now_ms(), true) {
        sessions.log();
    }
}

/// An acknowledgement of `lane` at `at_ms` on the tally, and on the metric the verdicts of the copies that it brings.
pub(super) fn acknowledged(
    tally: &stages::Tally,
    metrics: &AdmitMetrics,
    at_ms: i64,
    lane: Lane,
    ack: &Ack,
) {
    let (known, new) = tally.ack(at_ms, lane, ack);
    metrics.count("known", known);
    metrics.count("new", new);
}

/// A step of the line of the stage on PostgreSQL (`Stage::line`). The steps go in order, one statement at a time, so a
/// `wanted` row is on disk before a later step reads the announcers of its id, and nothing else in the stage waits.
enum Step {
    /// Need ids of a piece of `session` become `wanted` rows of `relay`.
    Want {
        session: SessionId,
        relay: RelayId,
        ids: Vec<EventId>,
    },
    /// The known read tells the ids of a need list, then the stage takes the piece (`Stage::need`).
    Need(NeedList),
    /// The announcers of bodies are read, then the rows go.
    Rows(Delivery),
    /// A report that the stage takes only after the steps before it (`Stage::in_line`).
    Then(Box<Report>),
}

/// A `Report::Need` in the line.
struct NeedList {
    session: SessionId,
    window: bigbrotr_core::Window,
    remote_ids: u64,
    local: u64,
    shared: Option<u64>,
    ids: Vec<EventId>,
    /// The room of the ids in the share of the lists, until the stage has taken them.
    _room: ListPermit,
    reply: oneshot::Sender<Took>,
}

/// The rows that go with bodies (`Stage::bodies`).
#[derive(Default)]
struct Delivery {
    /// Each body with its name in the map, taken before PostgreSQL is read: the map can drop the id before the answer.
    known: Vec<(Body, KnownId)>,
    /// Ids that the map holds as skipped: only their `wanted` rows go.
    skipped: Vec<EventId>,
    /// The bodies that a refetch asked (`Body::refetch`).
    refetched: Vec<EventId>,
    /// The bodies that a session of this relay has: only its `wanted` rows go.
    arrived: Option<(RelayId, Vec<EventId>)>,
    /// The void rows among its ids, read just before the announcers (`Stage::bodies`).
    void: HashSet<(RelayId, EventId)>,
}

impl Delivery {
    /// The ids whose announcers it reads.
    fn announced(&self) -> impl Iterator<Item = &EventId> {
        self.known.iter().map(|(b, _)| &b.id).chain(&self.skipped)
    }

    /// The ids whose rows it reads.
    fn asks(&self) -> impl Iterator<Item = &EventId> {
        self.announced().chain(&self.refetched)
    }

    /// Every id of which it deletes a row: each holds one place in `HubState::leaving`.
    fn leaving(&self) -> impl Iterator<Item = &EventId> {
        self.asks()
            .chain(self.arrived.iter().flat_map(|(_, ids)| ids))
    }
}

/// The answer of a statement, with its step.
enum Answer {
    /// The rows of `n` need ids of `session` are on disk; `added` of them are new.
    Written {
        session: SessionId,
        n: u64,
        added: u64,
    },
    Announcers(Delivery, Rows),
    /// The ids of the list that the known read found.
    Listed(NeedList, Vec<KnownId>),
}

type Statement = Pin<Box<dyn Future<Output = Answer> + Send>>;

/// A copy that waits for a known read, with the permit of its bytes.
struct Pending {
    copy: Admitted,
    permit: Permit,
    /// A body fetch asked it, so its rows go: its id is in `HubState::leaving` while it waits. The end of its request
    /// can reach the runner before the answer, and the sweep would ask the id again.
    fetched: bool,
    /// A refetch asked it: the key read says whether it makes the stored row richer (`Stage::raise`).
    refetch: bool,
}

/// The body of `p`, whose rows go.
fn body_of(p: &Pending) -> Body {
    Body {
        id: p.copy.event().id,
        server: Some(p.copy.relay()),
        at_ms: p.copy.recv_ms(),
        refetch: p.refetch,
    }
}

/// How the stage reached the verdict of a copy that it writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    /// The map, with no read of its own: a known id, also one that entered while this copy waited.
    Map,
    /// The known read of its batch found its body.
    Read,
    /// The known read of its batch found no body: it is new, or an earlier copy of the batch entered it.
    Absent,
    /// A copy of live, or of a recovery, of an id that the map lacks: no read, and the chain reads its key.
    Unchecked,
}

impl By {
    fn decided(self, seen: Seen) -> Decided {
        match (seen, self) {
            (Seen::Known { .. }, By::Read) => Decided::Read,
            (Seen::Known { .. }, _) => Decided::Map,
            (_, By::Unchecked) => Decided::Unsure,
            _ => Decided::New,
        }
    }
}

/// What the stage keeps of a session from its open row to its final row.
struct Open {
    relay: RelayId,
    /// The stream of its rows. History: the session is of the runner, a walk, a NIP-77 session (its body fetch sends
    /// `req` copies of it) or a sweep. Known when the stage meets it first: the runner can end it before its last
    /// copies come, or their answers (`Hub::end`).
    stream: Stream,
    /// Its row is open. Else a body made this entry: of the sweep, which has no row, or of a NIP-77 session whose final
    /// row went before it came (docs/spec/flow.md#history-memory, "The hold"), as one whose relay has no connection left.
    opened: bool,
    access: Access,
    asked: Asked,
    /// The row at open of a history session that asked its relay nothing yet (`Report::Asked`).
    row: Option<SessionRow>,
    started_ms: i64,
    /// Copies of the session that wait for the known read: its final row waits for them.
    pending: u32,
    /// Copies that the actor admitted and the filter did not ask for.
    out_of_filter: u32,
    /// The rejects of the body fetches of a NIP-77 session (`Report::Fetched`), which the stage counted when each
    /// fetch ended: its final row carries them (docs/spec/collect.md#verification, "Where counters go").
    fetched: BTreeMap<String, u32>,
    /// The claims of a NIP-77 session: its held `neg` sightings and its have sample. `None` for any other session.
    claims: Option<Claims>,
    /// A walk of the runner: the `created_at` and the hash (`Stage::seeds`) of the id of each copy it returned since
    /// its last spot check, at most the pages between two checks (`net::walk::CHECK_EVERY`). `None` for any other
    /// session.
    walked: Option<Vec<(u64, u64)>>,
    /// What `claims`, `walked` and `samples` take in RAM, but for the part of `walked` that the runner charged at the
    /// start (`memory::WALK`).
    charge: Charge,
    /// The need ids of a NIP-77 session in the line.
    lined: u64,
    /// The rows of its spot checks, which go out with its final row (docs/spec/data.md#samples).
    samples: Vec<SampleRow>,
    /// What it proves of the ids that its relay gave before, which goes out with its final row too.
    proved: Option<Proved>,
}

impl Open {
    fn new(relay: RelayId, runner: bool) -> Open {
        let stream = if runner {
            Stream::History
        } else {
            Stream::Live
        };
        Open {
            relay,
            stream,
            opened: false,
            access: Access::Anon,
            asked: Asked::default(),
            row: None,
            started_ms: 0,
            pending: 0,
            out_of_filter: 0,
            fetched: BTreeMap::new(),
            claims: None,
            walked: None,
            charge: Charge::default(),
            lined: 0,
            samples: Vec::new(),
            proved: None,
        }
    }

    /// Its charge follows its lists.
    fn weigh(&mut self) {
        let walked = self.walked.as_ref().map_or(0, Vec::capacity);
        let claims = self.claims.as_ref().map_or(0, Claims::len);
        let bytes = |n: usize, each: u64| u64::try_from(n).unwrap_or(u64::MAX).saturating_mul(each);
        self.charge.set(
            bytes(walked, memory::WALKED)
                .saturating_sub(memory::WALK)
                .saturating_add(bytes(claims, memory::ANNOUNCED))
                .saturating_add(bytes(self.samples.capacity(), memory::SAMPLE)),
        );
    }

    /// What this session claims of `window` at a spot check.
    fn stretch(&self, window: bigbrotr_core::Window, saturated: Vec<u64>, named: Named) -> Stretch {
        Stretch {
            window,
            started: u64::try_from(self.started_ms / 1_000).unwrap_or(0),
            saturated,
            kinds: self.asked.kinds.clone(),
            named,
        }
    }
}

struct Stage {
    chains: ToChains,
    w_ms: i64,
    /// Final rows that wait, in report order, each with the change of its relay's live `pos` that rides with it: they
    /// end after W, a copy of their session waits for the known read, or an earlier row that changes the same
    /// `pos` waits.
    held: Vec<(SessionRow, Change)>,
    /// The room of the `gone` rows that the chain holds, each with the last W before them: an epoch that carries a higher
    /// one has them or came after them.
    written: Vec<(i64, Charge)>,
    last_end_ms: i64,
    map: SharedMap,
    /// The tags of the new ids that no acknowledgement has confirmed yet (`Stage::confirm`), each with the receive
    /// time of its last copy of each relay in each lane. The tag of an id is the last W that the stage sent before its
    /// copy: an epoch that carries a higher W was sealed after the chain took the copy.
    tags: BTreeMap<u64, Lanes<HashMap<RelayId, i64>>>,
    /// `Admission::cold`.
    cold: Lanes<watch::Receiver<ColdBytes>>,
    read: Read,
    listed: Listed,
    want: Want,
    announcers: Announcers,
    bounds: Bounds,
    /// What waits for PostgreSQL. At most `WantedRows::per_relay` need ids; a body for each `wanted` id that a session
    /// or the sweep waits on; the ends of sessions and of body requests, one for each.
    line: VecDeque<Step>,
    /// The need ids in the line, with those of the statement in flight.
    lined: u64,
    metrics: AdmitMetrics,
    queue_max: usize,
    /// Copies for the next known read.
    queue: Vec<Pending>,
    /// Copies of the read in flight.
    asked: Vec<Pending>,
    /// When the read in flight, or the last one, began, and when the next one may begin (`next_read`).
    read_began: Instant,
    read_at: Instant,
    /// The tags of the known read in flight, and of that of a need list (`confirm`).
    reading: Option<u64>,
    listing: Option<u64>,
    /// History copies that found the queue full (docs/spec/collect.md#dedupe-map: history waits).
    waiting: VecDeque<Pending>,
    /// The bytes of the copies in `queue`, `asked` and `waiting`.
    held_bytes: u64,
    sessions: HashMap<SessionId, Open>,
    shares: Shares,
    hub: Option<Hub>,
    refused: Option<mpsc::UnboundedSender<RelayId>>,
    board: Board,
    /// The key of the process that makes the seed of the samples of each session, one that a relay cannot guess.
    seeds: RandomState,
    tally: stages::Tally,
    evidence: Option<Evidence>,
    provenance: bool,
    clock: Arc<dyn Clock>,
}

impl Stage {
    fn new(chains: ToChains, admission: Admission) -> Stage {
        Stage {
            chains,
            w_ms: 0,
            held: Vec::new(),
            written: Vec::new(),
            last_end_ms: 0,
            map: admission.map,
            tags: BTreeMap::new(),
            cold: admission.cold,
            read: admission.read,
            listed: admission.listed,
            want: admission.want,
            announcers: admission.announcers,
            bounds: admission.bounds,
            line: VecDeque::new(),
            lined: 0,
            metrics: admission.metrics,
            queue_max: admission.queue_max,
            queue: Vec::new(),
            asked: Vec::new(),
            read_began: Instant::now(),
            read_at: Instant::now(),
            reading: None,
            listing: None,
            waiting: VecDeque::new(),
            held_bytes: 0,
            sessions: HashMap::new(),
            shares: admission.shares,
            hub: admission.hub,
            refused: admission.refused,
            board: admission.board,
            seeds: RandomState::new(),
            tally: admission.tally,
            evidence: admission.evidence,
            provenance: admission.provenance,
            clock: admission.clock,
        }
    }

    /// The mark of now, once `own` has a place for it: the channel gives its places in the order in which they were
    /// asked for, so every report that an actor sends before this comes back before it.
    fn mark(&self, own: mpsc::Sender<Report>) -> Marking {
        let at_ms = self.clock.now_ms();
        // The stage holds the receiver, so the send has no error while it runs.
        Box::pin(async move { drop(own.send(Report::Mark { at_ms }).await) })
    }

    /// A report as it comes from its channel: now, or later in the line (`in_line`).
    async fn take(&mut self, r: Report) -> Result<(), Closed> {
        match self.in_line(r) {
            Some(r) => self.report(r).await,
            None => Ok(()),
        }
    }

    async fn report(&mut self, r: Report) -> Result<(), Closed> {
        match r {
            // Its own, which the loop takes from the channel (`stage`).
            Report::Mark { .. } => Ok(()),
            Report::Copy { copy, permit } => self.copy(copy, permit).await,
            Report::Skipped(k) => self.skipped(k).await,
            Report::Need {
                session,
                window,
                remote_ids,
                local,
                shared,
                ids,
                room,
                reply,
            } => {
                self.line.push_back(Step::Need(NeedList {
                    session,
                    window,
                    remote_ids,
                    local,
                    shared,
                    ids,
                    _room: room,
                    reply,
                }));
                Ok(())
            }
            // The answer to its `Need` counted it.
            Report::Piece { .. } => Ok(()),
            Report::Fetched {
                session,
                relay,
                missed,
                unsent,
                refused,
                budget,
                rejected,
                violation,
            } => {
                // The verdicts of the fetch, once each: the metric, the day of the relay that served them, and the
                // final row of the NIP-77 session that asked (docs/spec/collect.md#verification).
                self.count_rejects(&rejected);
                self.board.rejected(relay, self.clock.now_ms(), &rejected);
                if let Some(open) = self.sessions.get_mut(&session) {
                    if open.opened {
                        add_counts(&mut open.fetched, &rejected);
                    } else {
                        // No final row ends the entry that its copies made (`copy`).
                        self.sessions.remove(&session);
                    }
                }
                let t = Toward::Fetched {
                    session,
                    relay,
                    missed,
                    unsent,
                    refused,
                    budget,
                    violation,
                };
                self.give(session, t);
                Ok(())
            }
            Report::Checkpoint {
                session,
                stretch,
                saturated,
            } => {
                if let Some(check) = self.spot_check(session, stretch, saturated)
                    && let Some(hub) = &self.hub
                {
                    hub.spot_check(check);
                }
                Ok(())
            }
            // The have list is sampled here; the gone rows of an audit come from it too.
            Report::Have { session, ids, .. } => {
                let claims = self
                    .sessions
                    .get_mut(&session)
                    .and_then(|o| o.claims.as_mut());
                if let Some(claims) = claims {
                    ids.into_iter()
                        .for_each(|(id, created_at)| claims.have(created_at, id));
                }
                Ok(())
            }
            Report::Samples {
                session,
                window,
                cut,
                reply,
            } => {
                // An actor opens each session before it reports on it; a dropped reply gives the actor no ids.
                let hub = self.hub.clone();
                if let Some(open) = self.sessions.get_mut(&session)
                    && let Some(claims) = open.claims.as_mut()
                {
                    claims.cut = cut;
                    let (sampled, have, named) = claims.samples();
                    let check = SpotCheck {
                        session,
                        relay: open.relay,
                        access: open.access,
                        stretch: open.stretch(window, Vec::new(), named),
                        of_neg: Some(NegCheck {
                            sampled,
                            have,
                            reply,
                        }),
                    };
                    let back = match hub {
                        Some(hub) => hub.spot_check(check),
                        None => Some(check),
                    };
                    // No checker: the need ids are still tested.
                    if let Some(neg) = back.and_then(|c| c.of_neg)
                        && neg.reply.send(neg.sampled.samples()).is_ok()
                    {
                        self.tested(session);
                    }
                }
                Ok(())
            }
            Report::Checked {
                session,
                ids,
                reply,
            } => {
                self.checked(session, &ids, reply);
                Ok(())
            }
            Report::Targets { session, ids } => {
                self.targets(session, &ids);
                Ok(())
            }
            Report::Dial(d) => {
                if let (addr::Kind::Live, Ok(o)) = (d.kind, &d.outcome) {
                    self.board.reached(d.relay, o.peer.map(|p| p.ip()));
                }
                let row = self.host(d.relay).map(|(e, host)| e.dial(&d, host));
                self.check(row).await
            }
            Report::Answered {
                relay, ms, answer, ..
            } => {
                let row = self
                    .host(relay)
                    .and_then(|(e, host)| e.answered(relay, host, ms, &answer));
                self.check(row).await
            }
            Report::Delivered(d) => {
                if let Some((e, host)) = self.host(d.relay) {
                    e.delivered(&d, host);
                }
                Ok(())
            }
            // The actor paused the host in its table already; the rows share that pause.
            Report::Refused { relay, .. } => {
                if let Some(rows) = &self.refused {
                    let _ = rows.send(relay);
                }
                Ok(())
            }
            Report::SessionOpen(o) => {
                // The runner names its sessions before their actor opens them.
                let runner = self.hub.as_ref().is_some_and(|h| h.runs(o.session));
                self.tally.opened();
                let seed = self.seeds.hash_one(o.session.0);
                let open = self
                    .sessions
                    .entry(o.session)
                    .or_insert_with(|| Open::new(o.relay, runner));
                open.opened = true;
                open.asked = Asked::parse(&o.filter);
                open.access = o.access;
                open.started_ms = o.started_ms;
                if let Some(hub) = &self.hub {
                    let of = match o.method {
                        Method::Neg => Lists::Neg,
                        _ => Lists::Walks,
                    };
                    open.charge = hub.account().charge(of);
                    hub.begins(o.session);
                }
                if o.method == Method::Req && runner {
                    open.walked = Some(Vec::new());
                }
                if o.method == Method::Neg {
                    let mut claims = Claims::new(seed, open.asked.kinds.clone());
                    if let Some(hub) = self.hub.as_ref().filter(|_| open.asked.audit) {
                        let charge = hub.account().charge(Lists::Neg);
                        claims.audited = Some(Audited::new(charge, open.asked.kinds.clone()));
                    }
                    open.claims = Some(claims);
                }
                let (session, asked) = (o.session, o.asked);
                let row = self.open_row(o);
                match self.sessions.get_mut(&session) {
                    Some(open) if !asked => {
                        open.row = row;
                        Ok(())
                    }
                    Some(open) => {
                        let stream = open.stream;
                        self.send_open(row, stream).await
                    }
                    None => Ok(()),
                }
            }
            Report::Asked { session } => {
                let Some(open) = self.sessions.get_mut(&session) else {
                    return Ok(());
                };
                let (row, stream) = (open.row.take(), open.stream);
                self.send_open(row, stream).await
            }
            Report::SessionEnd(mut e) => {
                // An actor that stops opens no gap (`net::actor::Stop`), and its relay can come back to the registry
                // in this run: the live coverage that ended here is a gap like any other.
                if e.method == Method::Live
                    && e.status == Status::Interrupted
                    && e.gap_from_ms == Some(None)
                    && e.started_ms < e.ended_ms
                {
                    e.gap_from_ms = Some(Some(e.ended_ms));
                }
                if let Some(from) = e.gap_from_ms {
                    self.board.gap(e.relay, from);
                }
                // The ids of a check still held here: the actor got them, and no request of it went out.
                if self.take_sampled(e.session).is_some() {
                    self.tested(e.session);
                }
                if e.method == Method::Neg {
                    self.verdict(&e).await?;
                }
                // A history session of the runner: it writes the final row when its wanted ids are done.
                let e = match &self.hub {
                    Some(hub) => match hub.ended(e) {
                        Some(e) => e,
                        None => return Ok(()),
                    },
                    None => e,
                };
                self.tally.ended(e.status, e.cause.clone());
                // It says nothing of its relay (docs/spec/collect.md#sessions). One of no history kind covers its window
                // with no request: its row is the proof.
                if !e.asked && e.window.is_empty() {
                    self.sessions.remove(&e.session);
                    return Ok(());
                }
                self.last_end_ms = self.last_end_ms.max(e.ended_ms);
                self.count_rejects(&e.rejected);
                self.board.rejected(e.relay, e.ended_ms, &e.rejected);
                let pos = live_pos(e.gap_from_ms);
                let Some(row) = self.final_row(e) else {
                    return Ok(());
                };
                self.held.push((row, pos));
                self.release().await
            }
        }
    }

    /// One admitted copy: outside its session's filter it is counted and dropped; an id that the map knows goes to the
    /// chain at once. Any other copy with bytes of the live pool, of a live subscription or of a recovery, waits for no
    /// read: it goes to the chain as `Seen::Unsure`, which reads its key before the bodies of its epoch. A copy of history
    /// waits for the known read.
    async fn copy(&mut self, copy: Admitted, permit: Permit) -> Result<(), Closed> {
        let now = self.clock.now_ms();
        let session = copy.session();
        // Each session that an actor opens has its entry before its first copy: with no entry this is a body of the
        // runner's fetch (`Open::opened`).
        let runner = self.hub.is_some();
        let open = self
            .sessions
            .entry(session)
            .or_insert_with(|| Open::new(copy.relay(), runner));
        if !open.asked.matches(copy.event()) {
            // Dropped, but the relay gave a copy: the seen-on-no-other share counts a copy of any result.
            let (relay, id) = (copy.relay(), copy.event().id);
            self.shares.copy(relay, &id, copy.method(), None, now);
            open.out_of_filter += 1;
            self.metrics.count(OUT_OF_FILTER, 1);
            return Ok(());
        }
        if let Some(walked) = open.walked.as_mut() {
            let grows = walked.len() == walked.capacity();
            walked.push((
                copy.event().created_at,
                self.seeds.hash_one(copy.event().id),
            ));
            if grows {
                open.weigh();
            }
        }
        if copy.method() == Method::Live {
            self.tally.live(copy.recv_ms());
        }
        let id = copy.event().id;
        let seen = read_map(&self.map).lookup(&id);
        let refetch = self.hub.as_ref().is_some_and(|h| h.refetches(session));
        let unsure = seen == Seen::Unsure;
        // A copy that waited here with bytes of the live pool would keep them from the live sockets for a read of history.
        let read = refetch || (unsure && permit.kind() == PoolKind::History);
        open.pending += u32::from(read);
        let p = Pending {
            copy,
            permit,
            fetched: self.mark_fetched(session, &id),
            refetch,
        };
        self.metrics
            .count("extra_key", u64::from(p.copy.extra_keys()));
        if !read {
            let by = if unsure { By::Unchecked } else { By::Map };
            return self.write(p, by).await;
        }
        self.queue_or_wait(p);
        Ok(())
    }

    /// A copy of a stored kind at `skip`: its id enters the map as skipped when it is the SHA-256 of its content, so the
    /// need split of a NIP-77 session counts it as present (docs/spec/collect.md#skipped-id). The
    /// `wanted` rows of its id go as those of a body (`came`), with no sighting (`bodies`). Its permit drops here.
    async fn skipped(&mut self, k: Skipped) -> Result<(), Closed> {
        let fetched = self.mark_fetched(k.session, &k.event.id);
        let (fresh, skips) = {
            let mut map = write_map(&self.map);
            let fresh = !map.skipped(&k.event.id);
            (fresh, map.skip(&k.event))
        };
        if !skips {
            if let Some(hub) = self.hub.as_ref().filter(|_| fetched) {
                hub.state().stay([k.event.id].iter());
            }
            return Ok(());
        }
        let body = Body {
            id: k.event.id,
            server: Some(k.relay),
            at_ms: k.recv_ms,
            refetch: false,
        };
        self.came(body, fetched, fresh);
        Ok(())
    }

    /// The need list `ids` of `window`, a piece of a NIP-77 session (docs/spec/collect.md#nip77, "Pieces"), whose relay
    /// has `remote_ids` ids there. The stage takes it whole or not at all: each id whose body is stored or in an open
    /// epoch, by the map or in `found`, is a `KnownId` that the session holds; a skipped id is present and gets
    /// nothing; every other id becomes a `wanted` row of the session's relay, by the line. With more of those than the
    /// session has room for, the piece is not taken, and nothing of it stays. `None`: no session of that name.
    ///
    /// The set of the relay in the piece counts each id once: not a known id outside the piece of its `created_at`, nor
    /// one that the session wants already.
    fn need(
        &mut self,
        session: SessionId,
        window: bigbrotr_core::Window,
        (remote_ids, local, shared): (u64, u64, Option<u64>),
        (mut ids, found): (Vec<EventId>, Vec<KnownId>),
    ) -> Option<Took> {
        let room = self.room(session)?;
        let now = self.clock.now_ms();
        let open = self.sessions.get_mut(&session)?;
        let named = ids.len();
        // A relay can name an id twice in one list too.
        ids.sort_unstable();
        ids.dedup();
        if let Some(hub) = &self.hub {
            let s = hub.state();
            ids.retain(|id| !s.tallies.names(session, id));
        }
        let mut again = count(named - ids.len());
        let (mut known, mut wanted) = (Vec::new(), Vec::new());
        {
            let map = read_map(&self.map);
            let found: HashMap<EventId, KnownId> = found.into_iter().map(|k| (k.id(), k)).collect();
            for id in ids {
                match map.known_id(&id).or_else(|| found.get(&id).copied()) {
                    Some(k) => known.push(k),
                    None if map.skipped(&id) => {}
                    None => wanted.push(id),
                }
            }
        }
        let n = count(wanted.len());
        let second = window.t_to.saturating_sub(window.t_from) <= 1;
        if n > room && !(second && room > 0 && n <= SECOND_MOST) {
            return Some(Took {
                taken: false,
                wanted: n,
                room,
            });
        }
        let outside = known.iter().filter(|k| !window.contains(k.created_at()));
        let outside = count(outside.count());
        again = again.saturating_add(outside);
        for k in &known {
            // The relay holds the body: a `neg` copy for the seen-on-no-other share.
            self.shares
                .copy(open.relay, &k.id(), Method::Neg, None, now);
        }
        if let Some(claims) = open.claims.as_mut() {
            claims.need(known, outside > 0);
            if let Some(audited) = &mut claims.audited {
                audited.compared = audited.compared.saturating_add(local);
                shared.into_iter().for_each(|at| audited.holds(at));
            }
        }
        open.weigh();
        // The Tally first: a third failure that deletes the new rows finds the ids in it
        // (docs/spec/collect.md#nip77, "Unserved ids").
        if let Some(hub) = &self.hub {
            hub.wants(session, remote_ids.saturating_sub(again), &wanted);
        }
        if n > 0 {
            open.lined += n;
            self.lined += n;
            self.line.push_back(Step::Want {
                session,
                relay: open.relay,
                ids: wanted,
            });
        }
        Some(Took {
            taken: true,
            wanted: n,
            room: room.saturating_sub(n),
        })
    }

    /// The need ids without a body that `session` may still want: what is left of the part of its relay in `wanted`
    /// (docs/spec/collect.md#wanted-room), of the line to PostgreSQL and of the memory of history; none while the
    /// governor holds `wanted`. `None`: the stage does not know the session.
    fn room(&self, session: SessionId) -> Option<u64> {
        // An actor opens each session before it reports on it.
        let open = self.sessions.get(&session)?;
        if *self.bounds.neg.borrow() == Neg::Hold {
            return Some(0);
        }
        let bounds = self.bounds.rows;
        let own = self.board.wanted_rows(open.relay) + open.lined;
        let others = (self.board.wanted_all() + self.lined).saturating_sub(own);
        let line = bounds.per_relay.saturating_sub(self.lined);
        let room = share::cap(bounds, others).saturating_sub(own).min(line);
        Some(match &self.hub {
            Some(hub) => room.min(hub.for_wanted(session)),
            None => room,
        })
    }

    /// `r` when the stage takes it now; `None` when it waits in the line. The end that the actor of a NIP-77 session
    /// reports waits for the rows of its need ids, so the runner has them all, and for the bodies that came before it.
    /// The end of a body request waits for the rows of its bodies: so the relay gets its next request only once
    /// PostgreSQL took those of the last one.
    fn in_line(&mut self, r: Report) -> Option<Report> {
        let waits = match &r {
            Report::SessionEnd(e) => self.claims(e.session).is_some_and(|c| c.waits()),
            Report::Fetched { .. } => {
                self.came_rows();
                self.hub.is_some()
            }
            _ => false,
        };
        if waits {
            self.line.push_back(Step::Then(Box::new(r)));
            return None;
        }
        Some(r)
    }

    /// Takes the steps at the head of the line that need no statement, then gives the statement of the next one; `None`
    /// at the end of the line. The caller has no statement in flight.
    async fn next_statement(&mut self) -> Result<Option<Statement>, Closed> {
        while let Some(step) = self.line.pop_front() {
            match step {
                Step::Want {
                    session,
                    relay,
                    ids,
                } => {
                    let n = u64::try_from(ids.len()).unwrap_or(u64::MAX);
                    let write = (self.want)(relay, ids);
                    return Ok(Some(Box::pin(async move {
                        Answer::Written {
                            session,
                            n,
                            added: write.await,
                        }
                    })));
                }
                Step::Need(list) => {
                    let left = {
                        let map = read_map(&self.map);
                        let told = |id: &EventId| map.known_id(id).is_some() || map.skipped(id);
                        list.ids.iter().filter(|id| !told(id)).copied().collect()
                    };
                    self.listing = Some(self.tag());
                    let read = (self.listed)(left);
                    return Ok(Some(Box::pin(
                        async move { Answer::Listed(list, read.await) },
                    )));
                }
                Step::Rows(mut d) => {
                    if d.asks().next().is_none() {
                        self.deliver(d, Rows::default()).await?;
                        continue;
                    }
                    let ids: Vec<EventId> = d.announced().copied().collect();
                    let refetched = d.refetched.iter().chain(&d.skipped).copied().collect();
                    d.void = self.voided(&ids);
                    let read = (self.announcers)(ids, refetched);
                    return Ok(Some(Box::pin(async move {
                        let rows = read.await;
                        Answer::Announcers(d, rows)
                    })));
                }
                Step::Then(r) => self.report(*r).await?,
            }
        }
        Ok(None)
    }

    /// The answer of the statement in flight.
    async fn executed(&mut self, answer: Answer) -> Result<(), Closed> {
        match answer {
            Answer::Written { session, n, added } => {
                self.lined = self.lined.saturating_sub(n);
                if let Some(open) = self.sessions.get_mut(&session) {
                    open.lined = open.lined.saturating_sub(n);
                    self.board.wanted_added(open.relay, added);
                }
                Ok(())
            }
            Answer::Announcers(d, rows) => self.deliver(d, rows).await,
            Answer::Listed(list, found) => {
                self.listing = None;
                let NeedList {
                    session,
                    window,
                    remote_ids,
                    local,
                    shared,
                    ids,
                    reply,
                    ..
                } = list;
                // A dropped reply ends the session `interrupted`: one that the stage does not know.
                if let Some(took) =
                    self.need(session, window, (remote_ids, local, shared), (ids, found))
                {
                    let _ = reply.send(took);
                }
                Ok(())
            }
        }
    }

    /// The line to its end.
    async fn line_out(&mut self) -> Result<(), Closed> {
        while let Some(statement) = self.next_statement().await? {
            let answer = statement.await;
            self.executed(answer).await?;
        }
        Ok(())
    }

    /// The spot check of a stretch of `session`, with the ids that its walk returned in it. Those of the seconds
    /// below it stay: the second at the bottom of a stretch is asked again by the next page, whose copies of it are not
    /// new (`net::walk::Fate::Seen`), so it is part of the next stretch. An actor opens each session before it reports
    /// on it.
    fn spot_check(
        &mut self,
        session: SessionId,
        window: bigbrotr_core::Window,
        saturated: Vec<u64>,
    ) -> Option<SpotCheck> {
        let open = self.sessions.get_mut(&session)?;
        let (returned, below): (Vec<_>, Vec<_>) = open
            .walked
            .take()
            .unwrap_or_default()
            .into_iter()
            .partition(|(at, _)| *at >= window.t_from);
        open.walked = Some(below);
        open.weigh();
        let named = Named::Returned {
            ids: returned.into_iter().map(|(at, id)| (id, at)).collect(),
            hash: self.seeds.clone(),
        };
        Some(SpotCheck {
            session,
            relay: open.relay,
            access: open.access,
            stretch: open.stretch(window, saturated, named),
            of_neg: None,
        })
    }

    /// The actor of the NIP-77 session `session` got its samples.
    fn tested(&mut self, session: SessionId) {
        if let Some(claims) = self.claims(session) {
            claims.answered();
        }
    }

    fn take_sampled(&self, session: SessionId) -> Option<Sampled> {
        self.hub.as_ref()?.take_sampled(session)
    }

    /// What `came` of the ids of the last spot check of `session`. Their rows wait for the final row of the session. A
    /// NIP-77 session waits on `reply` for the verdict on its need sample: the ids that it asks too, or the end.
    fn checked(
        &mut self,
        session: SessionId,
        came: &[CheckedId],
        reply: Option<oneshot::Sender<Judged>>,
    ) {
        let sampled = self.take_sampled(session);
        if sampled.is_some() {
            self.tested(session);
        }
        let Some(open) = self.sessions.get_mut(&session) else {
            return;
        };
        let more = || open.claims.as_mut().and_then(Claims::more);
        let Some(sampled) = sampled.or_else(more) else {
            return;
        };
        let rows = sampled.rows(open.relay, session, came);
        // A walk missed a known id, and the relay does not serve it by id either: it is gone when the walk ends `ok`.
        if open.walked.is_some()
            && let Some(hub) = &self.hub
        {
            let gone = rows
                .iter()
                .filter(|r| (r.claim, r.outcome) == (Claim::Known, SampleOutcome::NotServed));
            hub.proves(session, |p| {
                p.gone.extend(gone.map(|r| (r.created_at, r.id)));
            });
        }
        let is_unchecked =
            |r: &SampleRow| (r.claim, r.outcome) == (Claim::Known, SampleOutcome::NotCheckable);
        let is_unchecked = rows.iter().any(is_unchecked);
        open.samples.extend(rows);
        if let Some(hub) = &self.hub {
            hub.holes(session, sampled.holes(came));
        }
        let mut results = sampled.results(came);
        let mut judged = Judged::Passed;
        if let Some(claims) = open.claims.as_mut() {
            // No answer about the have ids: nothing tells a lost one from one that the relay hides, so the audit proves
            // none gone (docs/spec/collect.md#spot-checks, "Not checkable").
            if is_unchecked {
                claims.audited = None;
            }
            let failed = results.iter().any(|(_, r)| *r == SpotResult::Failed);
            match claims.answered_needs(&sampled, came, reply.is_some() && !failed) {
                spot::Asked::More(ids) => judged = Judged::Ask(ids),
                spot::Asked::Done {
                    known,
                    asked,
                    failed,
                    result,
                } => {
                    let cut = claims.cut;
                    let too_many = self.hub.as_ref().is_some_and(|hub| {
                        let tallies = &mut hub.state().tallies;
                        tallies.known(session, (known, asked), failed, cut)
                    });
                    if too_many {
                        judged = Judged::Violation;
                    }
                    let result = if too_many {
                        Some(SpotResult::Failed)
                    } else {
                        result
                    };
                    results.extend(result.map(|r| (SpotKind::Need, r)));
                }
            }
        }
        open.weigh();
        for (kind, result) in results {
            let at_ms = self.clock.now_ms();
            self.board.spot(open.relay, at_ms, kind, result);
        }
        if let Some(reply) = reply {
            let _ = reply.send(judged);
        }
    }

    /// What `came` of the targets that `session` asked: one row each, and no claim of the session.
    fn targets(&mut self, session: SessionId, came: &[CheckedId]) {
        let targets = self.hub.as_ref().and_then(|h| h.take_targets(session));
        let (Some(targets), Some(open)) = (targets, self.sessions.get_mut(&session)) else {
            return;
        };
        open.samples
            .extend(targets.sampled.rows(open.relay, session, came));
        open.weigh();
        if let Some(hub) = &self.hub {
            hub.targeted(open.relay, targets.to_ms);
        }
        for c in came {
            let result = match c.outcome {
                IdOutcome::NotServed => SpotResult::Passed,
                IdOutcome::Served => SpotResult::Failed,
                IdOutcome::NotCheckable => SpotResult::NotCheckable,
            };
            let at_ms = self.clock.now_ms();
            self.board
                .spot(open.relay, at_ms, SpotKind::DeletedTarget, result);
        }
    }

    /// The end of a NIP-77 session as its actor reported it (`spot::Verdict`). Its `neg` sightings go to the writer
    /// before its final row, so in the epoch of that row or an earlier one; then the rows of the bodies that came while
    /// it waited go, after the sightings of those bodies. A session that failed its checks voids its `wanted` rows
    /// first, so a body of one of them gives no sighting, now or until the runner has deleted the rows (`Hub::void`).
    /// Nor does a body that the relay did not serve to the samples, whose row goes all the same.
    /// The second end of a session of the runner, its final row, finds the verdict taken.
    async fn verdict(&mut self, e: &SessionEnd) -> Result<(), Closed> {
        let Some(open) = self.sessions.get_mut(&e.session) else {
            return Ok(());
        };
        let Some((verdict, ended)) = open.claims.as_mut().and_then(|c| c.verdict(e.status)) else {
            return Ok(());
        };
        open.weigh();
        if let Some(hub) = &self.hub {
            if verdict == Verdict::Failed {
                hub.void(e.relay, e.session);
            }
            // An id that the relay names and does not serve has not come back. No entry is made here: a session that asked
            // nothing has no final row to take it.
            if let Some(p) = hub.state().proved.get_mut(&e.session) {
                p.back.retain(|(_, id)| !ended.unserved.contains(id));
            }
            if let Some(audited) = ended.audited {
                hub.state().audited.insert(e.session, audited);
            }
        }
        let arrived: Vec<EventId> = ended.arrived.iter().map(KnownId::id).collect();
        let void = self.voided(&arrived);
        let sighted: Vec<KnownId> = ended
            .arrived
            .into_iter()
            .filter(|k| !void.contains(&(e.relay, k.id())) && !ended.unserved.contains(&k.id()))
            .collect();
        for id in ended.sightings.into_iter().chain(sighted) {
            let item = Item::Announced {
                id,
                relay: e.relay,
                access: e.access,
                recv_ms: e.ended_ms,
            };
            self.send(item).await?;
        }
        if !arrived.is_empty() {
            // A delivery, as the rows of every body that came: the sweep leaves these rows until an acknowledged epoch
            // holds this delete.
            if let Some(hub) = &self.hub {
                hub.state().leaves(arrived.iter());
            }
            let d = Delivery {
                arrived: Some((e.relay, arrived)),
                ..Delivery::default()
            };
            self.deliver(d, Rows::default()).await?;
        }
        Ok(())
    }

    /// The claims of the NIP-77 session `session`.
    fn claims(&mut self, session: SessionId) -> Option<&mut Claims> {
        self.sessions.get_mut(&session)?.claims.as_mut()
    }

    /// The void `wanted` rows among `ids`, each with its relay: a session of the relay failed its checks
    /// (`Hub::void`).
    fn voided(&self, ids: &[EventId]) -> HashSet<(RelayId, EventId)> {
        self.hub.as_ref().map(|h| h.voided(ids)).unwrap_or_default()
    }

    /// The NIP-77 session of `relay` that wanted `id` and waits for its end; of two, the one that started first.
    fn waiting(&mut self, relay: RelayId, id: &EventId) -> Option<&mut Open> {
        let hub = self.hub.as_ref()?;
        self.sessions
            .iter_mut()
            .filter(|(s, o)| o.relay == relay && hub.open_in(**s, id))
            .filter(|(_, o)| o.claims.as_ref().is_some_and(Claims::waits))
            .min_by_key(|(s, _)| **s)
            .map(|(_, o)| o)
    }

    /// Gives `t` to the runner when it runs `session`; else nothing goes anywhere.
    fn give(&self, session: SessionId, t: Toward) {
        if let Some(hub) = &self.hub {
            hub.give(session, t);
        }
    }

    /// A copy that the map did not know, counted in `pending` of its session.
    fn queue_or_wait(&mut self, p: Pending) {
        self.held_bytes += p.permit.bytes();
        if self.queue.len() + self.asked.len() < self.queue_max {
            self.queue.push(p);
        } else {
            self.waiting.push_back(p);
        }
        self.gauge();
    }

    /// Few copies wait, and the rest after a read is not over (`READ_REST`).
    fn rests(&self) -> bool {
        (1..READ_IDS).contains(&self.queue.len()) && self.read_at > Instant::now()
    }

    /// The next known read, when none is in flight and the stage does not rest: the copies of the queue that the map
    /// cannot tell by now. `last`: no more copy comes, so they go at once.
    async fn next_read(&mut self, last: bool) -> Result<Option<InFlight>, Closed> {
        if self.queue.is_empty() || !self.asked.is_empty() || (self.rests() && !last) {
            return Ok(None);
        }
        self.look_again().await?;
        self.asked = std::mem::take(&mut self.queue);
        if self.asked.is_empty() {
            return Ok(None);
        }
        let keys = |refetch: bool| {
            let of = self.asked.iter().filter(|p| p.refetch == refetch);
            of.map(|p| Key::of(p.copy.event())).collect()
        };
        self.read_began = Instant::now();
        self.reading = Some(self.tag());
        Ok(Some((self.read)(keys(false), keys(true))))
    }

    /// The copies in the queue and those that wait for room take no read when the map tells their id now.
    async fn look_again(&mut self) -> Result<(), Closed> {
        for p in std::mem::take(&mut self.queue) {
            if let Some(p) = self.told_now(p).await? {
                self.queue.push(p);
            }
        }
        while self.queue.len() < self.queue_max
            && let Some(p) = self.waiting.pop_front()
        {
            if let Some(p) = self.told_now(p).await? {
                self.queue.push(p);
            }
        }
        self.gauge();
        self.release().await
    }

    /// The answer of the read in flight: an id with a stored body is a known copy that needed the read; any other
    /// enters the map as new, so of two copies of one id in the batch only the first brings the body and the map answers
    /// the second. Then the others are looked up again: the later copies of a new id are no copies of a known id that
    /// needed the engine (docs/spec/api.md#res-status, `dedupe_hit_share`). A body that a refetch asked takes `stored`
    /// (`raise`).
    async fn answered(
        &mut self,
        (known, stored): (HashSet<EventId>, Vec<Stored>),
    ) -> Result<(), Closed> {
        let stored: HashMap<EventId, Stored> =
            stored.into_iter().map(|s| (EventId(s.id), s)).collect();
        let rest = (self.read_began.elapsed() * READ_REST).min(READ_RETRY_MAX);
        self.read_at = Instant::now() + rest;
        self.reading = None;
        for p in std::mem::take(&mut self.asked) {
            self.done(p.copy.session());
            self.held_bytes = self.held_bytes.saturating_sub(p.permit.bytes());
            if p.refetch {
                let stored = stored.get(&p.copy.event().id);
                self.raise(p, stored).await?;
            } else if known.contains(&p.copy.event().id) {
                let seen = write_map(&self.map).stored(&p.copy);
                self.send_copy(p, seen, None, true, By::Read).await?;
            } else {
                let seen = self.enter(&p);
                self.send_copy(p, seen, None, true, By::Absent).await?;
            }
        }
        self.look_again().await
    }

    /// A body that a refetch asked, with what `events` holds of its id (docs/spec/collect.md#refetch): a richer body
    /// than the stored one goes with the stored `ins`, any other gives its sighting only. An id with no stored body, as
    /// after a prune, writes nothing: only its rows go. The map gets no entry, as a refetch can ask every id of a kind.
    async fn raise(&mut self, p: Pending, stored: Option<&Stored>) -> Result<(), Closed> {
        let e = p.copy.event();
        let seen = read_map(&self.map).lookup(&e.id);
        let seen = match seen {
            // In an open epoch, when the read did not find it.
            known @ Seen::Known { .. } => known,
            _ if stored.is_some() => Seen::Known { sig8: None },
            _ => {
                if let Some(hub) = &self.hub {
                    hub.state().came.push_back(body_of(&p));
                }
                self.came_full();
                return Ok(());
            }
        };
        let ins = stored.and_then(|s| s.raised_by(p.copy.level()));
        self.send_copy(p, seen, ins, false, By::Map).await
    }

    /// A copy that waits for a read: when the map tells its id now, it needs no read and goes to the chain; else it
    /// comes back. The body of a refetch always needs the read.
    async fn told_now(&mut self, p: Pending) -> Result<Option<Pending>, Closed> {
        let e = p.copy.event();
        if p.refetch || read_map(&self.map).lookup(&e.id) == Seen::Unsure {
            return Ok(Some(p));
        }
        self.done(p.copy.session());
        self.held_bytes = self.held_bytes.saturating_sub(p.permit.bytes());
        self.write(p, By::Map).await?;
        Ok(None)
    }

    /// A copy whose verdict is known or new by the map: it enters the map (a known id takes the fingerprint
    /// of this verified signature when it had none) and goes to the chain.
    async fn write(&mut self, p: Pending, by: By) -> Result<(), Closed> {
        let seen = self.enter(&p);
        let fresh = !matches!(seen, Seen::Known { .. });
        self.send_copy(p, seen, None, fresh, by).await
    }

    /// The tag of an id that enters the map now.
    fn tag(&self) -> u64 {
        u64::try_from(self.w_ms).unwrap_or(0)
    }

    /// `p` enters the map with the tag of the last W sent: it goes to the chain before any later W. A new
    /// id keeps the tag open until an acknowledged epoch holds its row (`confirm`).
    fn enter(&mut self, p: &Pending) -> Seen {
        let tag = self.tag();
        let seen = write_map(&self.map).enter(&p.copy, tag);
        if seen == Seen::New {
            let (recv, lane) = (p.copy.recv_ms(), Lane::of_pool(p.permit.kind()));
            self.tags
                .entry(tag)
                .or_default()
                .of_mut(lane)
                .entry(p.copy.relay())
                .and_modify(|last| *last = (*last).max(recv))
                .or_insert(recv);
        }
        seen
    }

    /// The permit goes to the chain with the copy: it holds the bytes of the rows until their epoch is acknowledged,
    /// or until they are written when they wait in a cold buffer while the total holds (docs/spec/flow.md#cold-quota).
    ///
    /// `raised`: the insert day of the poorer stored row that this body makes richer. `fresh`: the map did not know the
    /// id when the copy came (`came`).
    async fn send_copy(
        &mut self,
        p: Pending,
        seen: Seen,
        raised: Option<u16>,
        fresh: bool,
        by: By,
    ) -> Result<(), Closed> {
        let now = self.clock.now_ms();
        let how = by.decided(seen);
        self.shares.copy(
            p.copy.relay(),
            &p.copy.event().id,
            p.copy.method(),
            (seen == Seen::New).then_some(New {
                created_at: p.copy.event().created_at,
                unsure: how == Decided::Unsure,
            }),
            now,
        );
        match how {
            Decided::Map | Decided::Read => self.metrics.count("known", 1),
            Decided::New => self.metrics.count("new", 1),
            // The chain decides it (`acknowledged`).
            Decided::Unsure => {}
        }
        // Before the copy goes: the W that covers it goes after it.
        self.tally.copy(now, p.copy.recv_ms(), how);
        let body = body_of(&p);
        let item = match (raised, seen, by) {
            (Some(ins), ..) => Item::Raised(p.copy, ins, p.permit),
            // No read checked it: the chain reads whether `events` holds its body (docs/spec/collect.md#dedupe-map).
            (None, Seen::New, By::Unchecked) => Item::Copy(p.copy, Seen::Unsure, p.permit),
            (None, ..) => Item::Copy(p.copy, seen, p.permit),
        };
        self.send(item).await?;
        self.came(body, p.fetched, fresh);
        Ok(())
    }

    /// The rows of a body whose copy went to the chain, or whose id became skipped (`Report::Skipped`), go now
    /// (docs/spec/collect.md#nip77, "When a body arrives"): each other relay with a `wanted` row of it gets its `neg`
    /// sighting, then the rows are deleted (`bodies`). A body that a body fetch asked, for a NEG session or for the
    /// sweep, takes the next batch (`came_rows`), so its row leaves long before a session with many ids ends. Any other
    /// body has rows only when it is `fresh` and an open NEG session waits on it.
    fn came(&mut self, body: Body, fetched: bool, fresh: bool) {
        let Some(hub) = &self.hub else {
            return;
        };
        let mut s = hub.state();
        if fetched {
            s.came.push_back(body);
            drop(s);
            self.came_full();
            return;
        }
        if fresh && s.tallies.is_open(&body.id) {
            s.leaves(std::iter::once(&body.id));
            drop(s);
            self.rows(vec![body]);
        }
    }

    /// Marks the rows of the body `id` of `session` as going (`HubState::leaving`) when a body fetch asked it; whether one
    /// did. Before the map holds the id: the sweep takes the rows of an id that the map holds and that has no mark as
    /// left over (`Runner::asks`), and the copy can wait long for room in the channel of the chain. A stage that stops
    /// there ends its run, and the next run has a new hub, with no mark: it asks the ids whose rows are left.
    fn mark_fetched(&self, session: SessionId, id: &EventId) -> bool {
        let Some(hub) = self.hub.as_ref().filter(|_| self.fetches(session)) else {
            return false;
        };
        hub.state().leaves(std::iter::once(id));
        true
    }

    /// Whether the bodies of `session` are those that a body fetch asked: it is a NIP-77 session, also one whose final
    /// row went before its last request came back, or one of the sweep (`Open::opened`).
    fn fetches(&self, session: SessionId) -> bool {
        let open = self.sessions.get(&session);
        self.hub.is_some() && open.is_none_or(|o| !o.opened || o.claims.is_some())
    }

    /// `came_rows` once the bodies fill a batch.
    fn came_full(&mut self) {
        let came = self.hub.as_ref().map_or(0, |hub| hub.state().came.len());
        if came >= fetch::IDS_PER_REQUEST {
            self.came_rows();
        }
    }

    /// Deletes the `wanted` rows of the bodies in `HubState::came`, in batches of the size of a request: one read of
    /// the announcers for each. Their copies went to the chain before, so no row leaves before the sightings that
    /// replace it.
    fn came_rows(&mut self) {
        while let Some(hub) = &self.hub {
            let batch: Vec<Body> = {
                let came = &mut hub.state().came;
                let n = came.len().min(fetch::IDS_PER_REQUEST);
                came.drain(..n).collect()
            };
            if batch.is_empty() {
                return;
            }
            self.rows(batch);
        }
    }

    /// Puts in the line the delivery of `bodies`, whose ids are in `HubState::leaving`. Bodies that come
    /// one after another share one read of their announcers, up to the size of a request.
    fn rows(&mut self, bodies: Vec<Body>) {
        let Some(d) = self.delivery(bodies) else {
            return;
        };
        if let Some(Step::Rows(last)) = self.line.back_mut()
            && last.asks().chain(d.asks()).count() <= fetch::IDS_PER_REQUEST
        {
            last.known.extend(d.known);
            last.skipped.extend(d.skipped);
            last.refetched.extend(d.refetched);
        } else {
            self.line.push_back(Step::Rows(d));
        }
    }

    /// The delivery of `bodies`, `None` with no row to send. A body that the map does not hold never
    /// reached the chain, or its id left the map since: its rows stay, and are found again.
    fn delivery(&self, bodies: Vec<Body>) -> Option<Delivery> {
        let mut d = Delivery::default();
        let mut lost = Vec::new();
        {
            let map = read_map(&self.map);
            for b in bodies {
                if b.refetch {
                    d.refetched.push(b.id);
                    continue;
                }
                match map.known_id(&b.id) {
                    Some(k) => d.known.push((b, k)),
                    None if map.skipped(&b.id) => d.skipped.push(b.id),
                    None => lost.push(b.id),
                }
            }
        }
        if !lost.is_empty() {
            self.hub.as_ref()?.state().stay(lost.iter());
        }
        let any = d.asks().next().is_some();
        any.then_some(d)
    }

    /// Sends the rows of the bodies of `d` (`bodies`), which are `rows`. The sweep
    /// leaves the rows of its ids until an acknowledged epoch holds the deletes (`confirm`).
    async fn deliver(&mut self, d: Delivery, rows: Rows) -> Result<(), Closed> {
        let ids: Vec<EventId> = d.leaving().copied().collect();
        let items = self.bodies(d, rows);
        let relays: BTreeSet<RelayId> = items
            .iter()
            .filter_map(|i| match i {
                Item::Arrived(relay, _) => Some(*relay),
                _ => None,
            })
            .collect();
        for item in items {
            self.send(item).await?;
        }
        if let Some(hub) = &self.hub {
            let mut s = hub.state();
            s.waiting -= ids.len();
            if relays.is_empty() {
                s.left(ids.iter());
            } else {
                s.deletes.push(Deletes {
                    lane: Lane::Live,
                    w_ms: self.w_ms,
                    at_ms: self.clock.now_ms(),
                    relays,
                    ids,
                });
            }
        }
        Ok(())
    }

    fn done(&mut self, session: SessionId) {
        if let Some(open) = self.sessions.get_mut(&session) {
            open.pending = open.pending.saturating_sub(1);
        }
    }

    /// The queue of the known read on its gauge, and the copies that wait to the tally. The first in line of each list is
    /// taken as its oldest: the actors stamp each copy before they send it, so the order of arrival is the order of
    /// receipt up to the jitter of the report channel.
    fn gauge(&self) {
        let ids = self.queue.len() + self.asked.len();
        self.metrics
            .known_queue
            .set(i64::try_from(ids).unwrap_or(i64::MAX));
        let first = |p: Option<&Pending>| p.map(|p| p.copy.recv_ms());
        let asked_ms = first(self.asked.first()).or(first(self.queue.first()));
        self.tally.queue(stages::Queue {
            waiting: u64::try_from(ids).unwrap_or(u64::MAX),
            fallback_first_ms: asked_ms,
            bytes: self.held_bytes,
            first_ms: asked_ms
                .into_iter()
                .chain(first(self.waiting.front()))
                .min(),
        });
    }

    /// An acknowledgement, of an epoch of `lane` whose W is `w_ms`. A copy that the stage sent to that lane while the
    /// last W it had sent was below `w_ms` came to the chain before the W of that epoch, so that epoch or an earlier
    /// one of the lane holds its row, or a cold buffer does. The writer publishes the `pinned` time of each relay
    /// before the acknowledgement: a row of a relay with no `pinned`, or with a `pinned` after the receive time of the
    /// row, is written too (docs/spec/flow.md#cold-wait). So a tag below `w_ms` whose copies are written in both lanes
    /// is done, and the map may drop its ids (`Recent::turn`). The epoch number cannot tell this: an id that enters
    /// while an epoch is in flight goes into the next one, and the stage reads only the newest acknowledgement.
    ///
    /// The same rule tells the `wanted` deletes that the stage sent, which wait in the writer for the cold rows of
    /// their relay sent before them (docs/spec/flow.md#wanted-delete) and for a body of their ids that live has not
    /// acknowledged (docs/spec/flow.md#lanes): so an epoch of live ends that wait, and one of history with a W sent
    /// after it holds the deletes. From then on a row that is still there is one that the writer left or dropped, and
    /// the sweep may take it (docs/spec/collect.md#sweep).
    fn confirm(&mut self, lane: Lane, w_ms: i64) {
        let below = u64::try_from(w_ms).unwrap_or(0);
        if lane == Lane::Bulk {
            self.written.retain(|(before, _)| *before >= w_ms);
        }
        let cold = self.cold.of(lane).borrow().clone();
        let out = |relay: &RelayId, recv: i64| cold.pinned.get(relay).is_none_or(|&p| p > recv);
        self.tags.retain(|&tag, copies| {
            if tag < below {
                copies.of_mut(lane).retain(|r, recv| !out(r, *recv));
            }
            copies.both().iter().any(|of| !of.is_empty())
        });
        // An id that came and was stored while a read ran is not in its answer: the map keeps it until the read ends.
        let rows = self.tags.first_key_value().map(|(&tag, _)| tag);
        let open = [rows, self.reading, self.listing];
        let open = open.into_iter().flatten().min();
        // The half that leaves is freed with no lock on the map.
        let gone = write_map(&self.map).turn(open);
        drop(gone);
        if let Some(hub) = &self.hub {
            let mut s = hub.state();
            let over = |d: &mut Deletes| {
                d.lane == lane && d.w_ms < w_ms && d.relays.iter().all(|r| out(r, d.at_ms))
            };
            let mut done: Vec<Deletes> = s.deletes.extract_if(.., over).collect();
            match lane {
                Lane::Live => {
                    for d in &mut done {
                        (d.lane, d.w_ms) = (Lane::Bulk, self.w_ms);
                    }
                    s.deletes.append(&mut done);
                }
                Lane::Bulk => s.left(done.iter().flat_map(|d| &d.ids)),
            }
            let over =
                |w: &mut Settling| w.lane == lane && w.at_ms < w_ms && out(&w.relay, w.at_ms);
            let settled: Vec<Settling> = s.settling.extract_if(.., over).collect();
            for mut wait in settled {
                match lane {
                    Lane::Live => {
                        wait.lane = Lane::Bulk;
                        s.settling.push(wait);
                    }
                    // A runner that has ended waits for nothing.
                    Lane::Bulk => _ = wait.told.send(()),
                }
            }
        }
    }

    async fn tick(&mut self, now: i64) -> Result<(), Closed> {
        self.came_rows();
        let due = self.evidence.as_mut().map(Evidence::due);
        self.checks(due).await?;
        self.advance(now - GRACE_MS).await
    }

    /// Sends each of `rows`, `checks` rows of collect's own sockets, into the open epoch.
    async fn checks(&self, rows: Option<Vec<CheckRow>>) -> Result<(), Closed> {
        for row in rows.into_iter().flatten() {
            self.send(Item::Check(Box::new(row))).await?;
        }
        Ok(())
    }

    /// Moves W forward to `w_ms`, then sends the final rows that it now covers. The chain puts W in the epoch it seals
    /// next, so a final row never goes out in an epoch whose W is before its end.
    async fn advance(&mut self, w_ms: i64) -> Result<(), Closed> {
        if w_ms <= self.w_ms {
            return Ok(());
        }
        self.w_ms = w_ms;
        self.send(Item::Watermark(w_ms)).await?;
        self.release().await
    }

    /// Sends each held final row that W covers and whose session has no copy waiting; one that changes the live `pos` of
    /// its relay waits behind an earlier held one that does. That wait keeps the report order of the changes: the
    /// pause limit ends a live session in the past, so a later row can have the earlier `ended`
    /// (docs/spec/flow.md#move-order).
    async fn release(&mut self) -> Result<(), Closed> {
        let mut waiting = HashSet::new();
        let mut ready = Vec::new();
        for (row, pos) in std::mem::take(&mut self.held) {
            let moves = pos != Change::Keep;
            if !(moves && waiting.contains(&row.relay))
                && row.ended_ms <= self.w_ms
                && self.sessions.get(&row.id).is_none_or(|o| o.pending == 0)
            {
                ready.push((row, pos));
            } else {
                if moves {
                    waiting.insert(row.relay);
                }
                self.held.push((row, pos));
            }
        }
        for (row, pos) in ready {
            let open = self.sessions.remove(&row.id);
            // One that no actor opened is of the runner.
            let stream = open.as_ref().map_or(Stream::History, |o| o.stream);
            // The samples and what the session proves of the ids that its relay gave before go first: the chain holds them
            // for the final row, so all are in one epoch.
            if let Some(open) = open {
                for sample in open.samples {
                    self.send(Item::Sample(sample)).await?;
                }
                if let Some(proved) = open.proved {
                    let (rows, room) = proved.rows(&row);
                    for item in rows {
                        self.send(item).await?;
                    }
                    self.written.push((self.w_ms, room));
                }
            }
            self.send(Item::Session(row, stream, pos)).await?;
        }
        Ok(())
    }

    async fn send_open(&mut self, row: Option<SessionRow>, stream: Stream) -> Result<(), Closed> {
        match row {
            Some(row) => self.send(Item::Session(row, stream, Change::Keep)).await,
            None => Ok(()),
        }
    }

    /// The rows of the bodies that came for a session, or on another socket (docs/spec/collect.md#nip77): the relay
    /// that served a body has its sighting from the copy, which went to the chain before; each other relay that
    /// announced it gets a `neg` sighting; then the `wanted` rows of the body go. The sightings go first, so an epoch sealed
    /// between them leaves an announcer with its sighting and its row, never with neither.
    ///
    /// `rows` are the `wanted` rows read since the body came, not when the runner asked for it: a NEG session of
    /// another relay may have written its row of the id since. No row of it comes later: the map knew the body, so
    /// `need` makes a later announcement a `KnownId` with no row, and the rows of an earlier one were before this
    /// delivery in the line, so on disk before the read.
    ///
    /// A body of a kind at `skip` that the map holds as skipped has no sighting at all: only its rows go
    /// (docs/spec/collect.md#skipped-id).
    ///
    /// An announcer whose row is void gets no sighting, only the delete (`Hub::void`). The void rows are read before
    /// the announcers: a void that ends between the two reads had its rows deleted first, so a row that the read
    /// after it returns is a claim written since, and a row that the runner deletes after the read is void at the
    /// first. An announcer whose NEG session wanted the id and waits for its end gets its sighting, and loses its row,
    /// with that end (`spot::Claims::hold`), so a relay that fails its samples gets no `neg` sighting from a body of
    /// another relay.
    ///
    /// `refetched`: the rows of a refetch for the bodies that one asked and for the skipped ids. They go with no
    /// sighting; those of a body that came another way stay, as only a refetch makes its row richer.
    fn bodies(&mut self, d: Delivery, (rows, refetched): Rows) -> Vec<Item> {
        let Delivery {
            known,
            skipped,
            refetched: _,
            arrived,
            void,
        } = d;
        let now = self.clock.now_ms();
        let mut holders: HashMap<EventId, Vec<RelayId>> = HashMap::new();
        for (id, relay) in rows {
            holders.entry(id).or_default().push(relay);
        }
        let mut items = Vec::new();
        let mut deletes: BTreeMap<RelayId, Vec<EventId>> = BTreeMap::new();
        for (b, known) in known {
            for relay in holders.remove(&b.id).unwrap_or_default() {
                if Some(relay) != b.server && !void.contains(&(relay, b.id)) {
                    // It has the body too: a `neg` copy for the seen-on-no-other share, as a need id whose body is
                    // known.
                    self.shares.copy(relay, &b.id, Method::Neg, None, now);
                    if let Some(open) = self.waiting(relay, &b.id) {
                        if let Some(claims) = open.claims.as_mut() {
                            claims.hold(known);
                        }
                        open.weigh();
                        continue;
                    }
                    items.push(Item::Announced {
                        id: known,
                        relay,
                        // A NIP-77 session answers no challenge.
                        access: Access::Anon,
                        recv_ms: b.at_ms,
                    });
                }
                deletes.entry(relay).or_default().push(b.id);
            }
        }
        for id in skipped {
            for relay in holders.remove(&id).unwrap_or_default() {
                deletes.entry(relay).or_default().push(id);
            }
        }
        for (id, relay) in refetched {
            deletes.entry(relay).or_default().push(id);
        }
        let deletes = deletes.into_iter().chain(arrived);
        items.extend(deletes.map(|(relay, ids)| Item::Arrived(relay, ids)));
        items
    }

    /// The evidence state and the registry host of `relay`, when collect writes `checks` rows and the relay has a host.
    fn host(&mut self, relay: RelayId) -> Option<(&mut Evidence, u32)> {
        let host = self.board.host(relay)?;
        Some((self.evidence.as_mut()?, host))
    }

    /// Sends a `checks` row of collect's own connections into the open epoch.
    async fn check(&self, row: Option<CheckRow>) -> Result<(), Closed> {
        match row {
            Some(row) => self.send(Item::Check(Box::new(row))).await,
            None => Ok(()),
        }
    }

    /// Sends `item`; a sighting that it holds then reaches the Tallies of its relay: the final row of a session
    /// of that relay goes after it, so in its epoch or a later one (`unserved::Tallies::sighted`). With provenance
    /// `off` a `neg` sighting or a sample is not sent: the writer keeps no relay link of any kind, and its chain ends
    /// at such an item (docs/spec/config.md#provenance). The Tallies still get the sighting: the relay announced the
    /// id and its body came, so the id is served all the same (docs/spec/collect.md#nip77, "Unserved ids").
    async fn send(&self, item: Item) -> Result<(), Closed> {
        let sighting = match &item {
            Item::Copy(a, ..) | Item::Raised(a, ..) => {
                let e = a.event();
                Some((a.relay(), e.id, e.created_at, e.kind, a.recv_ms()))
            }
            Item::Announced {
                id, relay, recv_ms, ..
            } => Some((*relay, id.id(), id.created_at(), id.kind(), *recv_ms)),
            _ => None,
        };
        let linked = matches!(
            item,
            Item::Announced { .. } | Item::Sample(_) | Item::Transition(_) | Item::Retention(_)
        );
        if self.provenance || !linked {
            self.chains.send(item).map_err(|_| Closed)?;
        }
        if let (Some((relay, id, at, kind, recv_ms)), Some(hub)) = (sighting, &self.hub) {
            let mut s = hub.state();
            s.tallies.sighted(relay, &id, at);
            if REQUESTS.contains(&kind.0) {
                let newest = s.requested.entry(relay).or_insert(recv_ms);
                *newest = recv_ms.max(*newest);
            }
        }
        Ok(())
    }

    /// The row at open: `status = open`, `ended = 0`, no window yet (docs/spec/collect.md#sessions).
    fn open_row(&self, o: SessionOpen) -> Option<SessionRow> {
        Some(SessionRow {
            id: o.session,
            relay: o.relay,
            access: o.access,
            method: session_method(o.method)?,
            filter: o.filter,
            t_from: 0,
            t_to: 0,
            started_ms: o.started_ms,
            ended_ms: 0,
            found: 0,
            missing: 0,
            remote_ids: 0,
            bytes: 0,
            messages: 0,
            pages: 0,
            rejected: Vec::new(),
            unserved: Vec::new(),
            tls: self.tls(o.relay),
            status: Status::Open,
            compared: 0,
            missing_known: 0,
        })
    }

    /// The final row: the actor's counts, less the copies that the stage found outside the filter, which count as
    /// `out_of_filter` beside the actor's own, and with the rejects of its body fetches. The stage counted both in the
    /// metric already.
    fn final_row(&mut self, e: SessionEnd) -> Option<SessionRow> {
        // Targets whose request did not go out.
        let _ = self.hub.as_ref().and_then(|h| h.take_targets(e.session));
        let proved = self.hub.as_ref().and_then(|h| h.take_proved(e.session));
        let compared = match (&proved, e.status) {
            (Some(p), Status::Ok) => p.compared,
            _ => 0,
        };
        if let Some(open) = self.sessions.get_mut(&e.session) {
            open.proved = proved;
        }
        let open = self.sessions.get(&e.session);
        let dropped = open.map_or(0, |o| o.out_of_filter);
        let mut rejected: BTreeMap<String, u32> = e.rejected;
        if dropped > 0 {
            *rejected.entry(OUT_OF_FILTER.to_owned()).or_default() += dropped;
        }
        if let Some(o) = open {
            add_counts(&mut rejected, &o.fetched);
        }
        let missing_known = self.hub.as_ref().map(|h| h.take_missing(e.session));
        Some(SessionRow {
            id: e.session,
            relay: e.relay,
            access: e.access,
            method: session_method(e.method)?,
            filter: e.filter,
            t_from: e.window.t_from,
            t_to: e.window.t_to,
            started_ms: e.started_ms,
            ended_ms: e.ended_ms,
            found: e.found.saturating_sub(u64::from(dropped)),
            // The unserved ids of a `neg` row, as `scheduler::unserved` ended it.
            missing: e.missing,
            remote_ids: e.remote_ids,
            bytes: e.bytes,
            messages: e.messages,
            pages: u32::try_from(e.pages).unwrap_or(u32::MAX),
            rejected: rejected.into_iter().collect(),
            unserved: e.unserved,
            tls: self.tls(e.relay),
            status: e.status,
            compared,
            missing_known: missing_known.unwrap_or(0),
        })
    }

    /// A session on a `wss` relay ran over a verified chain: the dial refuses any other.
    fn tls(&self, relay: RelayId) -> bool {
        self.board.url(relay).is_some_and(|u| u.tls())
    }

    /// The verdicts of an actor: every copy that it did not keep, by reason, one count each in
    /// `bb_collect_admitted_total`, `too_large` without its kind.
    fn count_rejects(&self, rejected: &BTreeMap<String, u32>) {
        for (reason, &n) in rejected {
            let result = reason.split_once(':').map_or(reason.as_str(), |(r, _)| r);
            self.metrics.count(result, u64::from(n));
        }
    }
}

/// Adds the counts of `more` to `to`, by reason.
fn add_counts(to: &mut BTreeMap<String, u32>, more: &BTreeMap<String, u32>) {
    for (reason, &n) in more {
        let count = to.entry(reason.clone()).or_default();
        *count = count.saturating_add(n);
    }
}

/// The map to read. No guard of it lives across an await, so the stage never holds the map while it waits. A panic
/// aborts a release build, so only a test can see the lock poisoned.
pub(super) fn read_map(map: &SharedMap) -> RwLockReadGuard<'_, Recent> {
    map.read().unwrap_or_else(PoisonError::into_inner)
}

/// The map to change; the actors' lookups give the full check until the guard drops.
pub(super) fn write_map(map: &SharedMap) -> RwLockWriteGuard<'_, Recent> {
    map.write().unwrap_or_else(PoisonError::into_inner)
}

/// The parts of a session's filter that an event matches or not (NIP-01): `since` and `until` both included, and
/// `kinds`; and its note of the kinds that collect skips. The filter is the actor's own text; a member that is absent,
/// or that this stage cannot read, asks for every event.
#[derive(Debug, Default, PartialEq, Eq)]
struct Asked {
    since: Option<u64>,
    until: Option<u64>,
    kinds: AskedKinds,
    /// The session is an audit (docs/spec/collect.md#audit).
    audit: bool,
}

impl Asked {
    fn parse(filter: &str) -> Asked {
        let Ok(serde_json::Value::Object(f)) = serde_json::from_str(filter) else {
            return Asked::default();
        };
        let runs = |key| -> Option<Vec<(u16, u16)>> {
            f.get(key)
                .and_then(|runs| serde_json::from_value(runs.clone()).ok())
        };
        // A history session that asks a list of the known kinds names their runs alone (`net::actor::HistoryAsks`).
        let asked = match f.get("kinds").and_then(|k| k.as_array()) {
            Some(ks) => Some(
                ks.iter()
                    .filter_map(|k| u16::try_from(k.as_u64()?).ok())
                    .collect(),
            ),
            None => runs("kept").map(|runs| {
                runs.into_iter()
                    .flat_map(|(first, last)| first..=last)
                    .collect()
            }),
        };
        Asked {
            since: f.get("since").and_then(serde_json::Value::as_u64),
            until: f.get("until").and_then(serde_json::Value::as_u64),
            kinds: AskedKinds {
                asked,
                skipped: runs("skipped").unwrap_or_default(),
            },
            audit: f.get("audit").and_then(serde_json::Value::as_bool) == Some(true),
        }
    }

    fn matches(&self, e: &Event) -> bool {
        self.since.is_none_or(|s| e.created_at >= s)
            && self.until.is_none_or(|u| e.created_at <= u)
            && self
                .kinds
                .asked
                .as_ref()
                .is_none_or(|k| k.contains(&e.kind.0))
    }
}

/// An actor reports `live`, `req` and `neg` sessions; an import writes none.
fn session_method(m: Method) -> Option<SessionMethod> {
    match m {
        Method::Live => Some(SessionMethod::Live),
        Method::Req => Some(SessionMethod::Req),
        Method::Neg => Some(SessionMethod::Neg),
        Method::Import => None,
    }
}

#[cfg(test)]
mod tests;
