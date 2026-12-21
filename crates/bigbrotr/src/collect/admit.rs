//! The admission stage (docs/spec/code.md#interfaces, `admit::stage`): the reports of the actors become the rows of
//! the chain, and the stage sets W, the receive time up to which it has sent every row that the actors read.
//!
//! Each admitted copy is checked against the filter of its session (`out_of_filter`, docs/spec/code.md#admitted),
//! then the dedupe map decides whether it brings its body (docs/spec/collect.md#dedupe-map): a known id is only a
//! sighting; an id that the map does not know waits for one batched read of the `events` key, which calls it known
//! when the body store holds it and new when not. Every verdict is counted once in `bb_bigbrotr_admitted_total`, and
//! each copy that goes to the chain once in the tally of the stage summary, with how the map decided it
//! (`stages::Decided`).
//!
//! The stage is the only writer of the map; the actors read the fingerprints of their copies from it
//! (`fingerprints`, docs/spec/collect.md#verification, step 8). The need ids of a NIP-77 session become held
//! `KnownId` values or `wanted` rows here (docs/spec/collect.md#nip77, "need").

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, SystemTime};

use bigbrotr_core::permit::Permit;
use bigbrotr_core::session::Status;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{Access, Event, EventId, Method, RelayId, SessionId};
use bigbrotr_net::actor::{Fingerprints, Report, SessionEnd, SessionOpen};
use bigbrotr_store::Store;
use bigbrotr_store::chain::{Clock, Item};
use bigbrotr_store::dedupe::fallback::{self, Found, Key};
use bigbrotr_store::dedupe::{Hold, KnownId, Map, Seen};
use bigbrotr_store::writer::{
    Ack, Change, CheckRow, CursorMove, SessionMethod, SessionRow, Stream,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::MissedTickBehavior;

use super::evidence::Evidence;
use super::flow::Shares;
use super::metrics::AdmitMetrics;
use super::rows::Board;
use super::scheduler::fetch;
use super::scheduler::unserved::{Tallies, Tally};
use super::stages::{self, Decided};

/// How often the stage tries to move W.
const WATERMARK_EVERY: Duration = Duration::from_millis(500);
/// W stays this far behind the instant at which no report waits: an actor stamps a frame, admits it (one parse, one
/// id, one signature check, well under this) and sends the copy. So a copy that is not on the channel yet has a
/// receive time after W.
const GRACE_MS: i64 = 1_000;
/// The map drops the ids that no fill rule holds any more this often (docs/spec/collect.md#dedupe-map).
const EXPIRE_EVERY_MS: i64 = 60_000;
/// A failed fallback read is sent again after this wait, doubled at each failure up to `READ_RETRY_MAX`: the
/// copies wait, as the epochs do while ClickHouse does not answer.
const READ_RETRY_FIRST: Duration = Duration::from_millis(100);
const READ_RETRY_MAX: Duration = Duration::from_secs(5);
/// The key of the copies that the filter of their session did not ask for: a count of the session rows and a result
/// of `bb_bigbrotr_admitted_total` (docs/spec/collect.md#verification).
pub(super) const OUT_OF_FILTER: &str = "out_of_filter";

/// One batched fallback read: the keys of `events` among `keys` that the body store holds. It answers once the
/// engine answered; the role's read tries again until then.
pub(super) type Read =
    Arc<dyn Fn(Vec<Key>) -> Pin<Box<dyn Future<Output = Vec<Found>> + Send>> + Send + Sync>;

type InFlight = Pin<Box<dyn Future<Output = Vec<Found>> + Send>>;

/// One write of the `wanted` rows of NIP-77 need ids that `relay` announced and whose body is not in hand. It
/// answers once PostgreSQL holds them; the role's write tries again until then.
pub(super) type Want =
    Arc<dyn Fn(RelayId, Vec<EventId>) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// One read of the relays with a `wanted` row of each of `ids`, as (id, relay) pairs. It answers once PostgreSQL
/// answered; the role's read tries again until then.
pub(super) type Announcers = Arc<
    dyn Fn(Vec<EventId>) -> Pin<Box<dyn Future<Output = Vec<(EventId, RelayId)>> + Send>>
        + Send
        + Sync,
>;

/// The dedupe map of the role. The stage is its only writer; the actors only read it, through `fingerprints`.
pub(super) type SharedMap = Arc<RwLock<Map>>;

/// The fingerprint lookup of the actors (docs/spec/collect.md#verification, step 8): the fingerprint of the verified
/// signature of an id that the map knows. It never waits: while the stage writes the map, the copy gets the full
/// check, which is always right, so no actor waits on the stage for a copy. A fingerprint read here and gone from the
/// map before the copy reaches the stage is still right: it is the fingerprint of a signature that passed the full
/// check for the same id.
pub(super) fn fingerprints(map: &SharedMap) -> Fingerprints {
    let map = Arc::clone(map);
    Arc::new(move |id| match map.try_read().ok()?.lookup(id) {
        Seen::Known { sig8 } => sig8,
        Seen::New | Seen::Unsure => None,
    })
}

/// What the stage gives the history runner of a history session that the runner named (`Hub::run`), in the order
/// of the reports of its actor.
#[derive(Debug)]
pub(super) enum Toward {
    /// The need ids of a piece that are `wanted` rows now: the stage wrote them, and gave them to the session's
    /// Tally before, so the third failure of each reaches it (`Hub::failed`).
    Needed {
        session: SessionId,
        wanted: Vec<EventId>,
    },
    Fetched {
        session: SessionId,
        relay: RelayId,
        missed: Vec<EventId>,
        unsent: Vec<EventId>,
        refused: bool,
        budget: bool,
    },
    Checkpoint {
        session: SessionId,
    },
    /// The actor ended the session: the runner writes its final row (`Hub::end`).
    End(SessionEnd),
    /// A live recovery of `relay` ended: history asks its asked window (docs/spec/collect.md#recovery-windows).
    Recovered {
        relay: RelayId,
        window: bigbrotr_core::Window,
    },
}

/// A body that came for a session of the runner: `server` served it, at `at_ms`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Body {
    pub(super) id: EventId,
    pub(super) server: RelayId,
    pub(super) at_ms: i64,
}

/// The `wanted` rows whose deletes are on the way: the sweep asks none of their bodies (`Hub::leave`).
pub(super) struct Leave {
    pub(super) relays: HashSet<RelayId>,
    pub(super) ids: HashSet<EventId>,
}

/// What the runner attaches to a final row: the stage sends it right after that row.
struct Ending {
    cursors: Vec<CursorMove>,
    bodies: Vec<Body>,
}

/// Where the stage and the history runner meet. The runner names its history sessions; the stage then gives it their
/// reports (`Toward`) in place of writing their final row, and sends what the runner attaches to a final row right
/// after that row, so a cursor never goes into an epoch before the session that proves it
/// (docs/spec/collect.md#start-stop-crash). The Tallies of the runner's NEG sessions live here, under one lock, so
/// that the stage gives a Tally its wanted ids before their `wanted` rows exist and each sighting as it hands it to
/// the chain, and the runner each third failure, in the order in which they happen (docs/spec/collect.md#nip77,
/// "Unserved ids"). Clones share the state.
#[derive(Clone)]
pub(super) struct Hub {
    tx: mpsc::UnboundedSender<Toward>,
    state: Arc<Mutex<HubState>>,
}

#[derive(Default)]
struct HubState {
    /// The runner has ended (`Hub::close`).
    closed: bool,
    /// The sessions of the sweep, one per relay (`Hub::sweep`): a body that comes on one deletes its `wanted` rows
    /// with no final row (docs/spec/collect.md#sweep).
    sweeps: HashSet<SessionId>,
    /// The bodies that came on a sweep session, went to the chain, and whose rows the stage has not deleted yet.
    swept: Vec<Body>,
    /// The deliveries (`Stage::deliver`) that took their rows and have not marked the relays of their deletes yet.
    sending: usize,
    /// The relays of the `wanted` deletes that the stage sent, each with the W it had sent before the last one: an
    /// acknowledged epoch whose W is above it holds that delete (`Stage::confirm`).
    deleting: HashMap<RelayId, i64>,
    sessions: HashSet<SessionId>,
    tallies: Tallies,
    endings: HashMap<SessionId, Ending>,
}

impl Hub {
    pub(super) fn new() -> (Hub, mpsc::UnboundedReceiver<Toward>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let hub = Hub {
            tx,
            state: Arc::default(),
        };
        (hub, rx)
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The runner started `session` of `relay`, a NEG session when `neg`: its reports go to the runner from now on,
    /// and a NEG session has its Tally.
    pub(super) fn run(&self, session: SessionId, relay: RelayId, neg: bool) {
        let mut s = self.state();
        s.sessions.insert(session);
        if neg {
            s.tallies.start(session, relay);
        }
    }

    /// `session` is the sweep session of a relay: its fetch reports go to the runner, and each body that comes on it
    /// deletes the `wanted` rows of its id with no final row (docs/spec/collect.md#sweep).
    pub(super) fn sweep(&self, session: SessionId) {
        let mut s = self.state();
        s.sessions.insert(session);
        s.sweeps.insert(session);
    }

    /// The rows that the sweep leaves now, as their deletes are on the way (docs/spec/collect.md#sweep): every row of
    /// the relays of a delete that the stage sent and no acknowledged epoch holds yet, or that a final row holds; every
    /// row of the ids of the bodies whose deletes the stage holds (a final row waits for W, or a batch of the sweep).
    /// `None` while a delivery runs: the stage has not read the announcers of its bodies yet.
    pub(super) fn leave(&self) -> Option<Leave> {
        let s = self.state();
        if s.sending > 0 {
            return None;
        }
        let mut leave = Leave {
            relays: s.deleting.keys().copied().collect(),
            ids: s.swept.iter().map(|b| b.id).collect(),
        };
        for e in s.endings.values() {
            leave.ids.extend(e.bodies.iter().map(|b| b.id));
            leave.relays.extend(
                e.cursors
                    .iter()
                    .filter(|c| !c.wanted.is_empty())
                    .map(|c| c.relay),
            );
        }
        Some(leave)
    }

    /// The runner gives the final row of `session` to the stage itself, with `cursors` and the rows of `bodies` to
    /// send after it.
    pub(super) fn end(&self, session: SessionId, cursors: Vec<CursorMove>, bodies: Vec<Body>) {
        let mut s = self.state();
        s.sessions.remove(&session);
        s.tallies.take(session);
        if !cursors.is_empty() || !bodies.is_empty() {
            s.endings.insert(session, Ending { cursors, bodies });
        }
    }

    /// The Tally of the NEG session `session`, which leaves the hub: the runner ends the session with it.
    pub(super) fn tally(&self, session: SessionId) -> Option<Tally> {
        self.state().tallies.take(session)
    }

    /// The third attempt of each of `ids` failed: it fails in every open NEG session that holds it open.
    pub(super) fn failed(&self, ids: &[EventId]) {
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
    }

    /// A live recovery of `relay` that asked `window` ended: the runner reads it before its row is acknowledged.
    fn recovered(&self, relay: RelayId, window: bigbrotr_core::Window) {
        if !self.state().closed {
            // A runner that has ended reads nothing.
            let _ = self.tx.send(Toward::Recovered { relay, window });
        }
    }

    /// The runner named `session`: a history session, a body fetch of one or a sweep session, not a session of the
    /// live socket.
    fn runs(&self, session: SessionId) -> bool {
        self.state().sessions.contains(&session)
    }

    /// Gives `t` to the runner when it runs `session`: else nobody waits for it.
    fn give(&self, session: SessionId, t: Toward) {
        let s = self.state();
        if !s.closed && s.sessions.contains(&session) {
            // A runner that has ended reads nothing.
            let _ = self.tx.send(t);
        }
    }

    /// The end that the actor reported: `None` when it went to the runner, else the end to write.
    fn ended(&self, e: SessionEnd) -> Option<SessionEnd> {
        let mut s = self.state();
        if !s.sessions.remove(&e.session) {
            return Some(e);
        }
        if !s.closed {
            s.sessions.insert(e.session);
            drop(s);
            return match self.tx.send(Toward::End(e)) {
                Ok(()) => None,
                Err(back) => {
                    let Toward::End(e) = back.0 else { return None };
                    self.state().sessions.remove(&e.session);
                    Some(interrupted(e))
                }
            };
        }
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

/// A runner's session that the runner no longer ends: a NEG session covers nothing.
fn interrupted(mut e: SessionEnd) -> SessionEnd {
    if e.method == Method::Neg && e.status == Status::Ok {
        e.status = Status::Interrupted;
        e.window = bigbrotr_core::Window {
            t_from: e.window.t_to,
            t_to: e.window.t_to,
        };
    }
    e
}

/// What the stage needs beside its channels.
pub(super) struct Admission {
    pub(super) read: Read,
    pub(super) want: Want,
    pub(super) announcers: Announcers,
    pub(super) metrics: AdmitMetrics,
    /// The ids that wait for a fallback answer, the read in flight included: `fallback::BATCH` in the role.
    pub(super) queue_max: usize,
    /// The dedupe map as the start loaded it (docs/spec/collect.md#start-stop-crash, step 4).
    pub(super) map: SharedMap,
    /// The sole-source share of each relay: the live state `sole_closed` closes the relays above its value.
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
    /// The clock of the stage: the time at which it sends each copy (the tally, the sole-source shares), of its ticks
    /// (W, the expiry of the map) and of the hold of a stray. The wall clock in the role.
    pub(super) clock: Arc<dyn Clock>,
}

/// `step` until it succeeds: after each error a warning with `failed` and the wait, which doubles from
/// `READ_RETRY_FIRST` up to `READ_RETRY_MAX`. The stage waits on an engine that is away, as the epochs do.
async fn retry<T, F: Future<Output = Result<T, bigbrotr_store::Error>>>(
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

/// The fallback read of the role, as the user of the store: sent again until ClickHouse answers.
pub(super) fn read_of(store: Arc<Store>) -> Read {
    Arc::new(move |keys: Vec<Key>| {
        let store = Arc::clone(&store);
        Box::pin(async move {
            let failed = "fallback read failed; read again after the wait";
            retry(keys.len(), failed, || fallback::resolve(&store, &keys)).await
        })
    })
}

/// The `wanted` write of the role, on the PostgreSQL connection of the store: sent again until PostgreSQL answers, so
/// the stage takes no further report before the announcement is on disk (docs/spec/collect.md#nip77).
pub(super) fn want_of(store: Arc<Store>) -> Want {
    Arc::new(move |relay: RelayId, ids: Vec<EventId>| {
        let store = Arc::clone(&store);
        Box::pin(async move {
            let at = SystemTime::now();
            let failed = "wanted rows not written; written again after the wait";
            retry(ids.len(), failed, || store.want(relay, at, &ids)).await;
        })
    })
}

/// The `wanted` read of the role, on the PostgreSQL connection of the store: sent again until PostgreSQL answers.
pub(super) fn announcers_of(store: Arc<Store>) -> Announcers {
    Arc::new(move |ids: Vec<EventId>| {
        let store = Arc::clone(&store);
        Box::pin(async move {
            let failed = "announcers of bodies not read; read again after the wait";
            retry(ids.len(), failed, || store.announcers(&ids)).await
        })
    })
}

/// The chain has ended: only a panic ends it before the rows do.
struct Closed;

/// Runs until every actor has ended. `own` keeps the report channel open until `stopping` fires: the stage reads the
/// channel's room through it. Then the stage drains the channel and the fallback queue, sets W to the end of the last
/// session, and closes the rows of the chain, which commits the last epoch.
pub(super) async fn stage(
    mut reports: mpsc::Receiver<Report>,
    own: mpsc::Sender<Report>,
    tls: HashMap<RelayId, bool>,
    items: mpsc::Sender<Item>,
    mut acks: watch::Receiver<Option<Ack>>,
    admission: Admission,
    mut stopping: oneshot::Receiver<()>,
) {
    let mut s = Stage::new(items, tls, admission);
    let mut own = Some(own);
    let mut open = true;
    let mut acks_open = true;
    let mut read: Option<InFlight> = None;
    let mut tick = tokio::time::interval(WATERMARK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        if read.is_none() {
            read = s.next_read();
        }
        if !open && read.is_none() {
            break;
        }
        let done = tokio::select! {
            // A fallback answer first: it frees the queue, and live copies never wait for it.
            biased;
            found = async { match read.as_mut() { Some(r) => r.await, None => std::future::pending().await } },
                if read.is_some() => {
                read = None;
                s.answered(found).await
            }
            report = reports.recv(), if open => match report {
                Some(r) => s.report(r).await,
                None => {
                    open = false;
                    Ok(())
                }
            },
            changed = acks.changed(), if acks_open => {
                match changed {
                    Ok(()) => {
                        let ack = *acks.borrow_and_update();
                        if let Some(a) = ack {
                            s.confirm(a.epoch, a.w_ms);
                        }
                    }
                    Err(_) => acks_open = false,
                }
                Ok(())
            }
            _ = &mut stopping, if own.is_some() => {
                own = None;
                Ok(())
            }
            _ = tick.tick(), if own.is_some() => match &own {
                // No report waits and no actor holds a place on the channel: every copy read before the grace is sent.
                Some(tx) if tx.capacity() == tx.max_capacity() => s.tick(s.clock.now_ms()).await,
                _ => Ok(()),
            },
        };
        if done.is_err() {
            return;
        }
    }
    // Every actor has ended, and with it every session: each row it read is above, so W is the end of the last
    // session, and every session closes at W or before (docs/spec/collect.md#live, "Clean stop of collect"). The
    // bodies of the sweep that came last delete their rows before it.
    let last = s.last_end_ms;
    if s.sweep_rows().await.is_ok() {
        let _ = s.advance(last).await;
    }
}

/// A copy that waits for its fallback answer, with the permit of its bytes.
struct Pending {
    copy: Admitted,
    permit: Permit,
}

/// How the stage reached the verdict of a copy that it writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum By {
    /// The map, with no read: a known id, or one that the map learned while its copy waited.
    Map,
    /// The fallback read of its batch.
    Read,
    /// A live copy that found the queue full: no read.
    Unchecked,
}

impl By {
    fn decided(self, seen: Seen) -> Decided {
        match (seen, self) {
            (Seen::Known { .. }, By::Read) => Decided::Read,
            (Seen::Known { .. }, _) => Decided::Map,
            (_, By::Unchecked) => Decided::Unchecked,
            _ => Decided::New,
        }
    }
}

/// What the stage keeps of a session from its open row to its final row.
struct Open {
    relay: RelayId,
    asked: Asked,
    /// Copies of the session that wait for a fallback answer: its final row waits for them.
    pending: u32,
    /// Copies that the actor admitted and the filter did not ask for.
    out_of_filter: u32,
    /// The need ids of a NIP-77 session whose body is stored or in an open epoch: its `neg` sightings, held until its
    /// samples pass (docs/spec/collect.md#nip77, "Announced is not served"); #586 and #584 hand them to the writer.
    announced: Vec<KnownId>,
}

impl Open {
    fn new(relay: RelayId) -> Open {
        Open {
            relay,
            asked: Asked::default(),
            pending: 0,
            out_of_filter: 0,
            announced: Vec::new(),
        }
    }
}

struct Stage {
    items: mpsc::Sender<Item>,
    /// `wss` relays: a session on one ran over a verified chain (the dial refuses any other).
    tls: HashMap<RelayId, bool>,
    w_ms: i64,
    /// Final rows that wait, in report order, each with the change of its relay's live `pos` that rides with it: they
    /// end after W, a copy of their session waits for its fallback answer, or an earlier row of one of their cursors
    /// waits.
    held: Vec<(SessionRow, Change)>,
    last_end_ms: i64,
    map: SharedMap,
    /// The highest epoch acknowledged in this run, 0 before the first. A copy enters the map with the tag
    /// `acked + 1`: no epoch acknowledged before it carries the copy.
    acked: u64,
    read: Read,
    want: Want,
    announcers: Announcers,
    metrics: AdmitMetrics,
    queue_max: usize,
    /// Copies for the next fallback read.
    queue: Vec<Pending>,
    /// Copies of the read in flight.
    asked: Vec<Pending>,
    /// History copies that found the queue full (docs/spec/collect.md#dedupe-map: history waits).
    waiting: VecDeque<Pending>,
    /// The bytes of the copies in `queue`, `asked` and `waiting`.
    held_bytes: u64,
    sessions: HashMap<SessionId, Open>,
    /// Copies that the map was asked about, and those whose id it knew: `bb_bigbrotr_dedupe_hit_ratio`. Floats count
    /// exactly up to 2^53 copies.
    lookups: f64,
    hits: f64,
    expired_ms: i64,
    shares: Shares,
    hub: Option<Hub>,
    refused: Option<mpsc::UnboundedSender<RelayId>>,
    board: Board,
    tally: stages::Tally,
    evidence: Option<Evidence>,
    provenance: bool,
    clock: Arc<dyn Clock>,
}

impl Stage {
    fn new(items: mpsc::Sender<Item>, tls: HashMap<RelayId, bool>, admission: Admission) -> Stage {
        Stage {
            items,
            tls,
            w_ms: 0,
            held: Vec::new(),
            last_end_ms: 0,
            map: admission.map,
            acked: 0,
            read: admission.read,
            want: admission.want,
            announcers: admission.announcers,
            metrics: admission.metrics,
            queue_max: admission.queue_max,
            queue: Vec::new(),
            asked: Vec::new(),
            waiting: VecDeque::new(),
            held_bytes: 0,
            sessions: HashMap::new(),
            lookups: 0.0,
            hits: 0.0,
            expired_ms: admission.clock.now_ms(),
            shares: admission.shares,
            hub: admission.hub,
            refused: admission.refused,
            board: admission.board,
            tally: admission.tally,
            evidence: admission.evidence,
            provenance: admission.provenance,
            clock: admission.clock,
        }
    }

    async fn report(&mut self, r: Report) -> Result<(), Closed> {
        match r {
            Report::Copy { copy, permit } => self.copy(Pending { copy, permit }).await,
            Report::Need { session, ids } => {
                let wanted = self.need(session, ids).await;
                self.give(session, Toward::Needed { session, wanted });
                Ok(())
            }
            Report::Piece { session, need, .. } => {
                if let Some(hub) = &self.hub {
                    hub.state().tallies.need(session, need);
                }
                Ok(())
            }
            Report::Fetched {
                session,
                relay,
                missed,
                unsent,
                refused,
                budget,
            } => {
                // The copies of the request came before its end: the rows of the bodies of the sweep that went to the
                // chain go now, before the runner asks for more.
                if self
                    .hub
                    .as_ref()
                    .is_some_and(|h| h.state().sweeps.contains(&session))
                {
                    self.sweep_rows().await?;
                }
                let t = Toward::Fetched {
                    session,
                    relay,
                    missed,
                    unsent,
                    refused,
                    budget,
                };
                self.give(session, t);
                Ok(())
            }
            Report::Checkpoint { session, .. } => {
                self.give(session, Toward::Checkpoint { session });
                Ok(())
            }
            Report::Dial(d) => {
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
            // The have list is spot-checked from v0.2 (#586) and recorded from v0.5. The `live` rows are
            // #v03-collect-live-rows.
            Report::Have { .. } | Report::Samples { .. } | Report::Delivered(_) => Ok(()),
            // The actor paused the host in its table already; the rows share that pause.
            Report::Refused { relay, .. } => {
                if let Some(rows) = &self.refused {
                    let _ = rows.send(relay);
                }
                Ok(())
            }
            Report::SessionOpen(o) => {
                self.sessions
                    .entry(o.session)
                    .or_insert_with(|| Open::new(o.relay))
                    .asked = Asked::parse(&o.filter);
                match self.open_row(o) {
                    Some(row) => self.send(Item::Session(row, Change::Keep)).await,
                    None => Ok(()),
                }
            }
            Report::SessionEnd(e) => {
                // A live recovery: its asked window `[since, t_to)` goes to history (`store::Store::recoveries`).
                if e.method == Method::Req
                    && e.gap_from_ms.is_some()
                    && let Some(hub) = &self.hub
                    && let Some(since) = Asked::parse(&e.filter).since
                    && since < e.window.t_to
                {
                    hub.recovered(
                        e.relay,
                        bigbrotr_core::Window {
                            t_from: since,
                            t_to: e.window.t_to,
                        },
                    );
                }
                // A history session of the runner: it writes the final row when its wanted ids are done.
                let e = match &self.hub {
                    Some(hub) => match hub.ended(e) {
                        Some(e) => e,
                        None => return Ok(()),
                    },
                    None => e,
                };
                self.last_end_ms = self.last_end_ms.max(e.ended_ms);
                // The verdicts of the actor: every copy that it did not admit, by reason, one count each.
                for (reason, &n) in &e.rejected {
                    let result = reason.split_once(':').map_or(reason.as_str(), |(r, _)| r);
                    self.metrics.count(result, u64::from(n));
                }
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

    /// One admitted copy: outside its session's filter it is counted and dropped; a known id goes to the chain at
    /// once; an id that the map does not know waits for the fallback read. With the queue full a live copy is
    /// taken as new and a history copy waits.
    async fn copy(&mut self, p: Pending) -> Result<(), Closed> {
        let now = self.clock.now_ms();
        let open = self
            .sessions
            .entry(p.copy.session())
            .or_insert_with(|| Open::new(p.copy.relay()));
        if !open.asked.matches(p.copy.event()) {
            // Dropped, but the relay gave a copy: the sole-source share counts a copy of any result.
            let (relay, id) = (p.copy.relay(), p.copy.event().id);
            self.shares.copy(relay, &id, p.copy.method(), false, now);
            open.out_of_filter += 1;
            self.metrics.count(OUT_OF_FILTER, 1);
            return Ok(());
        }
        self.metrics
            .count("extra_key", u64::from(p.copy.extra_keys()));
        self.lookups += 1.0;
        let seen = read_map(&self.map).lookup(&p.copy.event().id);
        if let Seen::Known { .. } = seen {
            self.hits += 1.0;
            return self.write(p, By::Map).await;
        }
        open.pending += 1;
        self.queue_or_wait(p).await
    }

    /// The need list of a piece of a NIP-77 session (docs/spec/collect.md#nip77, "need"): an id whose body is stored or
    /// in an open epoch is a `KnownId` that the session holds; a skipped id is present and gets nothing; every other
    /// id is a `wanted` row of the session's relay, on disk before the stage takes the next report.
    async fn need(&mut self, session: SessionId, ids: Vec<EventId>) -> Vec<EventId> {
        let now = self.clock.now_ms();
        // An actor opens each session before it reports on it.
        let Some(open) = self.sessions.get_mut(&session) else {
            return Vec::new();
        };
        let mut wanted = Vec::new();
        {
            let map = read_map(&self.map);
            for id in ids {
                match map.known_id(&id) {
                    Some(known) => {
                        // The relay holds the body: a `neg` copy for the sole-source share.
                        self.shares.copy(open.relay, &id, Method::Neg, false, now);
                        open.announced.push(known);
                    }
                    None if map.skipped(&id) => {}
                    None => wanted.push(id),
                }
            }
        }
        if !wanted.is_empty() {
            // The Tally first: a third failure that deletes the new rows finds the ids in it
            // (docs/spec/collect.md#nip77, "Unserved ids").
            if let Some(hub) = &self.hub {
                hub.state().tallies.wanted(session, &wanted);
            }
            (self.want)(open.relay, wanted.clone()).await;
        }
        wanted
    }

    /// Gives `t` to the runner when it runs `session`; else nothing goes anywhere.
    fn give(&self, session: SessionId, t: Toward) {
        if let Some(hub) = &self.hub {
            hub.give(session, t);
        }
    }

    /// A copy that the map did not know, counted in `pending` of its session.
    async fn queue_or_wait(&mut self, p: Pending) -> Result<(), Closed> {
        if self.queue.len() + self.asked.len() < self.queue_max {
            self.held_bytes += p.permit.bytes();
            self.queue.push(p);
            self.gauge();
            Ok(())
        } else if p.copy.method() == Method::Live {
            // A live copy never waits: verified and written; the engine merges a repeated body.
            self.done(p.copy.session());
            self.write(p, By::Unchecked).await
        } else {
            self.held_bytes += p.permit.bytes();
            self.waiting.push_back(p);
            self.gauge();
            Ok(())
        }
    }

    /// The next fallback read: the whole queue, when no read is in flight.
    fn next_read(&mut self) -> Option<InFlight> {
        if self.queue.is_empty() || !self.asked.is_empty() {
            return None;
        }
        self.asked = std::mem::take(&mut self.queue);
        let keys = self.asked.iter().map(|p| Key::of(p.copy.event())).collect();
        Some((self.read)(keys))
    }

    /// The answer of the read in flight: a key that `events` holds is a known copy; any other enters the map as new,
    /// so of two copies of one id in the batch only the first brings the body. Then waiting copies take the room.
    async fn answered(&mut self, found: Vec<Found>) -> Result<(), Closed> {
        let found: HashSet<Key> = found.into_iter().map(|f| f.key).collect();
        let now = self.clock.now_ms();
        for p in std::mem::take(&mut self.asked) {
            self.done(p.copy.session());
            self.held_bytes = self.held_bytes.saturating_sub(p.permit.bytes());
            let seen = if found.contains(&Key::of(p.copy.event())) {
                write_map(&self.map).stray(&p.copy, now)
            } else {
                let hold = self.hold(&p.copy);
                write_map(&self.map).enter(&p.copy, self.acked + 1, hold)
            };
            self.send_copy(p, seen, true, By::Read).await?;
        }
        while self.queue.len() < self.queue_max
            && let Some(p) = self.waiting.pop_front()
        {
            // The map may know the id now: then the copy needs no read.
            let seen = read_map(&self.map).lookup(&p.copy.event().id);
            if let Seen::Known { .. } = seen {
                self.done(p.copy.session());
                self.held_bytes = self.held_bytes.saturating_sub(p.permit.bytes());
                self.write(p, By::Map).await?;
            } else {
                self.queue.push(p);
            }
        }
        self.gauge();
        self.release().await
    }

    /// A copy whose verdict is known or new by the map: it enters the map (a known id holds by the hold of this copy
    /// and takes the fingerprint of this verified signature when it had none) and goes to the chain.
    async fn write(&mut self, p: Pending, by: By) -> Result<(), Closed> {
        let hold = self.hold(&p.copy);
        let seen = write_map(&self.map).enter(&p.copy, self.acked + 1, hold);
        let fresh = !matches!(seen, Seen::Known { .. });
        self.send_copy(p, seen, fresh, by).await
    }

    /// How long the map holds the id of `copy` (docs/spec/collect.md#dedupe-map): 48 h for `live` and for a `req` copy
    /// of the live socket, the recovery after a reconnection; a history copy, of a session that the runner named (a
    /// walk, a NIP-77 session and its body fetch, the sweep), only by its window. With no runner every `req` session
    /// is of the live socket.
    fn hold(&self, copy: &Admitted) -> Hold {
        match copy.method() {
            Method::Live => Hold::Arrival,
            Method::Req if !self.hub.as_ref().is_some_and(|h| h.runs(copy.session())) => {
                Hold::Arrival
            }
            Method::Req | Method::Neg | Method::Import => Hold::Window,
        }
    }

    /// The permit goes to the chain with the copy: it holds the bytes of the rows until their epoch is acknowledged,
    /// or until they are written when they wait in a cold buffer while the total holds (docs/spec/flow.md#cold-quota).
    ///
    /// `fresh`: the map did not know the id when the copy came. A fresh body of an id that an open NEG session waits
    /// on, from any socket but a body fetch of the runner, is a body that arrives (docs/spec/collect.md#nip77): each
    /// other relay with a `wanted` row of it gets its `neg` sighting, then the rows go (`bodies`). A body of a fetch
    /// gets them after the final row of the session that asked for it. A body of the sweep, fresh or not, gets them
    /// in the next batch of the sweep (`sweep_rows`, docs/spec/collect.md#sweep).
    async fn send_copy(
        &mut self,
        p: Pending,
        seen: Seen,
        fresh: bool,
        by: By,
    ) -> Result<(), Closed> {
        let result = match seen {
            Seen::Known { .. } => "known",
            Seen::New | Seen::Unsure => "new",
        };
        let now = self.clock.now_ms();
        self.shares.copy(
            p.copy.relay(),
            &p.copy.event().id,
            p.copy.method(),
            seen == Seen::New,
            now,
        );
        self.metrics.count(result, 1);
        // Before the copy goes: the W that covers it goes after it.
        self.tally
            .copy(now, p.copy.recv_ms(), p.copy.method(), by.decided(seen));
        let (id, server, at_ms, session) = (
            p.copy.event().id,
            p.copy.relay(),
            p.copy.recv_ms(),
            p.copy.session(),
        );
        self.send(Item::Copy(p.copy, seen, p.permit)).await?;
        let Some(hub) = self.hub.clone() else {
            return Ok(());
        };
        let body = Body { id, server, at_ms };
        let (swept, arrives) = {
            let mut s = hub.state();
            if s.sweeps.contains(&session) {
                s.swept.push(body.clone());
                (s.swept.len(), false)
            } else {
                let arrives = fresh && !s.tallies.holds(session) && s.tallies.is_open(&id);
                if arrives {
                    s.sending += 1;
                }
                (0, arrives)
            }
        };
        if swept >= fetch::IDS_PER_REQUEST {
            self.sweep_rows().await?;
        }
        if arrives {
            self.deliver(vec![body], Vec::new()).await?;
        }
        Ok(())
    }

    /// Deletes the `wanted` rows of the bodies that came on the sweep (docs/spec/collect.md#sweep), in one batch: one
    /// read of their announcers. Their copies went to the chain before, so no row leaves before the sightings that
    /// replace it.
    async fn sweep_rows(&mut self) -> Result<(), Closed> {
        let Some(hub) = &self.hub else {
            return Ok(());
        };
        let bodies = {
            let mut s = hub.state();
            if s.swept.is_empty() {
                return Ok(());
            }
            s.sending += 1;
            std::mem::take(&mut s.swept)
        };
        self.deliver(bodies, Vec::new()).await
    }

    /// Sends the rows of `bodies` (`bodies`) and then `cursors`, and marks the relays of their `wanted` deletes with
    /// the W sent before them: the sweep leaves the rows of those relays until an acknowledged epoch holds the deletes
    /// (`confirm`). The caller counted this delivery in `sending` when it took the rows, so the sweep waits while
    /// their relays are not known yet.
    async fn deliver(&mut self, bodies: Vec<Body>, cursors: Vec<CursorMove>) -> Result<(), Closed> {
        let mut items = self.bodies(bodies).await;
        items.extend(cursors.into_iter().map(Item::Cursor));
        let relays: Vec<RelayId> = items
            .iter()
            .filter_map(|i| match i {
                Item::Cursor(c) if !c.wanted.is_empty() => Some(c.relay),
                _ => None,
            })
            .collect();
        for item in items {
            self.send(item).await?;
        }
        if let Some(hub) = &self.hub {
            let mut s = hub.state();
            for relay in relays {
                s.deleting.insert(relay, self.w_ms);
            }
            s.sending = s.sending.saturating_sub(1);
        }
        Ok(())
    }

    fn done(&mut self, session: SessionId) {
        if let Some(open) = self.sessions.get_mut(&session) {
            open.pending = open.pending.saturating_sub(1);
        }
    }

    /// The fallback queue on its gauge, and the copies that wait to the tally. The first in line of each list is
    /// taken as its oldest: the actors stamp each copy before they send it, so the order of arrival is the order of
    /// receipt up to the jitter of the report channel.
    fn gauge(&self) {
        let ids = self.queue.len() + self.asked.len();
        self.metrics
            .fallback_queue
            .set(i64::try_from(ids).unwrap_or(i64::MAX));
        let first = |p: Option<&Pending>| p.map(|p| p.copy.recv_ms());
        let fallback_first_ms = first(self.asked.first()).or(first(self.queue.first()));
        self.tally.queue(stages::Queue {
            fallback: u64::try_from(ids).unwrap_or(u64::MAX),
            fallback_first_ms,
            bytes: self.held_bytes,
            first_ms: fallback_first_ms
                .into_iter()
                .chain(first(self.waiting.front()))
                .min(),
        });
    }

    /// An acknowledgement: the ids that entered since the one before carry one tag, which this confirms, so they stay
    /// by the fill rules only. Some of them can be in the next epoch still. That is safe because the chain sends an
    /// epoch again until it is acknowledged and never gives one up: no id leaves the map by a failed epoch, and the
    /// confirmation only keeps the map's list of open epochs short.
    ///
    /// `w_ms`: the W of the acknowledged epoch. A `wanted` delete that the stage sent while the last W it had sent was
    /// below `w_ms` came to the chain before the W of that epoch, so that epoch or an earlier one holds it, and the
    /// sweep may read the rows of its relay again (docs/spec/collect.md#sweep). A delete that waits in the writer for
    /// cold rows of its relay (docs/spec/flow.md#wanted-delete) is the exception: the sweep may ask its bodies once more.
    fn confirm(&mut self, epoch: u64, w_ms: i64) {
        if epoch > self.acked {
            write_map(&self.map).confirm(self.acked + 1);
            self.acked = epoch;
        }
        if let Some(hub) = &self.hub {
            hub.state().deleting.retain(|_, sent| *sent >= w_ms);
        }
    }

    async fn tick(&mut self, now: i64) -> Result<(), Closed> {
        if self.lookups > 0.0 {
            self.metrics.dedupe_hit_ratio.set(self.hits / self.lookups);
        }
        if now - self.expired_ms >= EXPIRE_EVERY_MS {
            write_map(&self.map).expire(now);
            self.expired_ms = now;
        }
        self.sweep_rows().await?;
        self.advance(now - GRACE_MS).await
    }

    /// Moves W forward to `w_ms`, but never to a live copy that waits for its fallback answer, then sends the final
    /// rows that it now covers. The chain puts W in the epoch it seals next, so a final row never goes out in an
    /// epoch whose W is before its end.
    async fn advance(&mut self, w_ms: i64) -> Result<(), Closed> {
        let waiting_live = self
            .queue
            .iter()
            .chain(&self.asked)
            .filter(|p| p.copy.method() == Method::Live)
            .map(|p| p.copy.recv_ms() - 1)
            .min();
        let w_ms = waiting_live.map_or(w_ms, |first| w_ms.min(first));
        if w_ms <= self.w_ms {
            return Ok(());
        }
        self.w_ms = w_ms;
        self.send(Item::Watermark(w_ms)).await?;
        self.release().await
    }

    /// Sends each held final row that W covers, whose session has no copy waiting, and that moves no cursor of an
    /// earlier held row (`SessionRow::streams`). The last wait keeps the report order of the moves of one cursor: the
    /// pause limit ends a live session in the past, so a later row can have the earlier `ended`
    /// (docs/spec/flow.md#move-order).
    async fn release(&mut self) -> Result<(), Closed> {
        let mut waiting = HashSet::new();
        let mut ready = Vec::new();
        for (row, pos) in std::mem::take(&mut self.held) {
            let cursors: Vec<_> = row.streams(pos).map(|m| (row.relay, m)).collect();
            if !cursors.iter().any(|c| waiting.contains(c))
                && row.ended_ms <= self.w_ms
                && self.sessions.get(&row.id).is_none_or(|o| o.pending == 0)
            {
                ready.push((row, pos));
            } else {
                waiting.extend(cursors);
                self.held.push((row, pos));
            }
        }
        for (row, pos) in ready {
            self.sessions.remove(&row.id);
            let id = row.id;
            self.send(Item::Session(row, pos)).await?;
            let ending = self.hub.as_ref().and_then(|h| {
                let mut s = h.state();
                let ending = s.endings.remove(&id)?;
                s.sending += 1;
                Some(ending)
            });
            if let Some(ending) = ending {
                self.deliver(ending.bodies, ending.cursors).await?;
            }
        }
        Ok(())
    }

    /// The rows of the bodies that came for a session, or on another socket (docs/spec/collect.md#nip77): the relay
    /// that served a body has its sighting from the copy, which went to the chain before; each other relay that
    /// announced it gets a `neg` sighting; then the `wanted` rows of the body go. The sightings go first, so an epoch sealed
    /// between them leaves an announcer with its sighting and its row, never with neither. A body that the map does not
    /// hold never reached the chain: its rows stay, and are fetched again.
    ///
    /// The announcers are the `wanted` rows read now, not when the runner asked for the body: a NEG session of another
    /// relay may have written its row of the id since. No row of it comes later: the map knows the body, so `need`
    /// makes a later announcement a `KnownId` with no row, and `need` runs on this task, so each row that it wrote is
    /// on disk before this read.
    async fn bodies(&self, bodies: Vec<Body>) -> Vec<Item> {
        let known: Vec<(Body, KnownId)> = {
            let map = read_map(&self.map);
            bodies
                .into_iter()
                .filter_map(|b| map.known_id(&b.id).map(|k| (b, k)))
                .collect()
        };
        if known.is_empty() {
            return Vec::new();
        }
        let mut holders: HashMap<EventId, Vec<RelayId>> = HashMap::new();
        for (id, relay) in (self.announcers)(known.iter().map(|(b, _)| b.id).collect()).await {
            holders.entry(id).or_default().push(relay);
        }
        let mut items = Vec::new();
        let mut deletes: BTreeMap<RelayId, Vec<EventId>> = BTreeMap::new();
        for (b, known) in known {
            for relay in holders.remove(&b.id).unwrap_or_default() {
                if relay != b.server {
                    items.push(Item::Announced {
                        id: known,
                        relay,
                        access: Access::Anon,
                        recv_ms: b.at_ms,
                    });
                }
                deletes.entry(relay).or_default().push(b.id);
            }
        }
        items.extend(deletes.into_iter().map(|(relay, wanted)| {
            Item::Cursor(CursorMove {
                relay,
                stream: Stream::History,
                pos: Change::Keep,
                pinned: Change::Keep,
                wanted,
            })
        }));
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
            Item::Copy(a, ..) => Some((a.relay(), a.event().id)),
            Item::Announced { id, relay, .. } => Some((*relay, id.id())),
            _ => None,
        };
        let linked = matches!(item, Item::Announced { .. } | Item::Sample(_));
        if self.provenance || !linked {
            self.items.send(item).await.map_err(|_| Closed)?;
        }
        if let (Some((relay, id)), Some(hub)) = (sighting, &self.hub) {
            hub.state().tallies.sighted(relay, &id);
        }
        Ok(())
    }

    /// The row at open: `status = open`, `ended = 0`, no window yet (docs/spec/collect.md#sessions).
    fn open_row(&self, o: SessionOpen) -> Option<SessionRow> {
        Some(SessionRow {
            id: o.session,
            relay: o.relay,
            access: Access::Anon,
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
        })
    }

    /// The final row: the actor's counts, less the copies that the stage found outside the filter, which count as
    /// `out_of_filter` beside the actor's own.
    fn final_row(&self, e: SessionEnd) -> Option<SessionRow> {
        let dropped = self.sessions.get(&e.session).map_or(0, |o| o.out_of_filter);
        let mut rejected: BTreeMap<String, u32> = e.rejected;
        if dropped > 0 {
            *rejected.entry(OUT_OF_FILTER.to_owned()).or_default() += dropped;
        }
        Some(SessionRow {
            id: e.session,
            relay: e.relay,
            access: Access::Anon,
            method: session_method(e.method)?,
            filter: e.filter,
            t_from: e.window.t_from,
            t_to: e.window.t_to,
            started_ms: e.started_ms,
            ended_ms: e.ended_ms,
            found: e.found.saturating_sub(u64::from(dropped)),
            // The unserved ids of a `neg` row, as `scheduler::unserved` ended it. The size of the relay's set and the
            // pages come with history (v0.2).
            missing: e.missing,
            remote_ids: 0,
            bytes: e.bytes,
            messages: e.messages,
            pages: 0,
            rejected: rejected.into_iter().collect(),
            unserved: e.unserved,
            tls: self.tls(e.relay),
            status: e.status,
        })
    }

    fn tls(&self, relay: RelayId) -> bool {
        self.tls.get(&relay).copied().unwrap_or(false)
    }
}

/// The map to read. No guard of it lives across an await, so the stage never holds the map while it waits. A panic
/// aborts a release build, so only a test can see the lock poisoned.
pub(super) fn read_map(map: &SharedMap) -> RwLockReadGuard<'_, Map> {
    map.read().unwrap_or_else(PoisonError::into_inner)
}

/// The map to change; the actors' lookups give the full check until the guard drops.
pub(super) fn write_map(map: &SharedMap) -> RwLockWriteGuard<'_, Map> {
    map.write().unwrap_or_else(PoisonError::into_inner)
}

/// The parts of a session's filter that an event matches or not (NIP-01): `since` and `until` both included, and
/// `kinds`. The filter is the actor's own text; a member that is absent, or that this stage cannot read, asks for
/// every event.
#[derive(Debug, Default, PartialEq, Eq)]
struct Asked {
    since: Option<u64>,
    until: Option<u64>,
    kinds: Option<Vec<u16>>,
}

impl Asked {
    fn parse(filter: &str) -> Asked {
        let Ok(serde_json::Value::Object(f)) = serde_json::from_str(filter) else {
            return Asked::default();
        };
        let kinds = f.get("kinds").and_then(|k| k.as_array()).map(|ks| {
            ks.iter()
                .filter_map(|k| u16::try_from(k.as_u64()?).ok())
                .collect()
        });
        Asked {
            since: f.get("since").and_then(serde_json::Value::as_u64),
            until: f.get("until").and_then(serde_json::Value::as_u64),
            kinds,
        }
    }

    fn matches(&self, e: &Event) -> bool {
        self.since.is_none_or(|s| e.created_at >= s)
            && self.until.is_none_or(|u| e.created_at <= u)
            && self.kinds.as_ref().is_none_or(|k| k.contains(&e.kind.0))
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
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    use bigbrotr_core::permit::{Pool, PoolKind};
    use bigbrotr_core::policy::Selector;
    use bigbrotr_core::url::canonical;
    use bigbrotr_core::verify::{Check, admit};
    use bigbrotr_core::{Kind, KindPolicy, Level, Received, Window};
    use bigbrotr_net::actor::{self, Ids, Limits, Shared, Stop};
    use bigbrotr_net::addr::{Clock, Table, TokioClock};
    use bigbrotr_net::dial::{Guard, HostResolver};
    use bigbrotr_net::metrics::NetMetrics;
    use bigbrotr_replay::fixtures::{SYNTHETIC_BASE, synthetic, synthetic_at};
    use bigbrotr_replay::{Config, Hostile, Rate, Server};
    use bigbrotr_store::chain;
    use bigbrotr_store::testkit::{Manual, TempDb};
    use tokio::sync::Semaphore;
    use tokio::task::JoinHandle;

    use super::super::metrics::Verdict;
    use super::super::{MAP_HOLD_MS, Resolver, load_map};
    use super::*;
    use crate::date::now_ms;

    /// The event size limit of the start values (docs/spec/config.md#event-size).
    const MAX_EVENT_SIZE: u32 = 512 << 10;
    /// A wait on the engines that passes this is a failure, never a pass.
    const DEADLINE: Duration = Duration::from_secs(60);

    fn open(id: u64, relay: RelayId, method: Method, filter: &str, at: i64) -> Report {
        Report::SessionOpen(SessionOpen {
            session: SessionId(id),
            relay,
            access: Access::Anon,
            method,
            filter: filter.into(),
            started_ms: at,
        })
    }

    fn end_with(
        id: u64,
        relay: RelayId,
        method: Method,
        (started, ended): (i64, i64),
        found: u64,
        rejected: BTreeMap<String, u32>,
    ) -> Report {
        Report::SessionEnd(SessionEnd {
            session: SessionId(id),
            relay,
            access: Access::Anon,
            method,
            filter: "{}".into(),
            window: Window { t_from: 0, t_to: 0 },
            started_ms: started,
            ended_ms: ended,
            found,
            missing: 0,
            remote_ids: 0,
            bytes: 0,
            messages: 0,
            pages: 0,
            rejected,
            unserved: Vec::new(),
            status: Status::Ok,
            gap_from_ms: None,
        })
    }

    fn end(id: u64, started: i64, ended: i64) -> Report {
        end_with(
            id,
            RelayId(1),
            Method::Live,
            (started, ended),
            0,
            BTreeMap::new(),
        )
    }

    /// A copy of `e` as the actor admits it (every kind `full`, the full check), with a permit of its bytes.
    fn copy(e: &Event, relay: RelayId, session: u64, method: Method, recv_ms: i64) -> Report {
        let pool = Pool::new(1 << 20, 1 << 20, 1 << 20);
        let permit = pool.try_take(PoolKind::Live, 1).unwrap();
        let r = Received {
            relay,
            session: SessionId(session),
            method,
            raw: e.to_json().into(),
            recv_ms,
            permit,
        };
        let copy = admit(&r, &KindPolicy::all(Level::Full), MAX_EVENT_SIZE, |_| None).unwrap();
        Report::Copy {
            copy,
            permit: r.permit,
        }
    }

    fn verdicts(m: &AdmitMetrics, result: &str) -> u64 {
        m.admitted
            .get_or_create(&Verdict {
                result: result.into(),
            })
            .get()
    }

    /// The stage with the real chain and writer of `db`; the reads and the `wanted` writes of the role, as the user
    /// `collect`, pass through `gate` when one is given. The reports of `first` are on the channel before the stage
    /// starts, so the stage takes them before its first tick can move W: an order by the channel, not by the clock.
    /// `start` runs the stage on the wall clock with no runner; `start_on` on `clock`, and with `hub` the sessions
    /// that the test names in it are the runner's. The chain seals its epochs on the wall clock either way.
    struct Run {
        actor: mpsc::Sender<Report>,
        stopping: oneshot::Sender<()>,
        stage: JoinHandle<()>,
        chain: JoinHandle<Result<(), bigbrotr_store::Error>>,
        acks: watch::Receiver<Option<Ack>>,
        metrics: AdmitMetrics,
        map: SharedMap,
        tally: stages::Tally,
    }

    impl Run {
        async fn start(
            db: &TempDb,
            queue_max: usize,
            gate: Option<Arc<Semaphore>>,
            first: Vec<Report>,
        ) -> Run {
            Run::start_on(db, queue_max, gate, first, Arc::new(chain::Wall), None).await
        }

        async fn start_on(
            db: &TempDb,
            queue_max: usize,
            gate: Option<Arc<Semaphore>>,
            first: Vec<Report>,
            clock: Arc<dyn chain::Clock>,
            hub: Option<Hub>,
        ) -> Run {
            let store = Arc::new(db.store_as("collect").await);
            let (role_read, role_want) = (read_of(Arc::clone(&store)), want_of(Arc::clone(&store)));
            let read_gate = gate.clone();
            let read: Read = Arc::new(move |keys| {
                let (role, gate) = (Arc::clone(&role_read), read_gate.clone());
                Box::pin(async move {
                    if let Some(g) = gate {
                        drop(g.acquire().await.unwrap());
                    }
                    role(keys).await
                })
            });
            let want: Want = Arc::new(move |relay, ids| {
                let (role, gate) = (Arc::clone(&role_want), gate.clone());
                Box::pin(async move {
                    if let Some(g) = gate {
                        drop(g.acquire().await.unwrap());
                    }
                    role(relay, ids).await;
                })
            });
            let map: SharedMap = Arc::default();
            let (actor, reports) = mpsc::channel(64);
            for r in first {
                actor.send(r).await.unwrap();
            }
            let (items, items_rx) = mpsc::channel(64);
            let (acks_tx, acks) = watch::channel(None);
            let chain = tokio::spawn(chain::run(items_rx, db.writer().await, acks_tx));
            let metrics = AdmitMetrics::default();
            let tally = stages::Tally::new(clock.now_ms(), "all", 0);
            let (stopping, stopping_rx) = oneshot::channel();
            let stage = tokio::spawn(stage(
                reports,
                actor.clone(),
                HashMap::new(),
                items,
                acks.clone(),
                Admission {
                    read,
                    want,
                    announcers: announcers_of(Arc::clone(&store)),
                    metrics: metrics.clone(),
                    queue_max,
                    map: Arc::clone(&map),
                    shares: Shares::default(),
                    hub,
                    refused: None,
                    board: Board::default(),
                    tally: tally.clone(),
                    evidence: None,
                    provenance: true,
                    clock,
                },
                stopping_rx,
            ));
            Run {
                actor,
                stopping,
                stage,
                chain,
                acks,
                metrics,
                map,
                tally,
            }
        }

        async fn send(&self, r: Report) {
            self.actor.send(r).await.unwrap();
        }

        /// Waits over acknowledged epochs until `probe` holds.
        async fn until<F, Fut>(&mut self, what: &str, mut probe: F)
        where
            F: FnMut() -> Fut,
            Fut: Future<Output = bool>,
        {
            let waited = tokio::time::timeout(DEADLINE, async {
                while !probe().await {
                    self.acks.changed().await.unwrap();
                }
            })
            .await;
            assert!(waited.is_ok(), "not reached: {what}");
        }

        /// The clean stop: the actors end, the stage drains, the chain commits the last epoch.
        fn stop(
            self,
        ) -> (
            JoinHandle<()>,
            JoinHandle<Result<(), bigbrotr_store::Error>>,
            AdmitMetrics,
        ) {
            self.stopping.send(()).unwrap();
            (self.stage, self.chain, self.metrics)
        }
    }

    /// W of the last acknowledged epoch, in Unix milliseconds; 0 before any.
    async fn w_ms(db: &TempDb) -> i64 {
        db.postgres()
            .query_one(
                "SELECT coalesce((SELECT (extract(epoch FROM w) * 1000)::bigint FROM batch \
                 WHERE writer = 'collect' ORDER BY epoch DESC LIMIT 1), 0)",
                &[],
            )
            .await
            .unwrap()
            .get(0)
    }

    async fn count(db: &TempDb, sql: &str) -> u64 {
        db.clickhouse().query(sql).fetch_one().await.unwrap()
    }

    async fn relay(db: &TempDb, url: &str) -> RelayId {
        db.store()
            .relay_id(&canonical(url).unwrap(), "operator")
            .await
            .unwrap()
    }

    /// The sightings of one id, in hex.
    async fn sightings_of(db: &TempDb, e: &Event) -> u64 {
        db.clickhouse()
            .query("SELECT count() FROM sightings WHERE id = unhex(?)")
            .bind(hex::encode(e.id.0))
            .fetch_one()
            .await
            .unwrap()
    }

    // Property: what the history runner attaches to a final row goes to the chain after that row, in this order: the
    // `neg` sighting of each relay that announced a body and did not serve it, then the delete of the body's `wanted`
    // rows of every announcer, then the cursor move. So no cursor and no delete is in an epoch before the row that
    // proves it, and an epoch sealed between them leaves an announcer its row or its sighting, never neither. A body
    // that the map does not hold never reached the chain: it gets no sighting and its rows stay. The announcers are
    // the `wanted` rows when the final row goes, so a row written after the runner asked for the body counts too.
    // Source of truth: docs/spec/collect.md#nip77 ("When a body arrives, in the same epoch: the relay that served it
    // gets a `req` sighting, every other relay that announced it gets a `neg` sighting, and its wanted rows are
    // deleted"), docs/spec/flow.md#move-order (a cursor move follows its final row), and the items this test reads
    // off the chain's channel. With provenance `off` the same items go but the `neg` sightings, which the chain of that
    // provenance refuses (docs/spec/config.md#provenance: "no relay link of any kind").
    #[tokio::test]
    async fn runner_rows_follow_their_final_row() {
        for provenance in [true, false] {
            runner_rows_with(provenance).await;
        }
    }

    async fn runner_rows_with(provenance: bool) {
        let (actor, reports) = mpsc::channel(8);
        let (items, mut chain) = mpsc::channel(64);
        let (_acks, acks_rx) = watch::channel(None);
        let (stopping, stopping_rx) = oneshot::channel();
        let map: SharedMap = Arc::default();
        let events = synthetic(2);
        let Report::Copy { copy: known, .. } = copy(&events[0], RelayId(2), 7, Method::Req, 0)
        else {
            panic!("no copy");
        };
        write_map(&map).enter(&known, 1, Hold::Arrival);
        let (hub, mut toward) = Hub::new();
        let (a, b, c) = (RelayId(1), RelayId(2), RelayId(3));
        // The `wanted` rows as the stage reads them when the row goes: C wrote its row of the first body after the
        // runner asked for it, and the runner's own list of holders is gone from `Body`.
        let rows = [(events[0].id, vec![a, b, c]), (events[1].id, vec![a, b])];
        let asked = Arc::new(Mutex::new(Vec::new()));
        let announcers: Announcers = {
            let asked = Arc::clone(&asked);
            Arc::new(move |ids: Vec<EventId>| {
                asked.lock().unwrap().push(ids.clone());
                let pairs = rows
                    .iter()
                    .filter(|(id, _)| ids.contains(id))
                    .flat_map(|(id, relays)| relays.iter().map(|r| (*id, *r)))
                    .collect();
                Box::pin(async move { pairs })
            })
        };
        let stage = tokio::spawn(stage(
            reports,
            actor.clone(),
            HashMap::new(),
            items,
            acks_rx,
            Admission {
                read: Arc::new(|_| Box::pin(async { Vec::new() })),
                want: Arc::new(|_, _| Box::pin(async {})),
                announcers,
                metrics: AdmitMetrics::default(),
                queue_max: 8,
                map: Arc::clone(&map),
                hub: Some(hub.clone()),
                refused: None,
                board: Board::default(),
                shares: Shares::default(),
                tally: stages::Tally::default(),
                evidence: None,
                provenance,
                clock: Arc::new(chain::Wall),
            },
            stopping_rx,
        ));
        let now = now_ms();
        hub.run(SessionId(7), a, true);
        actor
            .send(open(7, a, Method::Neg, "{}", now - 5_000))
            .await
            .unwrap();
        let ended = || {
            end_with(
                7,
                a,
                Method::Neg,
                (now - 5_000, now - 4_000),
                0,
                BTreeMap::new(),
            )
        };
        actor.send(ended()).await.unwrap();
        // The runner gets the end and gives it back with its rows, as `history::Runner::finish` does.
        assert!(matches!(toward.recv().await, Some(Toward::End(_))));
        let at = CursorMove {
            relay: a,
            stream: Stream::History,
            pos: Change::Set(5),
            pinned: Change::Keep,
            wanted: Vec::new(),
        };
        let served = Body {
            id: events[0].id,
            server: b,
            at_ms: now - 4_500,
        };
        let lost = Body {
            id: events[1].id,
            server: b,
            at_ms: now - 4_500,
        };
        hub.end(SessionId(7), vec![at.clone()], vec![served, lost]);
        actor.send(ended()).await.unwrap();
        stopping.send(()).unwrap();
        drop(actor);
        let mut seen = Vec::new();
        while let Some(item) = chain.recv().await {
            seen.push(item);
        }
        stage.await.unwrap();

        let row = seen
            .iter()
            .position(|i| matches!(i, Item::Session(r, _) if r.id == SessionId(7) && r.status != Status::Open))
            .unwrap_or_else(|| panic!("no final row: {seen:?}"));
        let after: Vec<String> = seen[row + 1..]
            .iter()
            .filter_map(|i| match i {
                Item::Announced {
                    id, relay, recv_ms, ..
                } => Some(format!(
                    "neg {} {} {}",
                    relay.0,
                    hex::encode(id.id().0),
                    recv_ms
                )),
                Item::Cursor(m) => Some(format!(
                    "move {} {:?} {:?}",
                    m.relay.0,
                    m.pos,
                    m.wanted
                        .iter()
                        .map(|id| hex::encode(id.0))
                        .collect::<Vec<_>>()
                )),
                Item::Copy(..) | Item::Session(..) => Some(format!("{i:?}")),
                Item::Watermark(_) | Item::Check(_) | Item::Sample(_) => None,
            })
            .collect();
        let x = hex::encode(events[0].id.0);
        let t = now - 4_500;
        let mut want = vec![
            format!("neg 1 {x} {t}"),
            format!("neg 3 {x} {t}"),
            format!("move 1 Keep [\"{x}\"]"),
            format!("move 2 Keep [\"{x}\"]"),
            format!("move 3 Keep [\"{x}\"]"),
            "move 1 Set(5) []".to_owned(),
        ];
        if !provenance {
            want.retain(|i| !i.starts_with("neg "));
        }
        assert_eq!(after, want, "provenance {provenance}");
        assert!(
            !seen[..row]
                .iter()
                .any(|i| matches!(i, Item::Cursor(_) | Item::Announced { .. })),
            "{seen:?}"
        );
        // The rows are read once, when the final row goes, and only of the body that the map holds.
        assert_eq!(*asked.lock().unwrap(), [vec![events[0].id]]);
    }

    // Property: a final row goes to the chain only after a W at or past its end, so no acknowledged epoch holds a
    // session that ends after its W; after the last actor ends, W is the end of the last session.
    // Source of truth: the invariant `sessions_beyond_data` of docs/spec/cli.md#doctor (no closed session ends after
    // W) and the clean stop of docs/spec/collect.md#live ("each session closes at the last confirmed instant W").
    #[tokio::test]
    async fn final_rows_wait_for_w() {
        let (actor, reports) = mpsc::channel(8);
        let (items, mut chain) = mpsc::channel(64);
        let (_acks, acks_rx) = watch::channel(None);
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(stage(
            reports,
            actor.clone(),
            HashMap::new(),
            items,
            acks_rx,
            bare(),
            stopping_rx,
        ));
        let now = now_ms();
        actor
            .send(open(1, RelayId(1), Method::Live, "{}", now - 5_000))
            .await
            .unwrap();
        // Ended now: W, a grace behind the clock, passes it only at a later tick.
        actor.send(end(1, now - 5_000, now)).await.unwrap();
        let mut seen = Vec::new();
        while finals(&seen).is_empty() {
            seen.push(chain.recv().await.unwrap());
        }
        // A session that ends after every W of the run: only the end of the run covers it.
        let later = now + 60_000;
        actor
            .send(open(2, RelayId(1), Method::Live, "{}", now))
            .await
            .unwrap();
        actor.send(end(2, now, later)).await.unwrap();
        stopping.send(()).unwrap();
        drop(actor);
        while let Some(item) = chain.recv().await {
            seen.push(item);
        }
        stage.await.unwrap();

        let f = finals(&seen);
        assert_eq!(f.len(), 2, "{seen:?}");
        assert!(f.iter().all(|(w, ended)| w >= ended), "{f:?}");
        assert!(matches!(seen.last(), Some(Item::Session(row, _)) if row.ended_ms == later));
        assert!(matches!(seen[seen.len() - 2], Item::Watermark(w) if w == later));
    }

    /// The admission of a stage with no engine: every fallback read finds nothing, and no `wanted` row is written.
    fn bare() -> Admission {
        Admission {
            read: Arc::new(|_| Box::pin(async { Vec::new() })),
            want: Arc::new(|_, _| Box::pin(async {})),
            announcers: Arc::new(|_| Box::pin(async { Vec::new() })),
            metrics: AdmitMetrics::default(),
            queue_max: 8,
            map: Arc::default(),
            hub: None,
            refused: None,
            board: Board::default(),
            shares: Shares::default(),
            tally: stages::Tally::default(),
            evidence: None,
            provenance: true,
            clock: Arc::new(chain::Wall),
        }
    }

    /// The final row of session `id` of `relay`, ended at `ended`, with the gap start that its end leaves: a live
    /// session, or with `recovery` a recovery (a `req` row with a window).
    fn gap_end(id: u64, relay: RelayId, recovery: bool, ended: i64, gap: Option<i64>) -> Report {
        let method = if recovery { Method::Req } else { Method::Live };
        let Report::SessionEnd(mut e) = end_with(id, relay, method, (0, ended), 0, BTreeMap::new())
        else {
            unreachable!()
        };
        e.gap_from_ms = Some(gap);
        if recovery {
            e.window = Window { t_from: 1, t_to: 2 };
        }
        Report::SessionEnd(e)
    }

    /// The final rows on the chain channel so far, as (session, change of the live `pos`), and the highest W sent
    /// before each one is at or after its end.
    fn sent(chain: &mut mpsc::Receiver<Item>, w: &mut i64) -> Vec<(u64, Change)> {
        let mut out = Vec::new();
        while let Ok(item) = chain.try_recv() {
            match item {
                Item::Watermark(ms) => *w = (*w).max(ms),
                Item::Session(row, pos) if row.status != Status::Open => {
                    assert!(row.ended_ms <= *w, "{row:?} sent before W {w}");
                    out.push((row.id.0, pos));
                }
                _ => {}
            }
        }
        out
    }

    // Property: the stage sends the final rows that move one cursor in the order in which the actor reported them,
    // also when a later row has the earlier `ended` (the pause limit ends a live session in the past): with W between
    // the two ends, the later row waits for the earlier one, and both go, in report order, at the advance of W that
    // covers the first, at the fallback answer that frees the first, and at the drain of a stop. A row of another
    // relay does not wait for them. Hostile: the relay answers its gap (a clear) after the session that opened it, and
    // its answer ended first. Race: the drain of a stop comes while both rows are held. Source of truth: the report
    // order that the test gave (docs/spec/flow.md#move-order, "The two waits"); no row before a W that covers its end
    // (docs/spec/collect.md#live).
    #[tokio::test]
    async fn final_rows_keep_order() {
        let (a, b) = (RelayId(1), RelayId(2));
        let (items, mut chain) = mpsc::channel(64);
        let mut s = Stage::new(items, HashMap::new(), bare());
        let mut w = 0;

        // At an advance of W: a gap start, then its answer with the earlier end; relay b ends with them.
        s.report(gap_end(1, a, false, 5_000, Some(4_000)))
            .await
            .ok()
            .unwrap();
        s.report(gap_end(2, a, true, 3_000, None))
            .await
            .ok()
            .unwrap();
        s.report(gap_end(3, b, false, 3_000, Some(2_500)))
            .await
            .ok()
            .unwrap();
        s.advance(4_000).await.ok().unwrap();
        assert_eq!(sent(&mut chain, &mut w), [(3, Change::Set(2_500))]);
        s.advance(5_000).await.ok().unwrap();
        assert_eq!(
            sent(&mut chain, &mut w),
            [(1, Change::Set(4_000)), (2, Change::Clear)]
        );

        // At the fallback answer: the first row has a copy that waits for its answer, W covers both rows.
        let e = &synthetic(1)[0];
        s.report(open(4, a, Method::Req, "{}", 5_000))
            .await
            .ok()
            .unwrap();
        s.report(copy(e, a, 4, Method::Req, 5_100))
            .await
            .ok()
            .unwrap();
        s.report(gap_end(4, a, true, 7_000, Some(6_000)))
            .await
            .ok()
            .unwrap();
        s.report(gap_end(5, a, false, 6_500, None))
            .await
            .ok()
            .unwrap();
        s.report(gap_end(6, b, true, 6_500, None))
            .await
            .ok()
            .unwrap();
        s.advance(8_000).await.ok().unwrap();
        assert_eq!(sent(&mut chain, &mut w), [(6, Change::Clear)]);
        let read = s.next_read();
        assert!(read.is_some());
        s.answered(Vec::new()).await.ok().unwrap();
        assert_eq!(
            sent(&mut chain, &mut w),
            [(4, Change::Set(6_000)), (5, Change::Clear)]
        );

        // At the drain of a stop, through the stage of the role: the first row ends after every W of the run.
        let (actor, reports) = mpsc::channel(8);
        let (items, mut chain) = mpsc::channel(64);
        let (_acks, acks_rx) = watch::channel(None);
        let (stopping, stopping_rx) = oneshot::channel();
        let stage = tokio::spawn(stage(
            reports,
            actor.clone(),
            HashMap::new(),
            items,
            acks_rx,
            bare(),
            stopping_rx,
        ));
        let now = now_ms();
        let later = now + 3_600_000;
        for r in [
            gap_end(7, a, false, later, Some(now)),
            gap_end(8, a, true, now - 60_000, None),
            gap_end(9, b, false, now - 60_000, Some(now - 70_000)),
        ] {
            actor.send(r).await.unwrap();
        }
        let mut seen = Vec::new();
        let waited = tokio::time::timeout(DEADLINE, async {
            while !matches!(seen.last(), Some(Item::Session(row, _)) if row.id == SessionId(9)) {
                seen.push(chain.recv().await.unwrap());
            }
        })
        .await;
        assert!(waited.is_ok(), "the row of relay b never went: {seen:?}");
        assert_eq!(finals(&seen).len(), 1, "{seen:?}");
        stopping.send(()).unwrap();
        drop(actor);
        while let Some(item) = chain.recv().await {
            seen.push(item);
        }
        stage.await.unwrap();
        let rows: Vec<(u64, Change)> = seen
            .iter()
            .filter_map(|i| match i {
                Item::Session(row, pos) => Some((row.id.0, *pos)),
                _ => None,
            })
            .collect();
        assert_eq!(
            rows,
            [
                (9, Change::Set(now - 70_000)),
                (7, Change::Set(now)),
                (8, Change::Clear)
            ]
        );
        assert!(
            finals(&seen).iter().all(|(w, ended)| w >= ended),
            "{seen:?}"
        );
    }

    /// The highest W sent before each final row, with the end of that row.
    fn finals(items: &[Item]) -> Vec<(i64, i64)> {
        let mut w = 0;
        let mut out = Vec::new();
        for item in items {
            match item {
                Item::Watermark(ms) => w = w.max(*ms),
                Item::Session(row, _) if row.status != Status::Open => out.push((w, row.ended_ms)),
                _ => {}
            }
        }
        out
    }

    // Property: with the fallback queue held full, a live copy whose id the map does not know is written at once, a
    // history copy waits, and a stop that comes while copies wait for their answer still writes and counts each one.
    // A live copy of an id that waits in the queue, from the same relay, brings the one body: the history copy then
    // becomes a sighting only. Every copy has one verdict, and W never passes a live copy that waits.
    // Source of truth: docs/spec/collect.md#dedupe-map ("When the queue is full, history waits. A live copy never
    // waits"; one body per id), the copies this test sends, and the record read as the admin user.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fallback_full_live_never_waits() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let gate = Arc::new(Semaphore::new(0));
        let mut run = Run::start(&db, 2, Some(Arc::clone(&gate)), Vec::new()).await;
        let events = synthetic(4);
        let (h1, h2, h3, l1) = (&events[0], &events[1], &events[2], &events[3]);
        let now = now_ms();
        run.send(open(1, a, Method::Live, r#"{"limit":0}"#, now))
            .await;
        run.send(open(2, a, Method::Req, "{}", now - 20_000)).await;
        // h1 goes to the read that the gate holds, h2 fills the queue, h3 waits.
        for e in [h1, h2, h3] {
            run.send(copy(e, a, 2, Method::Req, now)).await;
        }
        run.send(copy(l1, a, 1, Method::Live, now)).await;
        run.send(copy(h1, a, 1, Method::Live, now)).await;
        // The history session ended long before W: only its waiting copies hold its final row.
        let ended = now - 10_000;
        run.send(end_with(
            2,
            a,
            Method::Req,
            (ended - 1, ended),
            3,
            BTreeMap::new(),
        ))
        .await;
        run.until(
            "the live copies are written while the read is held",
            || async {
                sightings_of(&db, l1).await == 1
                    && sightings_of(&db, h1).await == 1
                    && w_ms(&db).await >= ended
            },
        )
        .await;
        assert_eq!(sightings_of(&db, h2).await, 0);
        assert_eq!(sightings_of(&db, h3).await, 0);
        assert_eq!(run.metrics.fallback_queue.get(), 2);
        // The final row of the history session waits for its copies.
        assert_eq!(
            count(
                &db,
                "SELECT count() FROM sessions FINAL WHERE id = 2 AND status != 'open'"
            )
            .await,
            0
        );
        assert_eq!(verdicts(&run.metrics, "new"), 2);

        // The stop comes while h1, h2 and h3 wait for their answers.
        run.send(end(1, now, now + 1)).await;
        let (stage, chain, metrics) = run.stop();
        gate.add_permits(16);
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        // One body per id, also for h1 that two sessions had at once; one sighting per (id, relay, method).
        assert_eq!(count(&db, "SELECT count() FROM events").await, 4);
        assert_eq!(count(&db, "SELECT count() FROM sightings").await, 5);
        assert_eq!(
            count(
                &db,
                "SELECT count() FROM sessions FINAL WHERE id = 2 AND status = 'ok'"
            )
            .await,
            1
        );
        assert_eq!(verdicts(&metrics, "new"), 4);
        assert_eq!(verdicts(&metrics, "known"), 1);
        assert_eq!(metrics.fallback_queue.get(), 0);
    }

    // stages::tally_by_path. Property: each copy that the stage sends to the chain counts once in the tally of the stage
    // summary, by how its verdict came: by the map with no read, by a fallback read that found the body, as a new body
    // after a read, or unchecked, a live copy written at once while the fallback queue is full; while copies wait, the
    // summary shows the ids in the queue, the bytes of every waiting copy, and the age of the first. The bodies that no
    // read checked bound the repeated bodies from above. Source of truth: docs/spec/collect.md#dedupe-map ("When the
    // queue is full, history waits. A live copy never waits"; the only source of repeated bodies), docs/spec/cli.md#status
    // ("copies resolved in RAM"), the verdict counter of the stage, the copies this test sends, and `events` read by SQL
    // with its merges stopped. Hostile: a live copy of a stored id while the queue is full. Race: that live copy and the
    // history copy of the same id that waits for its answer. Restricted: the fallback read is held. The stage runs on a
    // clock that the test holds at one instant, and the test reads the summary at that instant: the shares of the last
    // minute hold every copy, whatever time the engines take (#2069: on the wall clock, a wait of over 60 s between the
    // two live copies and the end left them out of `new_ratio`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn tally_by_path() {
        let db = TempDb::new().await;
        db.clickhouse()
            .query("SYSTEM STOP MERGES events")
            .execute()
            .await
            .unwrap();
        let a = relay(&db, "wss://a.example").await;
        let events = synthetic(4);
        let (stored, h2, h3, l1) = (&events[0], &events[1], &events[2], &events[3]);
        let now = now_ms();
        // A first run stores one body.
        let run = Run::start(&db, 8, None, Vec::new()).await;
        run.send(open(1, a, Method::Live, "{}", now)).await;
        run.send(copy(stored, a, 1, Method::Live, now)).await;
        run.send(end_with(
            1,
            a,
            Method::Live,
            (now, now + 1),
            1,
            BTreeMap::new(),
        ))
        .await;
        let (stage, chain, _) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        let gate = Arc::new(Semaphore::new(0));
        let now = now_ms();
        let clock: Arc<dyn chain::Clock> = Arc::new(Manual::new(now));
        let mut run = Run::start_on(&db, 2, Some(Arc::clone(&gate)), Vec::new(), clock, None).await;
        run.send(open(2, a, Method::Live, r#"{"limit":0}"#, now))
            .await;
        run.send(open(3, a, Method::Req, "{}", now - 20_000)).await;
        // `stored` goes to the read that the gate holds, h2 fills the queue, h3 waits.
        for e in [stored, h2, h3] {
            run.send(copy(e, a, 3, Method::Req, now - 5)).await;
        }
        run.send(copy(l1, a, 2, Method::Live, now)).await;
        run.send(copy(stored, a, 2, Method::Live, now)).await;
        let rows = |id: &Event| {
            format!(
                "SELECT count() FROM events WHERE id = unhex('{}')",
                hex::encode(id.id.0)
            )
        };
        run.until(
            "both live copies written while the read is held",
            || async { count(&db, &rows(l1)).await == 1 && count(&db, &rows(stored)).await == 2 },
        )
        .await;
        let c = run.tally.collect(now, &stages::Reading::default());
        assert_eq!(
            (c.stages.dedupe.fallback, c.stages.admission.queue_bytes),
            (2, 3),
            "two ids in the queue, three waiting copies of one byte each"
        );
        assert!(
            c.stages.dedupe.oldest_ms >= 5 && c.stages.admission.oldest_ms >= 5,
            "{c:?}"
        );

        gate.add_permits(16);
        run.until("the answers of the read", || async {
            count(&db, "SELECT count() FROM events").await == 5
        })
        .await;
        // The map knows l1 now: no read.
        run.send(copy(l1, a, 3, Method::Req, now)).await;
        run.send(end_with(
            3,
            a,
            Method::Req,
            (now - 20_000, now),
            4,
            BTreeMap::new(),
        ))
        .await;
        run.send(end_with(
            2,
            a,
            Method::Live,
            (now, now + 1),
            2,
            BTreeMap::new(),
        ))
        .await;
        let tally = run.tally.clone();
        let (stage, chain, metrics) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        let c = tally.collect(now, &stages::Reading::default());
        let (known, new) = (verdicts(&metrics, "known"), verdicts(&metrics, "new"));
        assert_eq!((known, new), (2, 4));
        assert_eq!(tally.copies(), known + new);
        // Of the two copies of known ids, the map answered one (l1) with no read.
        assert_eq!(c.ingest.dedupe_hit_ratio, 0.5);
        assert_eq!(c.stages.admission.new_ratio, 4.0 / 6.0);
        assert_eq!(
            (c.stages.dedupe.fallback, c.stages.admission.queue_bytes),
            (0, 0)
        );
        // Two of the four bodies went unchecked; one of them repeats a stored body.
        assert_eq!(c.ingest.repeated_bodies_ratio, 0.5);
        let repeated = count(&db, "SELECT toUInt64(count() - uniqExact(id)) FROM events").await;
        assert_eq!(repeated, 1);
        assert!(
            c.ingest.repeated_bodies_ratio * 4.0 >= f64::from(u32::try_from(repeated).unwrap())
        );
    }

    // Property: W never passes the receive time of a live copy that waits for its fallback answer, so no epoch
    // claims a live window over a copy that is not in it; once the answer comes, the copy is written and W moves on.
    // Source of truth: the definition of W in docs/spec/collect.md ("the receive time up to which every live row of
    // every relay is in a confirmed epoch"), and the receive time this test gives the copy.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn w_waits_for_a_live_copy_in_the_queue() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let gate = Arc::new(Semaphore::new(0));
        let e = &synthetic(1)[0];
        let now = now_ms();
        let recv = now - 5_000;
        // On the channel before the stage starts, the copy is in the queue before the first tick. Sent later, it
        // finds W already past `recv`: a copy older than W is what the grace of the actors rules out.
        let first = vec![
            open(1, a, Method::Live, "{}", now - 20_000),
            copy(e, a, 1, Method::Live, recv),
        ];
        let mut run = Run::start(&db, 8, Some(Arc::clone(&gate)), first).await;
        run.until("W reaches the live copy that waits", || async {
            w_ms(&db).await >= recv - 1
        })
        .await;
        // Two more epochs: W stays where it is.
        for _ in 0..2 {
            run.acks.changed().await.unwrap();
        }
        assert_eq!(w_ms(&db).await, recv - 1);
        assert_eq!(sightings_of(&db, e).await, 0);

        gate.add_permits(16);
        run.until("the copy is written and W moves past it", || async {
            sightings_of(&db, e).await == 1 && w_ms(&db).await > recv
        })
        .await;
        run.send(end(1, now - 20_000, now)).await;
        let (stage, chain, metrics) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();
        assert_eq!(verdicts(&metrics, "new"), 1);
    }

    // Property: a copy that the actor admitted outside the window or the kinds of its session's filter leaves no
    // row; it counts `out_of_filter` in the final row, which counts it no more in `found`, and in the metric, beside
    // the actor's own reject counts. The verdicts sum to the copies the relay sent.
    // Source of truth: NIP-01 (`since` and `until` both included, `kinds`), docs/spec/collect.md#verification
    // ("an event that does not match the request (`out_of_filter`)"), docs/spec/code.md#admitted (the admission stage
    // decides it), and the copies this test sends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn out_of_filter_counted() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let run = Run::start(&db, 8, None, Vec::new()).await;
        let (since, until) = (SYNTHETIC_BASE + 10, SYNTHETIC_BASE + 19);
        // One event at each second: `synthetic_at(1, t)` is the same author and kind at `t`.
        let at = |t: u64| synthetic_at(1, t).remove(0);
        let (inside, edge, before, after) = (at(since), at(until), at(since - 1), at(until + 1));
        let asked = inside.kind.0;
        let kind = synthetic_at(8, since)
            .into_iter()
            .find(|e| e.kind.0 != asked)
            .unwrap();
        assert!((since..=until).contains(&kind.created_at));
        let filter = format!(r#"{{"since":{since},"until":{until},"kinds":[{asked}]}}"#);
        let now = now_ms();
        run.send(open(3, a, Method::Req, &filter, now)).await;
        let sent = [&inside, &edge, &before, &after, &kind];
        for e in sent {
            run.send(copy(e, a, 3, Method::Req, now)).await;
        }
        // The actor admitted the five copies and rejected one more message.
        let actor_rejects = BTreeMap::from([("bad_sig".to_owned(), 1)]);
        run.send(end_with(3, a, Method::Req, (now, now), 5, actor_rejects))
            .await;
        let (stage, chain, metrics) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        let kept = 2;
        assert_eq!(count(&db, "SELECT count() FROM events").await, kept);
        for e in [&before, &after, &kind] {
            assert_eq!(sightings_of(&db, e).await, 0);
        }
        let (found, out, bad_sig): (u64, u32, u32) = db
            .clickhouse()
            .query(
                "SELECT found, rejected['out_of_filter'], rejected['bad_sig'] FROM sessions FINAL \
                 WHERE id = 3 AND status = 'ok'",
            )
            .fetch_one()
            .await
            .unwrap();
        assert_eq!((found, out, bad_sig), (kept, 3, 1));
        assert_eq!(verdicts(&metrics, "out_of_filter"), 3);
        assert_eq!(verdicts(&metrics, "bad_sig"), 1);
        let all: u64 = ["new", "known", "out_of_filter", "bad_sig"]
            .iter()
            .map(|r| verdicts(&metrics, r))
            .sum();
        assert_eq!(all, u64::try_from(sent.len()).unwrap() + 1);
    }

    // Property: the end of a body fetch (`Fetched`) and the report of a NIP-77 piece (`Piece`) write nothing and
    // count no verdict: through the stage and the chain as the user `collect`, with its grants, the record holds the
    // copy of the fetch and the two session rows only, and no sighting of the ids the fetch did not get.
    // Source of truth: the reports this test sends; the record read as the admin user.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_and_piece_write_nothing() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let run = Run::start(&db, 8, None, Vec::new()).await;
        let events = synthetic(3);
        let now = now_ms();
        run.send(open(5, a, Method::Neg, "{}", now)).await;
        run.send(Report::Piece {
            session: SessionId(5),
            window: Window {
                t_from: SYNTHETIC_BASE,
                t_to: SYNTHETIC_BASE + 3_600,
            },
            count: Some(3),
            need: 3,
            have: 0,
        })
        .await;
        run.send(end_with(5, a, Method::Neg, (now, now), 0, BTreeMap::new()))
            .await;
        run.send(open(4, a, Method::Req, "{}", now)).await;
        run.send(copy(&events[0], a, 4, Method::Req, now)).await;
        run.send(Report::Fetched {
            session: SessionId(4),
            relay: a,
            missed: vec![events[1].id],
            unsent: vec![events[2].id],
            refused: true,
            budget: false,
        })
        .await;
        run.send(end_with(4, a, Method::Req, (now, now), 1, BTreeMap::new()))
            .await;
        let (stage, chain, metrics) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        assert_eq!(count(&db, "SELECT count() FROM events").await, 1);
        assert_eq!(count(&db, "SELECT count() FROM sightings").await, 1);
        assert_eq!(sightings_of(&db, &events[0]).await, 1);
        assert_eq!(
            count(
                &db,
                "SELECT count() FROM sessions FINAL WHERE status = 'ok'"
            )
            .await,
            2
        );
        assert_eq!(verdicts(&metrics, "new"), 1);
    }

    // Property: an id whose body is stored but which the map of this run does not know (a restart) is known by the
    // fallback read on the `events` key, run as the user `collect`: the copy writes a sighting and no second body.
    // Source of truth: docs/spec/collect.md#dedupe-map ("A found id is a known copy"), the grants of the user
    // `collect` (docs/spec/code.md#roles), and `count()` of `events` without FINAL, which shows a repeated body row
    // before any merge.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stored_id_is_known_after_restart() {
        let db = TempDb::new().await;
        let (a, b) = (
            relay(&db, "wss://a.example").await,
            relay(&db, "wss://b.example").await,
        );
        let e = &synthetic(1)[0];
        for (relay, session) in [(a, 4), (b, 5)] {
            let run = Run::start(&db, 8, None, Vec::new()).await;
            let now = now_ms();
            run.send(open(session, relay, Method::Live, "{}", now))
                .await;
            run.send(copy(e, relay, session, Method::Live, now)).await;
            run.send(end(session, now, now + 1)).await;
            let (stage, chain, metrics) = run.stop();
            stage.await.unwrap();
            chain.await.unwrap().unwrap();
            let result = if relay == a { "new" } else { "known" };
            assert_eq!(verdicts(&metrics, result), 1, "{result}");
        }
        assert_eq!(count(&db, "SELECT count() FROM events").await, 1);
        assert_eq!(sightings_of(&db, e).await, 2);
    }

    /// What the stage got from the actors: the open of each session and the check of each admitted copy.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Saw {
        Open(RelayId, Method),
        Copy(RelayId, EventId, Check),
    }

    /// The session ids of the actors of a test: 1,000 and up, apart from the ids that the tests write by hand.
    #[derive(Default)]
    struct Counter(AtomicU64);

    impl Ids for Counter {
        fn next(&self) -> Pin<Box<dyn Future<Output = SessionId> + Send + '_>> {
            let id = 1_000 + self.0.fetch_add(1, Ordering::Relaxed);
            Box::pin(async move { SessionId(id) })
        }
    }

    /// Real actors of the relays of a replay server, as the role starts them: each admits its copies with `policy`
    /// and with `fingerprints` of the map of the run's stage. Their reports reach the stage through a task that
    /// notes what the stage gets.
    struct Actors {
        shared: Shared<Resolver>,
        pool: Pool,
        sink: mpsc::Sender<Report>,
        saw: mpsc::UnboundedReceiver<Saw>,
        log: Vec<Saw>,
        handles: Vec<actor::Handle>,
        tee: JoinHandle<()>,
    }

    impl Actors {
        fn new(run: &Run, net: &bigbrotr_replay::Handle, policy: KindPolicy) -> Actors {
            let names: Vec<String> = (0..net.urls().len())
                .map(|i| format!("r{i}.replay.test=127.0.0.1"))
                .collect();
            let resolver = Resolver {
                host: HostResolver::from_host().unwrap(),
                fixed: super::super::fixed(true, Some(&names.join(","))),
            };
            let clock: Arc<dyn Clock> = Arc::new(TokioClock::default());
            let shared = Shared {
                guard: Guard::default(),
                resolver: Arc::new(resolver),
                table: Table::new(Arc::clone(&clock), &NetMetrics::default()),
                clock,
                ids: Arc::new(Counter::default()),
                limits: Limits::start(MAX_EVENT_SIZE),
                policy: Arc::new(policy),
                fingerprints: fingerprints(&run.map),
                verify: bigbrotr_net::verify::Verify::per_core(),
                bandwidth: None,
                samples: false,
                evidence: false,
            };
            let (sink, mut reports) = mpsc::channel(64);
            let (noted, saw) = mpsc::unbounded_channel();
            let stage = run.actor.clone();
            let tee = tokio::spawn(async move {
                while let Some(r) = reports.recv().await {
                    let note = match &r {
                        Report::SessionOpen(o) => Some(Saw::Open(o.relay, o.method)),
                        Report::Copy { copy, .. } => {
                            Some(Saw::Copy(copy.relay(), copy.event().id, copy.check()))
                        }
                        _ => None,
                    };
                    if let Some(n) = note {
                        noted.send(n).unwrap();
                    }
                    stage.send(r).await.unwrap();
                }
            });
            let pool = Pool::new(1 << 26, 1 << 26, 1 << 26);
            pool.credit().set(1 << 26);
            Actors {
                shared,
                pool,
                sink,
                saw,
                log: Vec::new(),
                handles: Vec::new(),
                tee,
            }
        }

        /// The actor of relay `i` of `net`; `gap_from_ms` as the role gives it after a restart: its first `REQ` asks
        /// the stored events from then on.
        async fn spawn(
            &mut self,
            db: &TempDb,
            net: &bigbrotr_replay::Handle,
            i: usize,
            gap_from_ms: Option<i64>,
        ) -> RelayId {
            let url = format!("ws://r{i}.replay.test:{}", net.addr(i).port());
            let id = relay(db, &url).await;
            self.handles.push(actor::spawn(
                id,
                canonical(&url).unwrap(),
                gap_from_ms,
                self.shared.clone(),
                self.pool.clone(),
                self.sink.clone(),
            ));
            id
        }

        /// Waits until the stage got `want`.
        async fn until(&mut self, what: &str, want: Saw) {
            let got = tokio::time::timeout(DEADLINE, async {
                while !self.log.contains(&want) {
                    let next = self.saw.recv().await.unwrap();
                    self.log.push(next);
                }
            })
            .await;
            assert!(got.is_ok(), "not reached: {what}");
        }

        /// Every actor stops clean and ends, so each session has its final row; returns what the stage got.
        async fn stop(mut self) -> Vec<Saw> {
            for h in &self.handles {
                h.stop(Stop::Clean);
            }
            for h in self.handles {
                h.join().await;
            }
            drop(self.sink);
            self.tee.await.unwrap();
            while let Ok(n) = self.saw.try_recv() {
                self.log.push(n);
            }
            self.log
        }
    }

    fn replay_config(corpus: Vec<Event>, relays: usize, hostile: Vec<Hostile>) -> Config {
        Config {
            corpus,
            relays,
            rate: Rate::off(),
            hostile,
            classes: Vec::new(),
            served_log: None,
        }
    }

    /// `e` under `kind`, with the id of its new content and the signature of the old one: a false signature.
    fn as_kind(e: &Event, kind: u16) -> Event {
        let mut e = e.clone();
        e.kind = Kind(kind);
        e.id = e.computed_id();
        e
    }

    /// The sum of `key` in the `rejected` map of the final rows.
    async fn rejected(db: &TempDb, key: &str) -> u64 {
        db.clickhouse()
            .query("SELECT sum(rejected[?]) FROM sessions FINAL WHERE status != 'open'")
            .bind(key)
            .fetch_one()
            .await
            .unwrap()
    }

    // Property: the lookup of the actors never waits on the stage: while the stage holds the map to change it, the
    // lookup answers `None` at once, and `None` gets the full check, which is right for every copy. Else it gives the
    // fingerprint of the verified signature of a known id, and `None` for an id that the map does not know or knows
    // only as skipped (no signature of it was checked).
    // Source of truth: docs/spec/collect.md#verification (steps 7 and 8, the fingerprint is set when a signature
    // passes the full check), docs/spec/code.md#interfaces (`Fingerprints`: RAM only, `None` gets the full check), and
    // the fingerprint that `admit` gave the copy.
    #[test]
    fn lookup_never_waits() {
        let map: SharedMap = Arc::default();
        let lookup = fingerprints(&map);
        let events = synthetic(3);
        let Report::Copy { copy: known, .. } = copy(&events[0], RelayId(1), 1, Method::Live, 0)
        else {
            panic!("no copy");
        };
        assert_eq!(write_map(&map).enter(&known, 1, Hold::Arrival), Seen::New);
        let id = known.event().id;
        assert_eq!(lookup(&id), Some(known.fingerprint()));
        let held = write_map(&map);
        assert_eq!(lookup(&id), None);
        drop(held);
        assert_eq!(lookup(&id), Some(known.fingerprint()));
        assert_eq!(lookup(&events[1].id), None);
        let skipped = as_kind(&events[2], 20_001);
        assert!(write_map(&map).skip(&skipped, 0));
        assert_eq!(lookup(&skipped.id), None);
    }

    // Property: each copy is stored at the level of its kind in the policy that the actors admit with: `events`
    // holds levels 30, 20 and 10, with the signature but no content at `lean` and neither at `meta`; a kind at `skip`
    // is counted `skipped` before any check, so its copy with a false signature is never `bad_sig`, and leaves no
    // row. Real actors of a replay relay, the stage, and the chain as the user `collect`.
    // Source of truth: docs/spec/collect.md#verification (`skipped` counted before any check), the comments of the
    // `events` columns in docs/spec/data.md (zeros at meta, '' at lean and meta), and the events this test publishes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn levels_applied() {
        let db = TempDb::new().await;
        let net = Server::spawn(replay_config(Vec::new(), 1, Vec::new()))
            .await
            .unwrap();
        let level = |kind: u16| match kind {
            6 => Level::Lean,
            7 => Level::Meta,
            1111 => Level::Skip,
            _ => Level::Full,
        };
        let rules: Vec<(Selector, Level)> = [6, 7, 1111]
            .into_iter()
            .map(|k| (Selector::Kind(Kind(k)), level(k)))
            .collect();
        let policy = KindPolicy::new(&rules, Level::Full).unwrap();
        let events = synthetic(16);
        for k in [1, 6, 7, 1111] {
            assert!(events.iter().any(|e| e.kind.0 == k), "no kind {k}");
        }
        let mut run = Run::start(&db, 8, None, Vec::new()).await;
        let mut actors = Actors::new(&run, &net, policy);
        let a = actors.spawn(&db, &net, 0, None).await;
        actors
            .until("the live session opens", Saw::Open(a, Method::Live))
            .await;
        let false_sig = as_kind(&synthetic_at(1, SYNTHETIC_BASE + 1_000)[0], 1111);
        for e in events.iter().chain([&false_sig]) {
            net.publish(0, e.clone());
        }
        let kept = events.iter().filter(|e| e.kind.0 != 1111).count();
        let kept = u64::try_from(kept).unwrap();
        run.until("every kept copy is a sighting", || async {
            count(&db, "SELECT count() FROM sightings").await == kept
        })
        .await;
        let saw = actors.stop().await;
        let (stage, chain, metrics) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        let rows: Vec<(u16, i8, u8, u8)> = db
            .clickhouse()
            .query(
                "SELECT DISTINCT kind, CAST(level, 'Int8'), content != '', sig != unhex(repeat('00', 64)) \
                 FROM events ORDER BY kind",
            )
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(rows, [(1, 30, 1, 1), (6, 20, 0, 1), (7, 10, 0, 0)]);
        assert_eq!(count(&db, "SELECT count() FROM events").await, kept);
        let skipped = events.iter().filter(|e| e.kind.0 == 1111).count() + 1;
        let skipped = u64::try_from(skipped).unwrap();
        assert_eq!(rejected(&db, "skipped").await, skipped);
        assert_eq!(rejected(&db, "bad_sig").await, 0);
        assert_eq!(verdicts(&metrics, "skipped"), skipped);
        assert_eq!(verdicts(&metrics, "bad_sig"), 0);
        assert_eq!(verdicts(&metrics, "new"), kept);
        // No copy of a skipped kind reached the stage.
        let copies = saw.iter().filter(|s| matches!(s, Saw::Copy(..))).count();
        assert_eq!(u64::try_from(copies).unwrap(), kept);
    }

    // Property: the actors read the fingerprints of the stage's map. An id that one relay brought and the stage
    // entered: its equal copy from a second relay takes `Check::Fingerprint` and writes a sighting only; the forged
    // copy of `ForgedCopy` (the same id, another signature) gets the full check, counts `bad_sig` and writes nothing;
    // the true signature over changed content counts `bad_id`, as the id is computed again for a known id too. One
    // body, one sighting per relay.
    // Source of truth: docs/spec/collect.md#verification (steps 6 to 8), the mode text of `Hostile::ForgedCopy`
    // (valid, then another, invalid signature), docs/spec/code.md#replay (its row: no sighting), the copies this
    // test publishes; `count()` without FINAL shows a repeated body row before a merge.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn fingerprint_path() {
        let db = TempDb::new().await;
        let events = synthetic(2);
        let (e, marker) = (&events[0], &events[1]);
        let net = Server::spawn(replay_config(vec![e.clone()], 2, vec![Hostile::ForgedCopy]))
            .await
            .unwrap();
        let gap = Some(i64::try_from(SYNTHETIC_BASE).unwrap() * 1_000);
        let mut run = Run::start(&db, 8, None, Vec::new()).await;
        let mut actors = Actors::new(&run, &net, KindPolicy::all(Level::Full));
        let first = actors.spawn(&db, &net, 0, gap).await;
        actors
            .until("the first copy", Saw::Copy(first, e.id, Check::Full))
            .await;
        run.until("the first copy is a sighting", || async {
            sightings_of(&db, e).await == 1
        })
        .await;
        let forging = actors.spawn(&db, &net, 2, gap).await;
        actors
            .until(
                "the valid copy of the forging relay",
                Saw::Copy(forging, e.id, Check::Fingerprint),
            )
            .await;
        let second = actors.spawn(&db, &net, 1, gap).await;
        actors
            .until(
                "the copy of the second relay",
                Saw::Copy(second, e.id, Check::Fingerprint),
            )
            .await;
        actors
            .until("the live session opens", Saw::Open(second, Method::Live))
            .await;
        let mut changed = e.clone();
        changed.content.push('!');
        net.publish(1, changed);
        // One socket keeps its order: the marker comes after the changed copy was counted.
        net.publish(1, marker.clone());
        actors
            .until("the marker", Saw::Copy(second, marker.id, Check::Full))
            .await;
        run.until("every admitted copy is a sighting", || async {
            sightings_of(&db, e).await == 3 && sightings_of(&db, marker).await == 1
        })
        .await;
        let saw = actors.stop().await;
        let (stage, chain, metrics) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        let of_e: Vec<(RelayId, Check)> = saw
            .iter()
            .filter_map(|s| match *s {
                Saw::Copy(relay, id, check) if id == e.id => Some((relay, check)),
                _ => None,
            })
            .collect();
        assert_eq!(
            of_e,
            [
                (first, Check::Full),
                (forging, Check::Fingerprint),
                (second, Check::Fingerprint)
            ]
        );
        assert_eq!(count(&db, "SELECT count() FROM events").await, 2);
        assert_eq!(sightings_of(&db, e).await, 3);
        assert_eq!(rejected(&db, "bad_sig").await, 1);
        assert_eq!(rejected(&db, "bad_id").await, 1);
        assert_eq!(verdicts(&metrics, "new"), 2);
        assert_eq!(verdicts(&metrics, "known"), 2);
        assert_eq!(verdicts(&metrics, "bad_sig"), 1);
        assert_eq!(verdicts(&metrics, "bad_id"), 1);
    }

    // Property: one oversized event that a relay sends compact and with escapes, before the answer to each `REQ`, is
    // one `too_large:<kind>` count per copy in the session rows, under its own kind, and one `too_large` count per
    // copy in `bb_bigbrotr_admitted_total`; no copy leaves a row. Two relays, two kinds.
    // Source of truth: docs/spec/collect.md#verification (step 5: the canonical size, never the bytes as received;
    // counted per kind), the mode text of `Hostile::OversizedTwoForms` (two messages per `REQ`), and the `REQ`s that
    // the replay server counted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn too_large_per_kind() {
        let db = TempDb::new().await;
        let kinds = [1_u16, 30_023];
        let hostile = kinds
            .iter()
            .map(|&k| Hostile::OversizedTwoForms {
                kind: Kind(k),
                created_at: SYNTHETIC_BASE,
            })
            .collect();
        let net = Server::spawn(replay_config(Vec::new(), 0, hostile))
            .await
            .unwrap();
        let mut run = Run::start(&db, 8, None, Vec::new()).await;
        let mut actors = Actors::new(&run, &net, KindPolicy::all(Level::Full));
        for i in 0..kinds.len() {
            actors.spawn(&db, &net, i, None).await;
        }
        run.until("both relays sent both forms", || async {
            let mut done = true;
            for k in kinds {
                done &= rejected(&db, &format!("too_large:{k}")).await >= 2;
            }
            done
        })
        .await;
        actors.stop().await;
        let (stage, chain, metrics) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        let mut all = 0;
        for (i, k) in kinds.iter().enumerate() {
            let sent = 2 * u64::try_from(net.counters(i).reqs.len()).unwrap();
            assert_eq!(rejected(&db, &format!("too_large:{k}")).await, sent, "{k}");
            all += sent;
        }
        assert_eq!(rejected(&db, "too_large").await, 0);
        assert_eq!(verdicts(&metrics, "too_large"), all);
        assert_eq!(count(&db, "SELECT count() FROM events").await, 0);
    }

    // Property: the start load holds each id of the last 48 h as an id that arrives (fill rule 1), to 48 h after the
    // load, and keeps no window: the id is known until the second before that end, and the first expiry from that
    // second removes it, which no open window that covers its `created_at` would. An id older than 48 h is not loaded.
    // Source of truth: docs/spec/collect.md#start-stop-crash (step 4: "they hold for 48 h, as the ids that arrive")
    // and #dedupe-map (fill rule 1); the bodies this test writes and their times.
    #[tokio::test]
    async fn start_load_held_by_arrival() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let now = now_ms();
        let now_s = u64::try_from(now / 1_000).unwrap();
        let fresh = synthetic_at(1, now_s - 3_600).remove(0);
        let old = synthetic_at(1, now_s - 49 * 3_600).remove(0);
        let run = Run::start(&db, 8, None, Vec::new()).await;
        run.send(open(1, a, Method::Live, "{}", now)).await;
        run.send(copy(&fresh, a, 1, Method::Live, now)).await;
        run.send(copy(&old, a, 1, Method::Live, now)).await;
        run.send(end_with(
            1,
            a,
            Method::Live,
            (now, now + 1),
            2,
            BTreeMap::new(),
        ))
        .await;
        let (stage, chain, _) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        let store = db.store_as("collect").await;
        let loaded_at = now_ms();
        let mut map = load_map(&store, loaded_at, true).await.unwrap();
        assert!(map.known_id(&fresh.id).is_some());
        assert!(map.known_id(&old.id).is_none(), "an id older than 48 h");
        let end = (loaded_at + MAP_HOLD_MS).div_euclid(1_000) * 1_000;
        map.expire(end - 1_000);
        assert!(map.known_id(&fresh.id).is_some(), "the second before 48 h");
        map.expire(end);
        assert!(map.known_id(&fresh.id).is_none(), "held by a window");
    }

    // Property: the need list of a NIP-77 piece splits by the dedupe map. An id whose body is stored (the start
    // loaded it, as the user `collect`) or in an epoch not yet acknowledged is one `KnownId` held by its session, with
    // the `created_at` and kind of its body; a skipped id is present and gets nothing; every other id is one `wanted`
    // row of the session's relay, also when the list names it twice, on disk before the stage takes its next report.
    // No `neg` sighting goes to the chain.
    // Source of truth: docs/spec/collect.md#nip77 ("need"), #dedupe-map (a skipped id: no `neg` sighting, no wanted
    // row), docs/spec/code.md#interfaces (`KnownId`), the `wanted` rows read back, and the ids this test sends.
    // One thread: a write that the stage starts and does not await cannot end before `report` returns, so the flag
    // that the end of the write sets tells "on disk before the next report" from "on disk later".
    #[tokio::test]
    async fn need_split() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let now = now_ms();
        // Of now: the start loads the ids of the last 48 h.
        let events = synthetic_at(4, u64::try_from(now / 1_000).unwrap());
        let (stored, fresh) = (&events[0], &events[1]);
        let run = Run::start(&db, 8, None, Vec::new()).await;
        run.send(open(1, a, Method::Live, "{}", now)).await;
        run.send(copy(stored, a, 1, Method::Live, now)).await;
        run.send(end_with(
            1,
            a,
            Method::Live,
            (now, now + 1),
            1,
            BTreeMap::new(),
        ))
        .await;
        let (stage, chain, _) = run.stop();
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        let store = Arc::new(db.store_as("collect").await);
        let map = load_map(&store, now_ms(), true).await.unwrap();
        // No chain takes the rows: the epoch of `fresh` is never acknowledged. With no room in the fallback queue its
        // live copy is written at once, so the map knows it before the next report.
        let (items, mut rows) = mpsc::channel(64);
        let written = Arc::new(AtomicU64::new(0));
        let write = want_of(Arc::clone(&store));
        let ended = Arc::clone(&written);
        let want: Want = Arc::new(move |relay, ids| {
            let (write, ended) = (Arc::clone(&write), Arc::clone(&ended));
            Box::pin(async move {
                write(relay, ids).await;
                ended.fetch_add(1, Ordering::SeqCst);
            })
        });
        let mut s = Stage::new(
            items,
            HashMap::new(),
            Admission {
                read: read_of(Arc::clone(&store)),
                want,
                announcers: announcers_of(Arc::clone(&store)),
                metrics: AdmitMetrics::default(),
                queue_max: 0,
                map: Arc::new(RwLock::new(map)),
                hub: None,
                refused: None,
                board: Board::default(),
                shares: Shares::default(),
                tally: stages::Tally::default(),
                evidence: None,
                provenance: true,
                clock: Arc::new(chain::Wall),
            },
        );
        let skipped = as_kind(&events[2], 20_001);
        assert!(write_map(&s.map).skip(&skipped, now));
        let (unknown, made_up) = (events[3].id, EventId([7; 32]));
        let reports = [
            open(2, a, Method::Live, "{}", now),
            copy(fresh, a, 2, Method::Live, now),
            open(3, a, Method::Neg, "{}", now),
        ];
        for r in reports {
            assert!(s.report(r).await.is_ok());
        }
        let need = Report::Need {
            session: SessionId(3),
            ids: vec![stored.id, unknown, fresh.id, skipped.id, made_up, unknown],
        };
        assert!(s.report(need).await.is_ok());
        assert_eq!(
            written.load(Ordering::SeqCst),
            1,
            "one write, ended when report returns"
        );
        let mut wanted: Vec<(EventId, i16)> = store
            .wanted(a, &[stored.id, unknown, fresh.id, skipped.id, made_up])
            .await
            .unwrap()
            .into_iter()
            .map(|w| (EventId(w.key.id), w.attempts))
            .collect();
        wanted.sort_unstable();
        let mut want = vec![(unknown, 0), (made_up, 0)];
        want.sort_unstable();
        assert_eq!(wanted, want);
        let held: Vec<(EventId, u64, Kind)> = s.sessions[&SessionId(3)]
            .announced
            .iter()
            .map(|k| (k.id(), k.created_at(), k.kind()))
            .collect();
        assert_eq!(
            held,
            [
                (stored.id, stored.created_at, stored.kind),
                (fresh.id, fresh.created_at, fresh.kind)
            ]
        );
        drop(s);
        let mut sent = Vec::new();
        while let Some(item) = rows.recv().await {
            sent.push(item);
        }
        assert!(
            !sent.iter().any(|i| matches!(i, Item::Announced { .. })),
            "{sent:?}"
        );
        assert!(
            sent.iter()
                .any(|i| matches!(i, Item::Copy(c, Seen::New, _) if c.event().id == fresh.id))
        );
    }

    // Property: a stop that comes while the `wanted` write of a need list waits for PostgreSQL loses no announcement:
    // the stage writes the rows, then the final row of the session, and ends.
    // Source of truth: docs/spec/collect.md#nip77 (the wanted row is the pending sighting, on disk, so a crash does
    // not lose the announcement), docs/spec/collect.md#live (the clean stop closes every session), and the rows read
    // back.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn need_written_through_a_stop() {
        let db = TempDb::new().await;
        let a = relay(&db, "wss://a.example").await;
        let gate = Arc::new(Semaphore::new(0));
        let run = Run::start(&db, 8, Some(Arc::clone(&gate)), Vec::new()).await;
        let now = now_ms();
        let ids = vec![EventId([1; 32]), EventId([2; 32])];
        run.send(open(4, a, Method::Neg, "{}", now)).await;
        run.send(Report::Need {
            session: SessionId(4),
            ids: ids.clone(),
        })
        .await;
        run.send(end_with(4, a, Method::Neg, (now, now), 0, BTreeMap::new()))
            .await;
        let (stage, chain, _) = run.stop();
        gate.add_permits(16);
        stage.await.unwrap();
        chain.await.unwrap().unwrap();

        let store = db.store_as("collect").await;
        let wanted: Vec<EventId> = store
            .wanted(a, &ids)
            .await
            .unwrap()
            .into_iter()
            .map(|w| EventId(w.key.id))
            .collect();
        assert_eq!(wanted, ids);
        assert_eq!(
            count(
                &db,
                "SELECT count() FROM sessions FINAL WHERE id = 4 AND status = 'ok'"
            )
            .await,
            1
        );
        assert_eq!(count(&db, "SELECT count() FROM sightings").await, 0);
    }

    /// The hold of each copy in the dedupe map by its method and its session (docs/spec/collect.md#dedupe-map, fill
    /// rules 1 and 2; #2070).
    mod dedupe {
        use bigbrotr_store::dedupe::{Hold, Map, Seen, Window as MapWindow, WindowId};

        use super::*;

        const HOUR_MS: i64 = 3_600_000;

        /// The sessions of `a` in a stage on a clock held at `now`. The runner runs session 3, a paged walk, and
        /// session 4, a NIP-77 session whose body fetch sends `req` copies of it. Session 2 is live and session 5 the
        /// recovery `req` of the live socket: no runner names them. The map holds a window over `[from, to)` of
        /// `created_at`, the window of the walk and of the NIP-77 session.
        struct Sessions {
            run: Run,
            clock: Manual,
            hub: Hub,
            _toward: mpsc::UnboundedReceiver<Toward>,
            window: WindowId,
        }

        async fn sessions(db: &TempDb, a: RelayId, now: i64, (from, to): (u64, u64)) -> Sessions {
            let clock = Manual::new(now);
            let (hub, toward) = Hub::new();
            let run = Run::start_on(
                db,
                8,
                None,
                Vec::new(),
                Arc::new(clock.clone()),
                Some(hub.clone()),
            )
            .await;
            let read = MapWindow::read(&db.store_as("collect").await, from, to, &[a], true)
                .await
                .unwrap();
            let window = write_map(&run.map).load_window(read);
            hub.run(SessionId(3), a, false);
            hub.run(SessionId(4), a, true);
            run.send(open(2, a, Method::Live, "{}", now)).await;
            run.send(open(3, a, Method::Req, "{}", now)).await;
            run.send(open(4, a, Method::Neg, "{}", now)).await;
            run.send(open(5, a, Method::Req, "{}", now)).await;
            Sessions {
                run,
                clock,
                hub,
                _toward: toward,
                window,
            }
        }

        fn known(map: &SharedMap, e: &Event) -> bool {
            matches!(read_map(map).lookup(&e.id), Seen::Known { .. })
        }

        /// Expires the map at `from` and then 2 s later at each acknowledged epoch, until no id of `gone` is known:
        /// an id whose epoch is not acknowledged yet stays to the next pass. Gives the time of the last pass.
        async fn expire_until_gone(run: &mut Run, from: i64, gone: &[&Event]) -> i64 {
            let map = Arc::clone(&run.map);
            let at = std::sync::atomic::AtomicI64::new(from);
            run.until("the history ids out of the map", || async {
                let t = at.fetch_add(2_000, std::sync::atomic::Ordering::SeqCst);
                write_map(&map).expire(t);
                gone.iter().all(|e| !known(&map, e))
            })
            .await;
            at.load(std::sync::atomic::Ordering::SeqCst)
        }

        // dedupe::history_copy_holds_by_window (#2070). Property: a history copy of a new id, a page of a paged walk
        // or a body of the fetch of a NIP-77 session, holds the id only while its window is open and its epoch is
        // not acknowledged: after the window closes the id leaves at the first expiry after that acknowledgement,
        // with the clock moved 47 h; so does a stored id that the window loaded and a history copy found known. A
        // `live` copy and a recovery `req` copy of other ids, and a live copy of another loaded id, hold theirs to 48 h
        // after their arrival, and no longer. Source of truth: docs/spec/collect.md#dedupe-map, fill rules 1 ("live and
        // the recovery after a reconnection", 48 h of arrival) and 2 (the windows the scheduler has open); the receive
        // times and the sessions this test gives; `events` read by SQL. Race: an expiry that comes before the epoch of
        // the history copies is acknowledged keeps them (`expire_until_gone`). Restricted: the window closes while the
        // stage holds no copy. Hostile: the recovery `req` and the walk come on the same relay and method; only the
        // session tells them apart.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn history_copy_holds_by_window() {
            let db = TempDb::new().await;
            let a = relay(&db, "wss://a.example").await;
            let events = synthetic(6);
            let (walked, fetched, live, recovered) =
                (&events[0], &events[1], &events[2], &events[3]);
            let (loaded, loaded_live) = (&events[4], &events[5]);
            // A first run stores the two bodies that the window loads from the record.
            let first = Run::start(&db, 8, None, Vec::new()).await;
            let then = now_ms();
            first.send(open(1, a, Method::Live, "{}", then)).await;
            for e in [loaded, loaded_live] {
                first.send(copy(e, a, 1, Method::Live, then)).await;
            }
            first
                .send(end_with(
                    1,
                    a,
                    Method::Live,
                    (then, then + 1),
                    2,
                    BTreeMap::new(),
                ))
                .await;
            let (stage, chain, _) = first.stop();
            stage.await.unwrap();
            chain.await.unwrap().unwrap();

            let from = events.iter().map(|e| e.created_at).min().unwrap();
            let to = events.iter().map(|e| e.created_at).max().unwrap() + 1;
            let now = now_ms();
            let Sessions {
                mut run, window, ..
            } = sessions(&db, a, now, (from, to)).await;
            run.send(copy(walked, a, 3, Method::Req, now)).await;
            run.send(copy(fetched, a, 4, Method::Req, now)).await;
            run.send(copy(live, a, 2, Method::Live, now)).await;
            run.send(copy(recovered, a, 5, Method::Req, now)).await;
            run.send(copy(loaded, a, 3, Method::Req, now)).await;
            run.send(copy(loaded_live, a, 2, Method::Live, now)).await;
            run.until("four new bodies written", || async {
                count(&db, "SELECT count() FROM events").await == 6
            })
            .await;
            // The window is open: every id stays 47 h on.
            write_map(&run.map).expire(now + 47 * HOUR_MS);
            for e in &events {
                assert!(known(&run.map, e), "{}", hex::encode(e.id.0));
            }

            write_map(&run.map).close_window(window);
            let last =
                expire_until_gone(&mut run, now + 47 * HOUR_MS, &[walked, fetched, loaded]).await;
            assert!(last < now + 48 * HOUR_MS);
            let held = [live, recovered, loaded_live];
            assert!(held.iter().all(|e| known(&run.map, e)));
            // The second 48 h after their arrival ends the hold of the live and the recovery copies.
            write_map(&run.map).expire(now + 48 * HOUR_MS - 1_000);
            assert!(held.iter().all(|e| known(&run.map, e)));
            write_map(&run.map).expire(now + 48 * HOUR_MS);
            assert!(held.iter().all(|e| !known(&run.map, e)));
            assert_eq!(
                (
                    verdicts(&run.metrics, "new"),
                    verdicts(&run.metrics, "known")
                ),
                (4, 2)
            );
            let (stage, chain, _) = run.stop();
            stage.await.unwrap();
            chain.await.unwrap().unwrap();
        }

        // dedupe::late_history_copy_after_window (#2070). Property: once the window of a history copy has closed and
        // its id has left the map, a second history copy of that id, from another relay, is `Unsure`; the fallback
        // read finds the stored body, so the copy is a sighting only and no second body is stored; the map then holds
        // the id 1 h as a stray. Source of truth: docs/spec/collect.md#dedupe-map ("A copy whose id is not in the map
        // [...] goes to one batched read on the `events` key"; "A found id is a known copy [...] enters the map for
        // 1 h"); `events` and `sightings` read by SQL with the merges of `events` stopped, so a second body would be a
        // second row. Hostile: the late copy carries a stored id that the map no longer knows. Race: the clock of the
        // stage moves 47 h before the late copy. Restricted: no window is open.
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn late_history_copy_after_window() {
            let db = TempDb::new().await;
            db.clickhouse()
                .query("SYSTEM STOP MERGES events")
                .execute()
                .await
                .unwrap();
            let (a, b) = (
                relay(&db, "wss://a.example").await,
                relay(&db, "wss://b.example").await,
            );
            let events = synthetic(1);
            let walked = &events[0];
            let now = now_ms();
            let Sessions {
                mut run,
                clock,
                hub,
                window,
                ..
            } = sessions(&db, a, now, (walked.created_at, walked.created_at + 1)).await;
            run.send(copy(walked, a, 3, Method::Req, now)).await;
            run.until("the body written", || async {
                count(&db, "SELECT count() FROM events").await == 1
            })
            .await;
            write_map(&run.map).close_window(window);
            let last = expire_until_gone(&mut run, now + 47 * HOUR_MS, &[walked]).await;
            assert_eq!(read_map(&run.map).lookup(&walked.id), Seen::Unsure);

            clock.set(last);
            hub.run(SessionId(6), b, false);
            run.send(open(6, b, Method::Req, "{}", last)).await;
            run.send(copy(walked, b, 6, Method::Req, last)).await;
            run.until("the sighting of the late copy", || async {
                sightings_of(&db, walked).await == 2
            })
            .await;
            assert_eq!(
                (
                    verdicts(&run.metrics, "new"),
                    verdicts(&run.metrics, "known")
                ),
                (1, 1)
            );
            assert!(known(&run.map, walked));
            write_map(&run.map).expire(last + HOUR_MS - 1_000);
            assert!(known(&run.map, walked), "the stray holds 1 h");
            let (stage, chain, _) = run.stop();
            stage.await.unwrap();
            chain.await.unwrap().unwrap();
            let rows = format!(
                "SELECT count() FROM events WHERE id = unhex('{}')",
                hex::encode(walked.id.0)
            );
            assert_eq!(count(&db, &rows).await, 1, "no second body");
        }

        // dedupe::open_epoch_holds_a_history_copy (#2070). Property: a history copy of an id that no window covers, a
        // body of the sweep, stays in the map while its epoch is open, whatever the clock; after the acknowledgement
        // it leaves at the first expiry past the pass that last kept it; an epoch that fails takes its ids out at once. Source of truth: docs/spec/collect.md#dedupe-map ("When an id enters": in an open
        // epoch the second copy is only a sighting; the ids of an epoch that fails leave the map). Race: the expiry
        // before the acknowledgement. Restricted: no window at all. Hostile: a clock moved 47 h while the epoch stays
        // open.
        #[test]
        fn open_epoch_holds_a_history_copy() {
            let events = synthetic(2);
            let admitted = |e: &Event| {
                let Report::Copy { copy, .. } = copy(e, RelayId(1), 3, Method::Req, 0) else {
                    panic!("no copy");
                };
                copy
            };
            let mut map = Map::new();
            assert_eq!(map.enter(&admitted(&events[0]), 1, Hold::Window), Seen::New);
            map.expire(47 * HOUR_MS);
            assert!(matches!(map.lookup(&events[0].id), Seen::Known { .. }));
            map.confirm(1);
            map.expire(47 * HOUR_MS);
            assert!(
                matches!(map.lookup(&events[0].id), Seen::Known { .. }),
                "to the next pass"
            );
            map.expire(47 * HOUR_MS + 1_000);
            assert_eq!(map.lookup(&events[0].id), Seen::Unsure);

            assert_eq!(map.enter(&admitted(&events[1]), 2, Hold::Window), Seen::New);
            map.drop_epoch(2);
            assert_eq!(map.lookup(&events[1].id), Seen::Unsure);
        }
    }
}
