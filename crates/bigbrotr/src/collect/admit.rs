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
//! `KnownId` values here, or wait for their body in its open piece (docs/spec/collect.md#nip77, "Bodies"): the stage
//! gives them to the actor one request at a time, and takes what came of each. It answers the samples of the session
//! from what it holds, and at the end that its actor reports hands the held ids to the writer as `neg` sightings when
//! the samples passed, a part at a time (`Stage::hand`), else drops them (docs/spec/collect.md#spot-checks,
//! `spot::Claims`). What a session leaves that a pause stopped stays in the hub, and the next session of the relay goes on
//! with it (`Parked`).
//!
//! No report waits for a read of the record: a need list waits for its known read in a line of its own (`NeedList`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::hash::{BuildHasher, RandomState};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime};

use bigbrotr_core::doc::Provenance;
use bigbrotr_core::kinds::RESTRICTED;
use bigbrotr_core::permit::{Permit, PoolKind};
use bigbrotr_core::session::Status;
use bigbrotr_core::time::Partition;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, Event, EventId, Method, RelayId, SessionId, Window};
use bigbrotr_net::actor::{
    CheckedId, Fingerprints, IdOutcome, Judged, Missed, Next, Report, Retry, Samples, SessionEnd,
    SessionOpen, Sinks, Skipped, Took,
};
use bigbrotr_net::addr;
use bigbrotr_net::neg::ListPermit;
use bigbrotr_store::Store;
use bigbrotr_store::chain::{Clock, Item, Rows as ToChains};
use bigbrotr_store::coverage::{Given, GivenBefore};
use bigbrotr_store::dedupe::fallback::{self, Key, Stored};
use bigbrotr_store::dedupe::known;
use bigbrotr_store::dedupe::{KnownId, Recent, Seen};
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
use super::months::Months;
use super::removals::{Audited, Proved};
use super::requests::Requests;
use super::rows::Board;
use super::scheduler::piece::{Knows, Piece};
use super::scheduler::unserved::Excuses;
use super::spot::{self, AskedKinds, Claims, Named, Sampled, Stretch, Targets};
use super::stages::{self, Decided};
use crate::metrics::{SpotKind, SpotResult};

/// The `neg` sightings that a session gives the writer at once (start value): as many as the queue of a lane holds.
const PART: usize = 1_000;
/// How often the stage moves W.
const WATERMARK_EVERY: Duration = Duration::from_millis(500);
/// W stays this far behind the time of the mark that came back: an actor stamps a frame, admits it on the verify pool
/// (its turn behind at most one copy of each other socket part, then one parse, one id and one signature check: 90 ms
/// for 4,000 parts on 4 threads, `bigbrotr_net::verify`, well under this) and sends the copy. So a copy that asked for
/// its place on the channel after the mark has a receive time after W.
const GRACE_MS: i64 = 1_000;
/// The probe asks for an event that its relay gave at least this long ago (`Stage::given`).
const GIVEN_AFTER_MS: i64 = 3_600_000;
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

/// The known read of the ids that a relay listed for a piece: those with a stored body. As `Read` else.
pub(super) type Listed = Arc<dyn Fn(Window, Vec<EventId>) -> Found + Send + Sync>;

type Found = Pin<Box<dyn Future<Output = Vec<KnownId>> + Send>>;

/// A mark of W on its way to a place on the channel of live (`Stage::mark`).
type Marking = Pin<Box<dyn Future<Output = ()> + Send>>;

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
/// of the reports of its actor.
#[derive(Debug)]
pub(super) enum Toward {
    /// The end of a body request of a refetch (`Report::Fetched`), less its counts, which the stage took.
    Fetched {
        relay: RelayId,
        missed: Vec<EventId>,
        unsent: Vec<EventId>,
        refused: bool,
        budget: bool,
        violation: bool,
    },
    /// The actor ended the session: the runner writes its final row (`Hub::end`).
    End {
        end: Box<SessionEnd>,
        /// The relay did not serve too many of the ids that it listed, and had not done so since its last session
        /// without: this one ends `interrupted`, and the relay is asked again after a while
        /// (docs/spec/collect.md#nip77, "Unserved ids").
        unserved: bool,
    },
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

/// The longest pause of a host that a stopped session leaves its ids for, and how long they wait for the next session
/// after it, in the time of the plan (start values): they cost memory that other relays need, and a relay that stays
/// away longer compares its window again.
pub(super) const PARKED: Duration = Duration::from_secs(3_600);

/// The answers of a relay for the targets of deletion requests stay this long in RAM (start value): far longer than an
/// epoch takes to its commit.
const ANSWERED_MS: i64 = 600_000;

/// What a NIP-77 session leaves whose end came before that of its piece (`SessionEnd::parked`): the next session of the
/// relay of that kind goes on with it (docs/spec/collect.md#nip77, "An open piece").
struct Parked {
    relay: RelayId,
    /// The session was a revisit.
    revisit: bool,
    /// The first step of the plan that found it, or the last one in a pause of its host.
    since: Option<SystemTime>,
    /// The session that the runner started to go on with it: it stays until that one opens.
    next: Option<SessionId>,
    claims: Claims,
    /// What the claims take in RAM.
    charge: Charge,
    /// The start of the first session that compared a piece of it, Unix milliseconds.
    started_ms: i64,
    /// What the hub holds of its spot checks.
    unproved: Option<u64>,
    sampled: Option<Sampled>,
    holes: Option<BTreeSet<Partition>>,
    proved: Option<Proved>,
}

/// A body that a refetch asked, on its way to an acknowledged epoch: then its row goes.
struct Refetched {
    id: EventId,
    relay: RelayId,
    recv_ms: i64,
    /// The last W that the stage sent before its copy.
    w_ms: i64,
}

/// The read of what an audit proves gone waits (`Hub::in_the_record`).
struct Settling {
    /// The lane whose acknowledgement it waits for: first that of live, which can still have an event that the audit did
    /// not need, then that of history, which has those that it got.
    lane: Lane,
    relay: RelayId,
    /// The end of the audit.
    at_ms: i64,
    told: oneshot::Sender<()>,
}

/// Where the stage and the history runner meet. The runner names its history sessions; the stage then gives it their
/// reports (`Toward`) in place of writing their final row. What an ended session leaves to the next one of its relay
/// (`Parked`) is here, as the runner knows when the actor of a relay is gone. Clones share the state.
#[derive(Clone)]
pub(super) struct Hub {
    tx: mpsc::UnboundedSender<Toward>,
    checks: mpsc::UnboundedSender<SpotCheck>,
    state: Arc<Mutex<HubState>>,
    /// The memory of the sessions, of the stage and of the runner (docs/spec/flow.md#history-memory).
    account: Account,
    months: Arc<Months>,
}

#[derive(Default)]
struct HubState {
    /// The runner has ended (`Hub::close`).
    closed: bool,
    /// The sessions, with no row of their own, that ask the ids of a refetch (`Hub::refetch`).
    refetches: HashSet<SessionId>,
    /// The bodies of a refetch that no acknowledged epoch is known to hold, and the ids whose row goes.
    refetched: Vec<Refetched>,
    stored: Vec<EventId>,
    sessions: HashSet<SessionId>,
    /// Those of the runner that their actor has not begun: no `SessionOpen` of them came.
    queued: HashSet<SessionId>,
    /// The oldest first.
    parked: Vec<Parked>,
    /// The relay and the kind of each one that left before a session went on with it: its actor keeps a place that has
    /// no ids here, until the runner tells it (`Hub::goes_on`, `Hub::expire`).
    gone: Vec<(RelayId, bool)>,
    /// The top of the highest stretch of each history session whose ids were not read for its spot check
    /// (`Hub::unproved`), until its end takes it.
    unproved: HashMap<SessionId, u64>,
    /// The missing known ids of the stretches of each walk so far (`Hub::missing_known`), until its final row takes them.
    missing_known: HashMap<SessionId, u64>,
    /// The ids of the last spot check of each session that waits for its result (`Hub::sampled`).
    sampled: HashMap<SessionId, Sampled>,
    /// The targets of each session that its actor has, until they are answered or the session ends.
    targets: HashMap<SessionId, Targets>,
    /// What each relay did with the targets that it was asked for in the last `ANSWERED_MS` of its answers, the newest
    /// last: when, and whether it served the id.
    answered: HashMap<RelayId, Vec<(i64, EventId, bool)>>,
    /// The deletion requests whose targets no session asked.
    requests: Requests,
    /// Up to which arrival each session asked the targets that were due, or had none to ask, until its final row
    /// (`Hub::targeted`).
    targeted: HashMap<SessionId, i64>,
    /// What each session proves of the ids that its relay gave before (`Hub::proves`), until its final row takes it.
    proved: HashMap<SessionId, Proved>,
    /// The reconciliation of each audit whose samples passed, until the runner ends it (`Hub::take_audited`).
    audited: HashMap<SessionId, Audited>,
    /// The months of the ids that the relay served to the checks of each session (`Hub::take_holes`).
    holes: HashMap<SessionId, BTreeSet<Partition>>,
    settling: Vec<Settling>,
    /// The last W before the last `neg` sighting that a session of each relay handed over (`Stage::hand`): an epoch with a
    /// higher one has it, or came after it.
    handed: HashMap<RelayId, i64>,
}

impl HubState {
    /// The oldest of `parked` that `of` holds for leaves, but none that a session goes on with; `false`: there is none.
    fn leaves(&mut self, of: impl Fn(&Parked) -> bool) -> bool {
        let at = self.parked.iter().position(|p| p.next.is_none() && of(p));
        let Some(p) = at.map(|at| self.parked.remove(at)) else {
            return false;
        };
        self.gone.push((p.relay, p.revisit));
        true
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
            months: Arc::default(),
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

    /// The runner started `session`: its reports go to the runner from now on.
    pub(super) fn run(&self, session: SessionId) {
        let mut s = self.state();
        s.sessions.insert(session);
        s.queued.insert(session);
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

    /// What a session of `relay` left, of a revisit or of history, with what the hub holds of its spot checks. All of
    /// them together stay in their room (`Account::most_parked`): the oldest leaves.
    fn park(
        &self,
        (relay, revisit): (RelayId, bool),
        (session, started_ms): (SessionId, i64),
        (claims, charge): (Claims, Charge),
    ) {
        let mut s = self.state();
        if s.closed {
            return;
        }
        let parked = Parked {
            relay,
            revisit,
            since: None,
            next: None,
            claims,
            charge,
            started_ms,
            unproved: s.unproved.remove(&session),
            sampled: s.sampled.remove(&session),
            holes: s.holes.remove(&session),
            proved: s.proved.remove(&session),
        };
        s.parked.push(parked);
        let most = self.account.most_parked();
        while s.parked.iter().map(|p| p.charge.bytes()).sum::<u64>() > most && s.leaves(|_| true) {}
    }

    /// `session` of `relay` opens: what the last one of its kind left is its own when it `resumes`, else it goes.
    fn unpark(
        &self,
        (relay, revisit): (RelayId, bool),
        session: SessionId,
        resumes: bool,
    ) -> Option<(Claims, Charge, i64)> {
        let mut s = self.state();
        let of = |p: &Parked| (p.relay, p.revisit) == (relay, revisit);
        let at = s.parked.iter().position(of)?;
        let parked = s.parked.remove(at);
        if !resumes {
            return None;
        }
        s.unproved.extend(parked.unproved.map(|top| (session, top)));
        s.sampled.extend(parked.sampled.map(|ids| (session, ids)));
        s.holes.extend(parked.holes.map(|months| (session, months)));
        s.proved.extend(parked.proved.map(|p| (session, p)));
        Some((parked.claims, parked.charge, parked.started_ms))
    }

    /// The runner gives `session` to the actor of `relay`: what the last one of its kind left stays for it. Returns
    /// those that left, which the actors must hear of before it.
    pub(super) fn goes_on(
        &self,
        relay: RelayId,
        revisit: bool,
        session: SessionId,
    ) -> Vec<(RelayId, bool)> {
        let mut s = self.state();
        let mut parked = s.parked.iter_mut();
        if let Some(p) = parked.find(|p| (p.relay, p.revisit) == (relay, revisit)) {
            p.next = Some(session);
        }
        std::mem::take(&mut s.gone)
    }

    /// The step of the plan at `now`: what a session left leaves when its relay is none that `stays`, and `PARKED` after
    /// the last step at which it was `paused`. Returns as `goes_on`.
    pub(super) fn expire(
        &self,
        now: SystemTime,
        stays: impl Fn(RelayId) -> bool,
        paused: impl Fn(RelayId) -> bool,
    ) -> Vec<(RelayId, bool)> {
        let mut s = self.state();
        for p in &mut s.parked {
            if p.since.is_none() || paused(p.relay) {
                p.since = Some(now);
            }
        }
        let over = |p: &Parked| {
            let waited = p.since.and_then(|at| now.duration_since(at).ok());
            waited.is_some_and(|w| w >= PARKED) || !stays(p.relay)
        };
        while s.leaves(over) {}
        std::mem::take(&mut s.gone)
    }

    /// A session of `relay` that takes `bytes` at its start wants to start: a relay that waits stops no other one, so what
    /// the sessions of the others left makes room for it, the oldest first. `back` comes back by itself soon. Nothing
    /// leaves when that is not enough.
    pub(super) fn make_room(&self, relay: RelayId, bytes: u64, back: u64) {
        let mut s = self.state();
        let lacks = || {
            let lacks = self.account.lacks(Lists::Neg, bytes);
            lacks.saturating_sub(back)
        };
        let other = |p: &Parked| p.relay != relay;
        let others = s.parked.iter().filter(|p| p.next.is_none() && other(p));
        if others.map(|p| p.charge.bytes()).sum::<u64>() < lacks() {
            return;
        }
        while lacks() > 0 && s.leaves(other) {}
    }

    /// The actor of `relay` is gone, and with it the place where its sessions stopped.
    pub(super) fn forget(&self, relay: RelayId) {
        self.state().parked.retain(|p| p.relay != relay);
    }

    /// The ids that wait for a body in what the sessions of each relay left, and since when.
    fn waiting(&self) -> Vec<(RelayId, usize, i64)> {
        let s = self.state();
        let of = s.parked.iter().filter_map(|p| {
            let piece = p.claims.piece.as_ref()?;
            Some((p.relay, piece.len(), piece.since_ms))
        });
        of.collect()
    }

    /// `session` asks one relay for the bodies of a refetch: ids that the store holds at a lower level
    /// (docs/spec/collect.md#refetch).
    pub(super) fn refetch(&self, session: SessionId) {
        let mut s = self.state();
        s.sessions.insert(session);
        s.refetches.insert(session);
    }

    pub(super) fn refetches(&self, session: SessionId) -> bool {
        self.state().refetches.contains(&session)
    }

    /// The ids of a refetch whose body is in an acknowledged epoch, or that the record has no body of: their rows go.
    pub(super) fn take_stored(&self) -> Vec<EventId> {
        std::mem::take(&mut self.state().stored)
    }

    /// The runner gives the final row of `session` to the stage itself.
    pub(super) fn end(&self, session: SessionId) {
        let mut s = self.state();
        s.sessions.remove(&session);
        s.queued.remove(&session);
        s.holes.remove(&session);
        // It never opened.
        for p in s.parked.iter_mut().filter(|p| p.next == Some(session)) {
            p.next = None;
        }
    }

    /// The runner has ended: the reports go the usual way.
    pub(super) fn close(&self) {
        let mut s = self.state();
        s.closed = true;
        s.parked.clear();
    }

    /// Gives `t` to the runner when it runs `session`: else nobody waits for it.
    fn give(&self, session: SessionId, t: Toward) {
        let s = self.state();
        if !s.closed && s.sessions.contains(&session) {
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

    /// The last `neg` sighting of a session of `relay` went to the chain after the W `w_ms`.
    fn handed(&self, relay: RelayId, w_ms: i64) {
        self.state().handed.insert(relay, w_ms);
    }

    /// The key of the order of the samples of deletion requests, for the read of what came before this process.
    pub(super) fn request_seed(&self) -> u64 {
        self.state().requests.seed()
    }

    /// The months of which each relay gave an id: what a read of its sightings can find.
    pub(super) fn months(&self) -> &Months {
        &self.months
    }

    /// The deletion requests that the record had before this process (`Requests::before`).
    pub(super) fn requests_before(&self, before: GivenBefore, most: usize, at: (i64, i64)) {
        self.state().requests.before(before, most, at);
    }

    /// `relay` gave the deletion request `given` (`Requests::gave`).
    pub(super) fn gave(&self, relay: RelayId, given: Given, names_none: bool) {
        self.state().requests.gave(relay, given, names_none);
    }

    /// The deletion requests of `relay` up to `to_ms` whose targets no session asked (`Requests::due`).
    pub(super) fn requests_due(
        &self,
        relay: RelayId,
        to_ms: i64,
    ) -> Option<(i64, Vec<(u64, EventId)>)> {
        self.state().requests.due(relay, to_ms)
    }

    /// `session` asked the targets of the deletion requests of `relay` up to `to_ms`, or there are none.
    pub(super) fn targeted(&self, session: SessionId, relay: RelayId, to_ms: i64) {
        let mut s = self.state();
        s.requests.asked(relay, to_ms);
        if s.sessions.contains(&session) {
            s.targeted.insert(session, to_ms);
        }
    }

    /// Up to which arrival `session`, which ends, asked the targets that were due, or had none to ask.
    fn take_targeted(&self, session: SessionId) -> Option<i64> {
        self.state().targeted.remove(&session)
    }

    /// What `came` of the targets that `relay` was asked for.
    fn answered(&self, relay: RelayId, came: &[CheckedId]) {
        let told = came.iter().filter(|c| c.outcome != IdOutcome::NotCheckable);
        let told = told.map(|c| (c.asked_ms, c.id, c.outcome == IdOutcome::Served));
        let mut s = self.state();
        let answers = s.answered.entry(relay).or_default();
        answers.extend(told);
        let newest = answers.iter().map(|a| a.0).max().unwrap_or(0);
        answers.retain(|(at, ..)| newest.saturating_sub(*at) < ANSWERED_MS);
    }

    /// Corrects `served`, the targets that `relay` served by id as the record says, by its answers that the record can
    /// lack: their rows wait for the end of the session and for its epoch, and the next session starts at once.
    pub(super) fn serves(&self, relay: RelayId, served: &mut HashSet<EventId>) {
        for (_, id, is_served) in self.state().answered.get(&relay).into_iter().flatten() {
            if *is_served {
                served.insert(*id);
            } else {
                served.remove(id);
            }
        }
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

    /// The samples of the audit `session` passed, with this reconciliation.
    pub(super) fn audited(&self, session: SessionId, audited: Audited) {
        self.state().audited.insert(session, audited);
    }

    /// The reconciliation of the audit `session`, once.
    pub(super) fn take_audited(&self, session: SessionId) -> Option<Audited> {
        self.state().audited.remove(&session)
    }

    /// Takes out of the end `e` of a session what `unproved` said of it: only what the session read above that top counts,
    /// so of a NIP-77 session nothing, and it is not `ok`, nor `refused_size` for sets that it read. `false`: it said
    /// nothing.
    pub(super) fn cut_unproved(&self, e: &mut SessionEnd) -> bool {
        let Some(top) = self.state().unproved.remove(&e.session) else {
            return false;
        };
        if e.takes_back(top) && matches!(e.status, Status::Ok | Status::RefusedSize) {
            e.status = Status::Interrupted;
        }
        true
    }

    /// The end that the actor reported: `None` when it went to the runner, else the end to write. It is sent under the
    /// lock, so every end of a runner that is not closed is in its channel when `close` returns (`Runner::run`). With
    /// it the session that asks the window again after an `AUTH` is one of the runner, before its actor opens it.
    fn ended(&self, mut e: SessionEnd, unserved: bool) -> Option<SessionEnd> {
        let mut s = self.state();
        if !s.sessions.contains(&e.session) {
            return Some(e);
        }
        if !s.closed {
            if let Some(Retry::Auth(next)) = e.retry {
                s.sessions.insert(next);
                s.queued.insert(next);
            }
            let end = Box::new(e);
            match self.tx.send(Toward::End { end, unserved }) {
                Ok(()) => return None,
                Err(back) => {
                    let Toward::End { end, .. } = back.0 else {
                        return None;
                    };
                    e = *end;
                }
            }
        }
        s.sessions.remove(&e.session);
        drop(s);
        self.cut_unproved(&mut e);
        Some(interrupted(e))
    }
}

/// The end of a session that the runner takes no more, as it has ended. A NIP-77 one covers nothing: its actor can have got
/// no ids for its samples, and nobody reads what an audit finds gone.
fn interrupted(mut e: SessionEnd) -> SessionEnd {
    if e.method == Method::Neg && (e.takes_back(e.window.t_to) || e.status == Status::Ok) {
        e.status = Status::Interrupted;
    }
    e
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

fn count(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// What the stage needs beside its channels.
pub(super) struct Admission {
    pub(super) read: Read,
    pub(super) listed: Listed,
    pub(super) metrics: AdmitMetrics,
    /// The copies that wait for a known read, that in flight included: `fallback::BATCH` in the role.
    pub(super) queue_max: usize,
    pub(super) map: SharedMap,
    /// The seen-on-no-other share of each relay (docs/spec/flow.md#seen-on-no-other).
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
/// read of the history runner would hold every copy of history, and its bytes with it.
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
    let listed: Listed = Arc::new(move |window, ids: Vec<EventId>| {
        let store = Arc::clone(&of_listed);
        Box::pin(async move {
            let known = || known::known_ids(&store, provenance, window, &ids);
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
/// known read and the line of the need lists, sets W to the end of the last session, and closes the rows of the chain,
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
    let mut list: Option<Listing> = None;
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
        if list.is_none() {
            list = s.next_list();
        }
        if !open && read.is_none() && list.is_none() && s.handing.is_empty() {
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
            (of, found) = async { match list.as_mut() { Some(l) => l.await, None => std::future::pending().await } },
                if list.is_some() => {
                list = None;
                s.listed(of, found);
                Ok(())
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
            // Before what history reports: it gives memory back.
            () = rows.room(Lane::Bulk), if !s.handing.is_empty() => s.hand().await,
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
    // session, and every session closes at W or before (docs/spec/collect.md#live, "Clean stop of collect").
    // The `live` row of each bucket in progress: every actor reported its own at its end.
    let last = s.last_end_ms;
    let rest = s.evidence.as_mut().map(Evidence::rest);
    if s.checks(rest).await.is_ok() {
        let _ = s.advance(last).await;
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

/// A `Report::Need` in the line: its known read tells which of its ids have a body, then the stage takes the piece
/// (`Stage::need`).
struct NeedList {
    session: SessionId,
    window: Window,
    remote_ids: u64,
    local: u64,
    shared: Option<u64>,
    ids: Vec<EventId>,
    /// The most ids without a body for which the session takes the piece.
    most: u64,
    /// The room of the ids in the share of the lists, until the stage has taken them.
    _room: ListPermit,
    reply: oneshot::Sender<Took>,
}

/// The known read of a list, with the list.
type Listing = Pin<Box<dyn Future<Output = (NeedList, Vec<KnownId>)> + Send>>;

/// A copy that waits for a known read, with the permit of its bytes.
struct Pending {
    copy: Admitted,
    permit: Permit,
    /// A refetch asked it: the key read says whether it makes the stored row richer (`Stage::raise`).
    refetch: bool,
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
    /// A copy of live, or of a recovery, of an id that the map lacks: no read, and the chain asks the record.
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
    /// The stream of its rows. History: the session is of the runner, a walk, a NIP-77 session (its bodies are `req`
    /// copies of it) or a refetch. Known when the stage meets it first: the runner can end it before its last copies
    /// come, or their answers (`Hub::end`).
    stream: Stream,
    /// Its row is open. Else a body of a refetch made this entry, which has no row.
    opened: bool,
    access: Access,
    asked: Asked,
    /// The row at open of a history session that asked its relay nothing yet (`Report::Asked`).
    row: Option<SessionRow>,
    /// The start of the session, or of the first one whose pieces it goes on with: what its relay got since can lack in
    /// their lists (`Stretch::settled`).
    started_ms: i64,
    /// Copies of the session that wait for the known read: its final row waits for them.
    pending: u32,
    /// Copies that the actor admitted and the filter did not ask for.
    out_of_filter: u32,
    /// The other copies so far: `found` of its final row (`Board::found`).
    found: u64,
    /// What a NIP-77 session holds until its end: its `neg` sightings, its open piece, its have sample. `None` for any
    /// other session.
    claims: Option<Claims>,
    /// A walk of the runner: the `created_at` and the hash (`Stage::seeds`) of the id of each copy it returned since
    /// its last spot check, at most the pages between two checks (`net::walk::CHECK_EVERY`). `None` for any other
    /// session.
    walked: Option<Vec<(u64, u64)>>,
    /// The `neg` sightings of a session whose samples passed, on their way to the writer: its final row waits for the last
    /// of them (`Stage::hand`).
    handing: Option<Handing>,
    /// What `claims`, `handing`, `walked` and `samples` take in RAM, but for the part of `walked` that the runner charged at
    /// the start (`memory::WALK`).
    charge: Charge,
    /// The rows of its spot checks, which go out with its final row (docs/spec/data.md#samples).
    samples: Vec<SampleRow>,
    /// What it proves of the ids that its relay gave before, which goes out with its final row too.
    proved: Option<Proved>,
}

/// The ids whose relay announced them at `recv_ms`, with the access of the session then.
struct Handing {
    ids: Vec<KnownId>,
    access: Access,
    recv_ms: i64,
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
            found: 0,
            claims: None,
            walked: None,
            handing: None,
            charge: Charge::default(),
            samples: Vec::new(),
            proved: None,
        }
    }

    /// Its charge follows its lists.
    fn weigh(&mut self) {
        let walked = self.walked.as_ref().map_or(0, Vec::capacity);
        // The runner charged the first ids at the start of the session.
        let claims = self.claims.as_ref().map_or(0, Claims::bytes);
        let bytes = |n: usize, each: u64| u64::try_from(n).unwrap_or(u64::MAX).saturating_mul(each);
        let handing = self.handing.as_ref().map_or(0, |h| h.ids.len());
        self.charge.set(
            bytes(walked, memory::WALKED)
                .saturating_sub(memory::WALK)
                .saturating_add(claims.saturating_sub(memory::FIRST))
                .saturating_add(bytes(handing, memory::ANNOUNCED))
                .saturating_add(bytes(self.samples.capacity(), memory::SAMPLE)),
        );
    }

    /// What this session claims of `window` at a spot check.
    fn stretch(&self, window: Window, saturated: Vec<u64>, named: Named) -> Stretch {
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
    /// The sessions whose `Open::handing` has ids, in the order of their ends.
    handing: VecDeque<SessionId>,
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
    /// The need lists that wait for their known read.
    lists: VecDeque<NeedList>,
    /// The ids that the sessions ask now, with the number of those.
    flies: HashMap<EventId, u32>,
    excuses: Excuses,
    /// The relays whose last session of history, revisit or audit left too many ids unserved (`Toward::End`).
    warned: HashSet<(RelayId, Option<Note>)>,
    /// Of each relay the first event since the last one that `Board::gave` took, with its receive time (`given`).
    gives: HashMap<RelayId, (u64, i64)>,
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
            handing: VecDeque::new(),
            last_end_ms: 0,
            map: admission.map,
            tags: BTreeMap::new(),
            cold: admission.cold,
            read: admission.read,
            listed: admission.listed,
            lists: VecDeque::new(),
            flies: HashMap::new(),
            excuses: Excuses::default(),
            warned: HashSet::new(),
            gives: HashMap::new(),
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

    async fn take(&mut self, r: Report) -> Result<(), Closed> {
        match r {
            // Its own, which the loop takes from the channel (`stage`).
            Report::Mark { .. } => Ok(()),
            Report::Copy { copy, permit } => self.copy(copy, permit).await,
            Report::Skipped(k) => {
                self.skipped(&k);
                Ok(())
            }
            Report::Need {
                session,
                window,
                remote_ids,
                local,
                shared,
                ids,
                most,
                room,
                reply,
            } => {
                self.lists.push_back(NeedList {
                    session,
                    window,
                    remote_ids,
                    local,
                    shared,
                    ids,
                    most,
                    _room: room,
                    reply,
                });
                Ok(())
            }
            Report::Bodies {
                session,
                asked,
                compared,
                reply,
            } => {
                self.bodies(session, asked, compared, reply);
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
                // The verdicts of a refetch, once each: the metric, and the day of the relay that served them.
                self.count_rejects(&rejected);
                self.board.rejected(relay, self.clock.now_ms(), &rejected);
                // No final row ends the entry that its copies made (`copy`).
                self.sessions.remove(&session);
                let t = Toward::Fetched {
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
                saturated,
                reply,
            } => {
                // An actor opens each session before it reports on it; a dropped reply gives the actor no ids.
                let hub = self.hub.clone();
                if let Some(open) = self.sessions.get_mut(&session)
                    && let Some(claims) = open.claims.as_mut()
                {
                    let (sampled, have, named) = claims.samples(window, &saturated);
                    let check = SpotCheck {
                        session,
                        relay: open.relay,
                        access: open.access,
                        stretch: open.stretch(window, saturated, named),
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
                // The next spot check takes the ids out again, and a walk of joined kinds has none.
                if o.method == Method::Req && runner && open.asked.note != Some(Note::Joined) {
                    open.walked = Some(Vec::new());
                }
                if o.method == Method::Neg {
                    let kinds = open.asked.kinds.clone();
                    let is_audit = open.asked.note == Some(Note::Audit);
                    let of = (o.relay, open.asked.note.is_some());
                    let hub = self.hub.as_ref();
                    let left = hub.filter(|_| !is_audit);
                    open.claims = match left.and_then(|h| h.unpark(of, o.session, o.resumes)) {
                        Some((claims, charge, started_ms)) => {
                            open.charge = charge;
                            open.started_ms = open.started_ms.min(started_ms);
                            Some(claims)
                        }
                        // With no claims its first report ends it: the ids of its piece are not here.
                        None if o.resumes => None,
                        None => {
                            let mut claims = Claims::new(seed, self.seeds.clone(), kinds.clone());
                            if let Some(hub) = hub.filter(|_| is_audit) {
                                let charge = hub.account().charge(Lists::Neg);
                                claims.audited = Some(Audited::new(charge, kinds));
                            }
                            Some(claims)
                        }
                    };
                    open.weigh();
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
                let unserved = e.method == Method::Neg && self.ended(&mut e);
                // A history session of the runner: it writes the final row.
                let e = match &self.hub {
                    Some(hub) => match hub.ended(e, unserved) {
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
    /// read: it goes to the chain as `Seen::Unsure`, which asks the record before the bodies of its epoch. A copy of history
    /// waits for the known read.
    async fn copy(&mut self, copy: Admitted, permit: Permit) -> Result<(), Closed> {
        let now = self.clock.now_ms();
        let session = copy.session();
        // Each session that an actor opens has its entry before its first copy: with no entry this is a body of a
        // refetch (`Open::opened`).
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
        open.found += 1;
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
        // A body of the open piece: the relay holds the event.
        if let Some(claims) = open.claims.as_mut().filter(|c| c.piece.is_some())
            && let Some(audited) = &mut claims.audited
        {
            audited.needs(copy.event().kind, copy.event().created_at);
        }
        if copy.method() == Method::Live {
            self.tally.live(copy.recv_ms());
        }
        // The probe asks no id behind a login and none of a restricted kind; the clock of an event can be ahead.
        let (kind, at, recv_ms) = (copy.event().kind, copy.event().created_at, copy.recv_ms());
        if self.provenance
            && copy.access() == Access::Anon
            && !RESTRICTED.contains(&kind)
            && i128::from(at) * 1_000 <= i128::from(recv_ms)
        {
            let relay = copy.relay();
            self.gives.entry(relay).or_insert((at, recv_ms));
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
    /// need split of a NIP-77 session counts it as present (docs/spec/collect.md#skipped-id). Its permit drops here.
    fn skipped(&mut self, k: &Skipped) {
        if write_map(&self.map).skip(&k.event)
            && let Some(hub) = self.hub.as_ref().filter(|h| h.refetches(k.session))
        {
            hub.state().stored.push(k.event.id);
        }
    }

    /// The need list of a piece of a NIP-77 session (docs/spec/collect.md#nip77, "Pieces"). The stage takes it whole or
    /// not at all: each id whose body is stored or in an open epoch, by the map or in `found`, is a `KnownId` that the
    /// session holds; a skipped id is present and gets nothing; every other id waits for its body in the piece. With
    /// more of those than the memory of history has room for, or than the session wants, the piece is not taken, and
    /// nothing of it stays. `None`: no session of that name.
    ///
    /// A second list of the open piece says which of its ids the relay lists now (`Next::Again`).
    fn need(&mut self, list: &mut NeedList, found: Vec<KnownId>) -> Option<Took> {
        let NeedList {
            session,
            window,
            most,
            local,
            shared,
            ..
        } = *list;
        let now = self.clock.now_ms();
        let room = self
            .hub
            .as_ref()
            .map_or(u64::MAX, |h| h.account().of_piece());
        let hub = self.hub.as_ref();
        let open = self.sessions.get_mut(&session)?;
        let claims = open.claims.as_mut()?;
        let mut ids = std::mem::take(&mut list.ids);
        let named = ids.len();
        // A relay can name an id twice in one list too.
        ids.sort_unstable();
        ids.dedup();
        let again = claims.piece.as_ref().is_some_and(|p| p.window == window);
        if again {
            if let Some(piece) = claims.piece.as_mut() {
                piece.listed_again(&mut ids);
            }
            claims.not_asked(&mut ids);
        }
        let twice = count(named - ids.len());
        let (mut known, mut wait, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
        {
            let map = read_map(&self.map);
            let found: HashMap<EventId, KnownId> = found.into_iter().map(|k| (k.id(), k)).collect();
            for id in ids {
                match map.known_id(&id).or_else(|| found.get(&id).copied()) {
                    Some(k) => known.push(k),
                    None => match map.skipped(&id) {
                        Some(created_at) => skipped.push(created_at),
                        None => wait.push(id),
                    },
                }
            }
        }
        let wanted = count(wait.len());
        // A second is not cut for the ids that are here: pages would bring them all again.
        let fits = window.t_to.saturating_sub(window.t_from) <= 1
            || hub.is_none_or(|h| h.account().has_room(count(known.len())));
        let taken = again || (fits && wanted <= room.min(most));
        if again {
            if let Some(piece) = claims.piece.as_mut() {
                piece.add(wait);
            }
        } else if taken {
            let outside = known.iter().filter(|k| !window.contains(k.created_at()));
            let outside = count(outside.count());
            for k in &known {
                // The relay holds the body: a `neg` copy for the seen-on-no-other share.
                self.shares
                    .copy(open.relay, &k.id(), Method::Neg, None, now);
            }
            let here: Vec<u64> = known
                .iter()
                .map(KnownId::created_at)
                .chain(skipped)
                .collect();
            claims.need(known, outside > 0);
            // The set of the relay in the piece counts each id once: not a known id outside the piece of its
            // `created_at`.
            let remote = list
                .remote_ids
                .saturating_sub(twice)
                .saturating_sub(outside);
            claims.tally.remote(remote);
            let mut piece = Piece::new(window, remote, wait, now);
            here.into_iter().for_each(|at| piece.here(at));
            claims.piece = Some(piece);
            if let Some(audited) = &mut claims.audited {
                audited.compares(window.t_from, local);
                shared.into_iter().for_each(|at| audited.holds(at));
            }
        }
        let full = hub.is_some_and(|h| h.account().is_full(claims.bytes()));
        open.weigh();
        Some(Took {
            taken,
            wanted,
            room,
            full,
        })
    }

    /// The known read of the next need list, of its ids that the map cannot tell. The caller has none in flight.
    fn next_list(&mut self) -> Option<Listing> {
        let list = self.lists.pop_front()?;
        let left = {
            let map = read_map(&self.map);
            let told = |id: &EventId| map.known_id(id).is_some() || map.skipped(id).is_some();
            list.ids.iter().filter(|id| !told(id)).copied().collect()
        };
        self.listing = Some(self.tag());
        let read = (self.listed)(list.window, left);
        Some(Box::pin(async move { (list, read.await) }))
    }

    /// The answer of the known read of `list`.
    fn listed(&mut self, mut list: NeedList, found: Vec<KnownId>) {
        self.listing = None;
        // A dropped reply ends the session `interrupted`: one that the stage does not know.
        if let Some(took) = self.need(&mut list, found) {
            let _ = list.reply.send(took);
        }
    }

    /// What came of the ids that `session` asked its relay, and what it does next with its piece
    /// (docs/spec/collect.md#nip77, "Bodies"). The copies of the bodies came before this. A dropped reply ends the
    /// session: one whose ids are not here.
    fn bodies(
        &mut self,
        session: SessionId,
        asked: Option<Missed>,
        compared: bool,
        reply: oneshot::Sender<Next>,
    ) {
        let now = self.clock.now_ms();
        let Some(open) = self.sessions.get_mut(&session) else {
            return;
        };
        let Some(claims) = open.claims.as_mut() else {
            return;
        };
        let Some(piece) = claims.piece.as_mut() else {
            // It is done: the actor lost the answer that said so. With no word of its oldest id the question for the proof
            // goes up to the top of the piece, which can cost its pages.
            let _ = reply.send(Next::Done(None));
            return;
        };
        if let Some(Missed { missed, unsent }) = asked {
            landed(&mut self.flies, piece.given());
            let came = piece.came(&missed, &unsent);
            self.tally.fetched(now, count(came.served));
            if let Some(url) = self.board.url(open.relay) {
                for id in &came.unserved {
                    self.excuses.failed(url.host(), id);
                }
            }
        }
        // The end of the session comes next.
        if reply.is_closed() {
            open.weigh();
            return;
        }
        let (relay, window) = (open.relay, piece.window);
        let (mut known, mut outside) = (Vec::new(), false);
        let ids = {
            let map = read_map(&self.map);
            let flies = &self.flies;
            piece.next(
                |id| match map.skipped(id) {
                    Some(created_at) => Knows::Skipped(created_at),
                    None if map.known_id(id).is_some() => Knows::Body,
                    None if flies.contains_key(id) => Knows::Flies,
                    None => Knows::Nothing,
                },
                |id| {
                    if let Some(k) = map.known_id(&id) {
                        outside |= !window.contains(k.created_at());
                        known.push(k);
                    }
                },
            )
        };
        known.iter().for_each(|k| piece.here(k.created_at()));
        let next = if !ids.is_empty() {
            Next::Ask(ids.clone())
        } else if !compared && piece.suspect() {
            Next::Again
        } else {
            Next::Done(piece.oldest())
        };
        let done = matches!(next, Next::Done(_));
        if reply.send(next).is_err() {
            piece.back();
        } else if done {
            if let Some(piece) = claims.piece.take() {
                claims.tally.unserved(piece.unserved());
            }
        } else {
            for id in &ids {
                *self.flies.entry(*id).or_default() += 1;
            }
            claims.asks(&ids);
        }
        for k in &known {
            self.shares.copy(relay, &k.id(), Method::Neg, None, now);
        }
        claims.need(known, outside);
        open.weigh();
    }

    /// The spot check of a stretch of `session`, with the ids that its walk returned in it. Those of the seconds
    /// below it stay: the second at the bottom of a stretch is asked again by the next page, whose copies of it are not
    /// new (`net::walk::Fate::Seen`), so it is part of the next stretch. An actor opens each session before it reports
    /// on it.
    fn spot_check(
        &mut self,
        session: SessionId,
        window: Window,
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
                    let too_many = claims.tally.known(known, asked, failed);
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

    /// What `came` of the targets that `session` asked: one row each, and no claim of the session. The relay holds one that
    /// it served, also when the record says that it lost it; one that its lists leave out and that it did not serve is gone.
    fn targets(&mut self, session: SessionId, came: &[CheckedId]) {
        let Some(hub) = &self.hub else {
            return;
        };
        let (Some(targets), Some(open)) =
            (hub.take_targets(session), self.sessions.get_mut(&session))
        else {
            return;
        };
        let rows = targets.sampled.rows(open.relay, session, came);
        let of = |outcome, ids: &HashSet<EventId>| -> Vec<(u64, EventId)> {
            let of = rows.iter().filter(|r| r.outcome == outcome);
            let of = of.filter(|r| ids.contains(&r.id));
            of.map(|r| (r.created_at, r.id)).collect()
        };
        let back = of(SampleOutcome::Served, &targets.lost);
        let gone = of(SampleOutcome::NotServed, &targets.missed);
        let audited = open.claims.as_mut().and_then(|c| c.audited.as_mut());
        let is_gone = audited.is_some_and(|audited| audited.targets(&targets, came));
        // The row of one that is back goes with an end that proves it (`Proved::stands`): after another the next session asks
        // them again.
        let (now, once_ok) = match back.is_empty() {
            true => (targets.to_ms, None),
            false => (None, targets.to_ms),
        };
        hub.proves(session, |p| {
            p.asked_to_ms = once_ok.or(p.asked_to_ms);
            p.back.extend(back);
            p.gone.extend(gone);
            p.checked |= is_gone;
        });
        open.samples.extend(rows);
        open.weigh();
        hub.answered(open.relay, came);
        if let Some(to_ms) = now {
            hub.targeted(session, open.relay, to_ms);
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

    /// The end of a NIP-77 session as its actor reported it. A session that a pause, credit 0 or a lost connection
    /// stopped leaves what it holds to the next one (`Hub::park`); its row says nothing of the set of the relay, which
    /// that one tells. Any other hands its `neg` sightings to the writer before its final row, so in the epoch of that
    /// row or an earlier one, when its samples passed (`hand`).
    ///
    /// An `ok` end is judged by its unserved ids first (docs/spec/collect.md#nip77, "Unserved ids"): too many of them
    /// end it `interrupted` the first time, which this returns, and `violation` the next. Then one that did not reach
    /// the end of its window becomes `no_credit`, with its stretch.
    fn ended(&mut self, e: &mut SessionEnd) -> bool {
        let Some(open) = self.sessions.get_mut(&e.session) else {
            return false;
        };
        // Its second end, from the runner, finds none.
        let Some(mut claims) = open.claims.take() else {
            return false;
        };
        if let Some(piece) = &claims.piece {
            landed(&mut self.flies, piece.given());
        }
        if e.parked
            && let Some(hub) = &self.hub
        {
            if let Some(piece) = claims.piece.as_mut() {
                piece.back();
            }
            let mut charge = std::mem::take(&mut open.charge);
            charge.set(claims.bytes());
            open.charge = hub.account().charge(Lists::Neg);
            open.weigh();
            let of = (e.session, open.started_ms);
            hub.park((e.relay, open.asked.note.is_some()), of, (claims, charge));
            e.remote_ids = 0;
            return false;
        }
        // The ids of a check still held here: the actor got them, and no request of it went out.
        if self
            .hub
            .as_ref()
            .and_then(|h| h.take_sampled(e.session))
            .is_some()
        {
            claims.answered();
        }
        // Its targets had no answer.
        if let Some(audited) = &mut claims.audited
            && let Some(targets) = self.hub.as_ref().and_then(|h| h.take_targets(e.session))
        {
            audited.targets(&targets, &[]);
        }
        let url = self.board.url(e.relay);
        let host = url.as_ref().map_or("", |u| u.host());
        // No entry is made here: a session that asked nothing has no final row to take it.
        if let Some(hub) = &self.hub
            && let Some(p) = hub.state().proved.get_mut(&e.session)
        {
            claims.tally.served(&mut p.back);
        }
        let end = {
            let map = read_map(&self.map);
            let excused =
                |id: &EventId| map.known_id(id).is_none() && self.excuses.elsewhere(host, id);
            std::mem::take(&mut claims.tally).end(excused)
        };
        self.metrics.unserved_ids.inc_by(end.missing);
        e.remote_ids = end.remote_ids;
        e.missing = end.missing;
        e.unserved = end.unserved;
        let (mut first, mut passed) = (false, false);
        if e.status == Status::Ok {
            if end.too_many {
                first = self.warned.insert((e.relay, open.asked.note));
                e.status = match first {
                    true => Status::Interrupted,
                    false => Status::Violation,
                };
            } else {
                passed = true;
                if !e.window.is_empty() {
                    self.warned.remove(&(e.relay, open.asked.note));
                }
                if e.window.is_empty() && e.asked_from < e.window.t_to {
                    // Nothing shows that its set is whole, so it covers nothing; what the relay served and listed stays.
                    e.status = Status::RefusedSize;
                } else if e.window.t_from > e.asked_from {
                    e.status = Status::NoCredit;
                }
            }
        }
        if !passed && e.status != Status::NoCredit {
            e.takes_back(e.window.t_to);
        }
        let (ids, audited) = claims.ends(passed.then_some(e.window));
        if !ids.is_empty() {
            open.handing = Some(Handing {
                ids,
                access: e.access,
                recv_ms: e.ended_ms,
            });
            self.handing.push_back(e.session);
        }
        open.weigh();
        if let (Some(hub), Some(audited)) = (&self.hub, audited) {
            hub.audited(e.session, audited);
        }
        first
    }

    /// Gives the writer the next `PART` `neg` sightings of the first session that has some, and after its last one the
    /// final rows that waited for them. The loop calls it only when the queue of history has room, and the chain takes from
    /// that queue only what its open epoch has room for, while one epoch is in flight. So whatever number of ids the
    /// relay listed, no more of them are rows at a time than two epochs hold (docs/spec/flow.md#hand).
    async fn hand(&mut self) -> Result<(), Closed> {
        let open = self.handing.front().and_then(|s| self.sessions.get_mut(s));
        let Some((open, mut left)) = open.and_then(|o| o.handing.take().map(|left| (o, left)))
        else {
            self.handing.pop_front();
            return Ok(());
        };
        let (relay, access, recv_ms) = (open.relay, left.access, left.recv_ms);
        let part = left.ids.split_off(left.ids.len().saturating_sub(PART));
        left.ids.shrink_to_fit();
        let is_last = left.ids.is_empty();
        open.handing = (!is_last).then_some(left);
        open.weigh();
        for id in part {
            let item = Item::Announced {
                id,
                relay,
                access,
                recv_ms,
            };
            self.send(item).await?;
        }
        if is_last {
            self.handing.pop_front();
            if let Some(hub) = &self.hub {
                hub.handed(relay, self.w_ms);
            }
            self.release().await?;
        }
        Ok(())
    }

    /// The claims of the NIP-77 session `session`.
    fn claims(&mut self, session: SessionId) -> Option<&mut Claims> {
        self.sessions.get_mut(&session)?.claims.as_mut()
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
                self.send_copy(p, seen, None, By::Read).await?;
            } else {
                let seen = self.enter(&p);
                self.send_copy(p, seen, None, By::Absent).await?;
            }
        }
        self.look_again().await
    }

    /// A body that a refetch asked, with what `events` holds of its id (docs/spec/collect.md#refetch): a richer body
    /// than the stored one goes with the stored `ins`, any other gives its sighting only. An id with no stored body, as
    /// after a prune, writes nothing: only its row goes. The map gets no entry, as a refetch can ask every id of a kind.
    async fn raise(&mut self, p: Pending, stored: Option<&Stored>) -> Result<(), Closed> {
        let e = p.copy.event();
        let seen = read_map(&self.map).lookup(&e.id);
        let seen = match seen {
            // In an open epoch, when the read did not find it.
            known @ Seen::Known { .. } => known,
            _ if stored.is_some() => Seen::Known { sig8: None },
            _ => {
                if let Some(hub) = &self.hub {
                    hub.state().stored.push(p.copy.event().id);
                }
                return Ok(());
            }
        };
        let ins = stored.and_then(|s| s.raised_by(p.copy.level()));
        let refetched = Refetched {
            id: p.copy.event().id,
            relay: p.copy.relay(),
            recv_ms: p.copy.recv_ms(),
            w_ms: self.w_ms,
        };
        self.send_copy(p, seen, ins, By::Map).await?;
        if let Some(hub) = &self.hub {
            hub.state().refetched.push(refetched);
        }
        Ok(())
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
        self.send_copy(p, seen, None, by).await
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
    /// `raised`: the insert day of the poorer stored row that this body makes richer.
    async fn send_copy(
        &mut self,
        p: Pending,
        seen: Seen,
        raised: Option<u16>,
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
            Decided::Map | Decided::Read => {
                self.metrics.count("known", 1);
                if self.flies.contains_key(&p.copy.event().id) {
                    self.metrics.repeated_bytes.inc_by(p.permit.bytes());
                }
            }
            Decided::New => self.metrics.count("new", 1),
            // The chain decides it (`acknowledged`).
            Decided::Unsure => {}
        }
        // Before the copy goes: the W that covers it goes after it.
        self.tally.copy(now, p.copy.recv_ms(), how);
        let item = match (raised, seen, by) {
            (Some(ins), ..) => Item::Raised(p.copy, ins, p.permit),
            // No read checked it: the chain reads whether `events` holds its body (docs/spec/collect.md#dedupe-map).
            (None, Seen::New, By::Unchecked) => Item::Copy(p.copy, Seen::Unsure, p.permit),
            (None, ..) => Item::Copy(p.copy, seen, p.permit),
        };
        self.send(item).await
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
    /// The same rule tells the bodies that a refetch asked, which go in the lane of history: their rows in `refetch` go
    /// after it (docs/spec/collect.md#refetch).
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
            // What a session still hands over is in no epoch.
            let of = |session| Some(self.sessions.get(session)?.relay);
            let hands: HashSet<RelayId> = self.handing.iter().filter_map(of).collect();
            let mut s = hub.state();
            let HubState {
                settling, handed, ..
            } = &mut *s;
            let over = |w: &mut Settling| {
                let at_ms = handed.get(&w.relay).map_or(w.at_ms, |at| w.at_ms.max(*at));
                let is_out = !hands.contains(&w.relay) && out(&w.relay, at_ms);
                w.lane == lane && at_ms < w_ms && is_out
            };
            let settled: Vec<Settling> = settling.extract_if(.., over).collect();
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
            if lane == Lane::Bulk {
                let s = &mut *s;
                let over = |r: &mut Refetched| r.w_ms < w_ms && out(&r.relay, r.recv_ms);
                s.stored
                    .extend(s.refetched.extract_if(.., over).map(|r| r.id));
            }
        }
    }

    async fn tick(&mut self, now: i64) -> Result<(), Closed> {
        self.count_open();
        self.given(now);
        let due = self.evidence.as_mut().map(Evidence::due);
        self.checks(due).await?;
        self.advance(now - GRACE_MS).await
    }

    /// The events that came `GIVEN_AFTER_MS` ago go to the board: the record holds them, and the relay had them for more than
    /// the hour of which its probe may show nothing (docs/spec/collect.md#class, step 4).
    fn given(&mut self, now: i64) {
        let old = |_: &RelayId, (_, recv_ms): &mut (u64, i64)| *recv_ms <= now - GIVEN_AFTER_MS;
        for (relay, (created_at, _)) in self.gives.extract_if(old) {
            self.board.gave(relay, created_at);
        }
    }

    /// What the open sessions hold, by relay, for the board: their copies so far, the ids that wait for a body, and since
    /// when the oldest open piece waits.
    fn count_open(&self) {
        let mut found: HashMap<RelayId, BTreeMap<u64, u64>> = HashMap::new();
        for (id, o) in self.sessions.iter().filter(|(_, o)| o.opened) {
            found.entry(o.relay).or_default().insert(id.0, o.found);
        }
        self.board.found(found);
        let running = self.sessions.values().filter_map(|o| {
            let piece = o.claims.as_ref()?.piece.as_ref()?;
            Some((o.relay, piece.len(), piece.since_ms))
        });
        let parked = self.hub.as_ref().map(Hub::waiting).unwrap_or_default();
        let (mut ids, mut since) = (HashMap::new(), None);
        for (relay, n, at_ms) in running.chain(parked).filter(|(_, n, _)| *n > 0) {
            *ids.entry(relay).or_default() += count(n);
            since = Some(since.unwrap_or(at_ms).min(at_ms));
        }
        self.board.waiting(ids);
        self.tally.waiting_since(since);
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

    /// Sends each held final row that W covers and whose session has no copy waiting and no `neg` sighting left to hand
    /// (`hand`); one that changes the live `pos` of its relay waits behind an earlier held one that does. That wait keeps
    /// the report order of the changes: the pause limit ends a live session in the past, so a later row can have the earlier
    /// `ended` (docs/spec/flow.md#move-order). A row of history waits for the copies of the sessions of its relay before it
    /// too: it covers the pieces of those that it goes on for (`Parked`).
    async fn release(&mut self) -> Result<(), Closed> {
        // The first session of history of each relay with a copy that waits.
        let mut reading: HashMap<RelayId, SessionId> = HashMap::new();
        for (id, o) in &self.sessions {
            if o.stream == Stream::History && o.pending > 0 {
                let first = reading.entry(o.relay).or_insert(*id);
                *first = (*first).min(*id);
            }
        }
        let reads = |id: SessionId, o: &Open| match o.stream {
            Stream::History => reading.get(&o.relay).is_some_and(|first| *first <= id),
            _ => o.pending > 0,
        };
        let mut waiting = HashSet::new();
        let mut ready = Vec::new();
        for (row, pos) in std::mem::take(&mut self.held) {
            let moves = pos != Change::Keep;
            if !(moves && waiting.contains(&row.relay))
                && row.ended_ms <= self.w_ms
                && (self.sessions.get(&row.id))
                    .is_none_or(|o| o.handing.is_none() && !reads(row.id, o))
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
                    let (rows, room) = proved.rows(&row, open.started_ms);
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

    /// Sends `item`. With provenance `off` a `neg` sighting or a sample is not sent: the writer keeps no relay link of any
    /// kind, and its chain ends at such an item (docs/spec/config.md#provenance).
    async fn send(&self, item: Item) -> Result<(), Closed> {
        let given = match &item {
            Item::Copy(a, ..) | Item::Raised(a, ..) => {
                let e = a.event();
                let given = Given {
                    created_at: e.created_at,
                    id: e.id,
                    at_ms: a.recv_ms(),
                };
                let is_request = REQUESTS.contains(&e.kind.0);
                let names_none = is_request.then(|| names_none(&read_map(&self.map), e));
                Some((a.relay(), given, names_none))
            }
            Item::Announced {
                id, relay, recv_ms, ..
            } => {
                let given = Given {
                    created_at: id.created_at(),
                    id: id.id(),
                    at_ms: *recv_ms,
                };
                // Its tags are not at hand.
                let names_none = REQUESTS.contains(&id.kind().0).then_some(false);
                Some((*relay, given, names_none))
            }
            _ => None,
        };
        // Without provenance no row says which relay gave an id, and nobody asks what it did with a deleted event.
        let given = given.zip(self.hub.as_ref().filter(|_| self.provenance));
        // Before its row can be read.
        if let Some(((relay, given, _), hub)) = &given {
            hub.months()
                .given()
                .gave(*relay, given.created_at, given.at_ms);
        }
        let linked = matches!(
            item,
            Item::Announced { .. } | Item::Sample(_) | Item::Transition(_) | Item::Retention(_)
        );
        if self.provenance || !linked {
            self.chains.send(item).map_err(|_| Closed)?;
        }
        if let Some(((relay, given, Some(names_none)), hub)) = given {
            hub.gave(relay, given, names_none);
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
    /// `out_of_filter` beside the actor's own. The stage counted them in the metric already.
    fn final_row(&mut self, e: SessionEnd) -> Option<SessionRow> {
        // Targets whose request did not go out.
        let _ = self.hub.as_ref().and_then(|h| h.take_targets(e.session));
        let proved = self.hub.as_ref().and_then(|h| h.take_proved(e.session));
        let stands = Proved::stands(e.method == Method::Neg, e.status);
        let proved = proved.filter(|_| stands);
        let compared = proved.as_ref().map_or(0, |p| p.compared);
        let once_ok = proved.as_ref().and_then(|p| p.asked_to_ms);
        if let (Some(hub), Some(to_ms)) = (&self.hub, once_ok) {
            hub.targeted(e.session, e.relay, to_ms);
        }
        if let Some(open) = self.sessions.get_mut(&e.session) {
            open.proved = proved;
        }
        let open = self.sessions.get(&e.session);
        let dropped = open.map_or(0, |o| o.out_of_filter);
        let mut rejected: BTreeMap<String, u32> = e.rejected;
        if dropped > 0 {
            *rejected.entry(OUT_OF_FILTER.to_owned()).or_default() += dropped;
        }
        let missing_known = self.hub.as_ref().map(|h| h.take_missing(e.session));
        // The runner has ended the session already (`Hub::end`), so the hub has no note of the call above.
        let asked = self.hub.as_ref().and_then(|h| h.take_targeted(e.session));
        // Here and nowhere before: the last verdict decides what the session read.
        let window = |key: &str, w: Option<Window>| {
            w.map(|w| format!(r#""{key}":[{},{}]"#, w.t_from, w.t_to))
        };
        let notes = [
            window("unclaimed", e.unclaimed),
            window("cut", e.cut),
            e.read.map(|read| format!(r#""read":{read}"#)),
            // The targets of the deletion requests that came up to then were asked: a process that starts later asks the
            // others (docs/spec/collect.md#sessions, the key `targets_to`).
            asked
                .or(once_ok)
                .map(|to_ms| format!(r#""targets_to":{to_ms}"#)),
        ];
        let filter = noted(&e.filter, notes.into_iter().flatten());
        Some(SessionRow {
            id: e.session,
            relay: e.relay,
            access: e.access,
            method: session_method(e.method)?,
            filter,
            t_from: e.window.t_from,
            t_to: e.window.t_to,
            started_ms: e.started_ms,
            ended_ms: e.ended_ms,
            found: e.found.saturating_sub(u64::from(dropped)),
            // The unserved ids of a `neg` row (`Stage::ended`).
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

/// Whether the deletion request `e` names events by id alone and the map has none of them, so that asking its targets would
/// most likely ask nothing. One that names an author (kind 62) or a version (`a`) can name a stored event that the map cannot
/// tell from here.
fn names_none(map: &Recent, e: &Event) -> bool {
    let named = |name| {
        let of_name = e
            .tags
            .iter()
            .filter(move |t| t.first().is_some_and(|n| n == name));
        of_name.filter_map(|t| t.get(1))
    };
    let stored = |hex: &String| {
        let mut id = EventId([0; 32]);
        hex::decode_to_slice(hex, &mut id.0).is_ok()
            && matches!(map.lookup(&id), Seen::Known { .. })
    };
    e.kind.0 == 5 && named("a").next().is_none() && !named("e").any(stored)
}

/// `filter` with the members `notes`.
fn noted(filter: &str, notes: impl Iterator<Item = String>) -> String {
    let members = filter.strip_prefix('{').and_then(|f| f.strip_suffix('}'));
    let members = members.filter(|m| !m.is_empty()).map(str::to_owned);
    let members: Vec<String> = members.into_iter().chain(notes).collect();
    format!("{{{}}}", members.join(","))
}

/// `ids` fly no more for one session.
fn landed<'a>(flies: &mut HashMap<EventId, u32>, ids: impl Iterator<Item = &'a EventId>) {
    for id in ids {
        if let Some(n) = flies.get_mut(id) {
            *n -= 1;
            if *n == 0 {
                flies.remove(id);
            }
        }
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

/// What a session says in its `filter` that is no part of the history of its relay
/// (docs/spec/collect.md#sessions, the keys `revisit`, `audit` and `joined`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Note {
    Revisit,
    Audit,
    Joined,
}

/// The parts of a session's filter that an event matches or not (NIP-01): `since` and `until` both included, and
/// `kinds`; and its note of the kinds that collect skips. The filter is the actor's own text; a member that is absent,
/// or that this stage cannot read, asks for every event.
#[derive(Debug, Default, PartialEq, Eq)]
struct Asked {
    since: Option<u64>,
    until: Option<u64>,
    kinds: AskedKinds,
    note: Option<Note>,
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
        let is = |note: &str| f.get(note).and_then(serde_json::Value::as_bool) == Some(true);
        Asked {
            since: f.get("since").and_then(serde_json::Value::as_u64),
            until: f.get("until").and_then(serde_json::Value::as_u64),
            kinds: AskedKinds {
                asked,
                skipped: runs("skipped").unwrap_or_default(),
            },
            note: match (is("audit"), is("revisit")) {
                (true, _) => Some(Note::Audit),
                (false, true) if f.contains_key("joined") => Some(Note::Joined),
                (false, true) => Some(Note::Revisit),
                (false, false) => None,
            },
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
