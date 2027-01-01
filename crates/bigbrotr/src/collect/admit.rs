//! The admission stage: the reports of the actors become the rows of the chain, and the stage sets W, the receive time up
//! to which it has sent every row that live read.
//!
//! The dedupe map says of each copy whether its body is new; what the map does not know the record is asked, for a copy of
//! the past before it goes on, for one of live by the chain. A copy of live, and each new body, goes to the chain with the
//! row that says where it is. A copy of the past whose body is known goes to its reading alone (`readings`), which asks the
//! record what it has of the relay and says what changed. Nothing here waits for a read of the record.

mod readings;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::Duration;

use bigbrotr_core::pace::OwnHosts;
use bigbrotr_core::permit::{Permit, PoolKind};
use bigbrotr_core::reading::{LooksAt, Reason};
use bigbrotr_core::url::RelayUrl;
use bigbrotr_core::verify::Admitted;
use bigbrotr_core::{EventId, Method, RelayId, Window};
use bigbrotr_net::actor::{Fingerprints, Report, Sinks, Skipped};
use bigbrotr_net::addr;
use bigbrotr_net::look;
use bigbrotr_net::neg::ListPermit;
use bigbrotr_store::Store;
use bigbrotr_store::chain::{Clock, Item, Rows as ToChains};
use bigbrotr_store::dedupe::fallback::{self, Key, Stored};
use bigbrotr_store::dedupe::{KnownId, Recent, Seen, known};
use bigbrotr_store::presence::{self, Copy};
use bigbrotr_store::writer::{Ack, CheckRow, ColdBytes, Lane, Lanes, RelayCheck};
use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::{Instant, MissedTickBehavior};

pub(super) use self::readings::Told;
use self::readings::{Asks, Readings};
use super::evidence::Evidence;
use super::flow::{New, Shares, changed};
use super::heard::Heard;
use super::metrics::AdmitMetrics;
use super::reading::{How, Read as Copies};
use super::rows::Board;
use super::stages::{self, Decided};

/// How often the stage moves W.
const WATERMARK_EVERY: Duration = Duration::from_millis(500);
/// The connections for the check alone that are open at once.
const LOOKS: usize = 100;

/// One connection to a relay, for the check alone (`bigbrotr_net::look`).
pub(super) type Look =
    Arc<dyn Fn(RelayUrl) -> Pin<Box<dyn Future<Output = look::Look> + Send>> + Send + Sync>;
/// W stays this far behind the time of the mark that came back: an actor stamps a frame, admits it on the verify pool
/// (its turn behind at most one copy of each other socket part, then one parse, one id and one signature check: 90 ms
/// for 4,000 parts on 4 threads) and sends the copy. So a copy that asked for its place on the channel after the mark has a
/// receive time after W.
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
/// The copies of a relay that one step of a reading is compared with: about 1 MB here.
const COPIES: usize = 10_000;
/// The reads of these at once: one takes 0.1 to 2 s, 135 MB and a core of ClickHouse.
const COPIES_READS: usize = 2;

/// One known read: the ids of the first list whose body is stored, and what `events` holds of the second, the keys of the
/// bodies that a refetch asked. It answers once the engine answered; the role's read tries again until then.
pub(super) type Read = Arc<dyn Fn(Vec<Key>, Vec<Key>) -> InFlight + Send + Sync>;
type InFlight = Pin<Box<dyn Future<Output = (HashSet<EventId>, Vec<Stored>)> + Send>>;

/// The known read of the ids that a relay announced for a time: those with a stored body. As `Read` else.
pub(super) type Listed = Arc<dyn Fn(Window, Vec<EventId>) -> Found + Send + Sync>;
type Found = Pin<Box<dyn Future<Output = Vec<KnownId>> + Send>>;

/// What the record has of a relay, for a reading, and whether there can be more under the last one. As `Read` else.
pub(super) type Had = Arc<dyn Fn(Asks) -> Compared + Send + Sync>;
type Compared = Pin<Box<dyn Future<Output = (Asks, Vec<Copy>, bool)> + Send>>;

/// The reads of the record that the stage does beside its loop.
#[derive(Clone)]
pub(super) struct Reads {
    pub(super) bodies: Read,
    pub(super) listed: Listed,
    pub(super) had: Had,
}

/// A mark of W on its way to a place on the channel of live (`Stage::mark`).
type Marking = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The dedupe map of the role. The stage is its only writer; the actors only read it, through `fingerprints`.
pub(super) type SharedMap = Arc<RwLock<Recent>>;

/// The fingerprint lookup of the actors: the fingerprint of the verified
/// signature of an id that the map knows. It never waits: while the stage writes the map, the copy gets the full
/// check, which is always right, so no actor waits on the stage for a copy. A fingerprint read here and gone from the
/// map before the copy reaches the stage is still right: it is the fingerprint of a signature that passed the full
/// check for the same id.
pub(super) fn fingerprints(map: &SharedMap) -> Fingerprints {
    let map = Arc::clone(map);
    Arc::new(move |id| map.try_read().ok()?.fingerprint(id))
}

/// What the stage tells the runner, in the order of the reports.
#[derive(Debug)]
pub(super) enum Toward {
    Reading(Told),
    /// The end of a request for richer bodies (`Report::Fetched`).
    Fetched {
        relay: RelayId,
        missed: Vec<EventId>,
        unsent: Vec<EventId>,
        broken: Option<Reason>,
    },
    /// The bodies of such requests that an acknowledged epoch holds, or that no row needs any more.
    Stored(Vec<EventId>),
}

/// The body of a refetch on its way to the disk: received at `recv_ms`, and sent after the W `w_ms`.
struct Refetched {
    id: EventId,
    relay: RelayId,
    recv_ms: i64,
    w_ms: i64,
}

/// What the stage works with.
pub(super) struct Admission {
    pub(super) reads: Reads,
    pub(super) metrics: AdmitMetrics,
    /// The most ids of the known read, waiting and in flight; the copies past it wait.
    pub(super) queue_max: usize,
    pub(super) map: SharedMap,
    /// The seen-on-no-other shares: every copy goes there.
    pub(super) shares: Shares,
    /// Where the runner listens; `None`: nobody does.
    pub(super) runner: Option<mpsc::UnboundedSender<Toward>>,
    /// The relays that were refused, for the rows that share the pause of their host.
    pub(super) refused: Option<mpsc::UnboundedSender<RelayId>>,
    pub(super) board: Board,
    pub(super) tally: stages::Tally,
    /// `None`: the connections of collect give no `checks` rows.
    pub(super) evidence: Option<Evidence>,
    pub(super) heard: Heard,
    /// Connects to a relay for the check alone.
    pub(super) look: Look,
    /// The hosts of the user: their addresses are written nowhere.
    pub(super) own_hosts: OwnHosts,
    /// The time of the seal of an epoch and of W.
    pub(super) clock: Arc<dyn Clock>,
    /// The cold rows of each lane, with the `pinned` time of each relay.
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

/// The reads of the role, as the user of the store, each sent again until ClickHouse answers. They take the store whole:
/// each asks PostgreSQL for a running import, and its one connection answers in the order asked, so a long read of the
/// history runner would hold every copy of history, and its bytes with it.
pub(super) fn reads_of(store: Store) -> Reads {
    let store = Arc::new(store);
    let (of_listed, of_had) = (Arc::clone(&store), Arc::clone(&store));
    let failed = "known read failed; read again after the wait";
    Reads {
        bodies: Arc::new(move |keys: Vec<Key>, refetched: Vec<Key>| {
            let store = Arc::clone(&store);
            Box::pin(async move {
                let known = || known::stored(&store, &keys);
                let known = retry(keys.len(), failed, known).await;
                let levels = || fallback::resolve_levels(&store, &refetched);
                (known, retry(refetched.len(), failed, levels).await)
            })
        }),
        listed: Arc::new(move |window, ids: Vec<EventId>| {
            let store = Arc::clone(&of_listed);
            Box::pin(async move {
                let known = || known::known_ids(&store, window, &ids);
                retry(ids.len(), failed, known).await
            })
        }),
        had: Arc::new(move |asks: Asks| {
            let store = Arc::clone(&of_had);
            Box::pin(async move {
                let failed = "what a relay had is not read; read again after the wait";
                let (copies, is_cut) = match &asks.read {
                    Copies::Under(below, from) => {
                        let span = (*from, *below);
                        let read =
                            || presence::newest(&store, asks.relay, span, &asks.kinds, COPIES);
                        retry(COPIES, failed, read).await
                    }
                    Copies::These(places) => {
                        let read = || presence::these(&store, asks.relay, places);
                        (retry(places.len(), failed, read).await, false)
                    }
                };
                (asks, copies, is_cut)
            })
        }),
    }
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
}

/// Runs until every actor has ended and `stopping` has fired. Then the stage drains both channels, the queue of the
/// known read, the lists and the readings, sets W to the end of the last live reading, and closes the rows of the chain,
/// which commits the last epoch.
///
/// Live comes first: a history report is read only when no live report waits. W speaks of live alone: every
/// `WATERMARK_EVERY` the stage puts a mark on the channel of live, behind the reports that are on it or wait for a
/// place, and W moves when the mark comes back. So neither a history that never pauses nor a live channel that is never
/// empty holds it. The rows go to the chain of their lane, and a report is read only when the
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
    let mut compared: FuturesUnordered<Compared> = FuturesUnordered::new();
    let mut tick = tokio::time::interval(WATERMARK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // The mark that waits for its place on the channel, and whether one is on its way.
    let mut mark: Option<Marking> = None;
    let mut marked = false;
    loop {
        let open = live_open || history_open;
        if !open && s.readings.stop() {
            let _ = s.does();
        }
        if read.is_none() {
            match s.next_read(!open) {
                Ok(next) => read = next,
                Err(Closed) => return,
            }
        }
        if list.is_none() {
            list = s.next_list();
        }
        while compared.len() < COPIES_READS
            && let Some(asks) = s.readings.next_asks()
        {
            compared.push((s.reads.had)(asks));
        }
        if !open && read.is_none() && list.is_none() && s.readings.is_empty() {
            break;
        }
        let done = tokio::select! {
            // The answer of the known read first: it frees the queue, and live copies never wait for it.
            biased;
            found = async { match read.as_mut() { Some(r) => r.await, None => std::future::pending().await } },
                if read.is_some() => {
                read = None;
                s.answered(found)
            }
            // Before the reports, which can always wait: they would hold an answer for good.
            (of, found) = async { match list.as_mut() { Some(l) => l.await, None => std::future::pending().await } },
                if list.is_some() => {
                list = None;
                s.listed(of, found);
                s.does()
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
                s.looks.abort_all();
                Ok(())
            }
            Some(Ok((relay, look))) = s.looks.join_next(), if !s.looks.is_empty() => s.looked(relay, &look),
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
                    s.tick(at_ms)
                }
                Some(r) => s.take(r),
                None => {
                    live_open = false;
                    Ok(())
                }
            },
            // Before what history reports: it gives memory back, and an actor waits for it.
            Some((asks, copies, is_cut)) = async { rows.room(Lane::Bulk).await; compared.next().await },
                if !compared.is_empty() => {
                s.readings.known(&asks, &copies, is_cut);
                s.does()
            }
            report = async { rows.room(Lane::Bulk).await; history.recv().await }, if history_open => match report {
                Some(r) => s.take(r),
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
    // Every actor has ended, and with it every reading: each row it read is above, so W is the end of the last one of live.
    // The `live` row of each bucket in progress: every actor reported its own at its end.
    let last = s.last_end_ms;
    let rest = s.evidence.as_mut().map(Evidence::rest);
    s.stood();
    if s.checks(rest.into_iter().flatten()).is_ok() {
        let _ = s.advance(last);
    }
    if let Some(readings) = s.tally.readings(s.clock.now_ms(), true) {
        readings.log();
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

/// What a relay announced of a time, in the line for its known read.
struct List {
    of: u64,
    window: Window,
    ids: Vec<EventId>,
    gone: Vec<EventId>,
    room: ListPermit,
    reply: oneshot::Sender<Vec<EventId>>,
}

/// The known read of a list, with the list.
type Listing = Pin<Box<dyn Future<Output = (List, Vec<KnownId>)> + Send>>;

/// What a copy is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Of {
    Live,
    /// A reading of the past.
    Past(u64),
    /// A body that the runner asked for: the key read says whether it is richer than the stored one (`Stage::raise`).
    Refetch,
}

/// A copy with the permit of its bytes.
struct Pending {
    copy: Admitted,
    permit: Permit,
    of: Of,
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
    /// A copy of live, of an id that the map lacks: no read, and the chain asks the record.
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

struct Stage {
    chains: ToChains,
    w_ms: i64,
    readings: Readings,
    /// The end of the last live reading.
    last_end_ms: i64,
    map: SharedMap,
    /// The tags of the new ids that no acknowledgement has confirmed yet (`Stage::confirm`), each with the receive
    /// time of its last copy of each relay in each lane. The tag of an id is the last W that the stage sent before its
    /// copy: an epoch that carries a higher W was sealed after the chain took the copy.
    tags: BTreeMap<u64, Lanes<HashMap<RelayId, i64>>>,
    /// `Admission::cold`.
    cold: Lanes<watch::Receiver<ColdBytes>>,
    reads: Reads,
    /// The lists that wait for their known read.
    lists: VecDeque<List>,
    /// The ids that a relay announced and is asked for, with the relays that are.
    flies: HashMap<EventId, HashSet<RelayId>>,
    metrics: AdmitMetrics,
    queue_max: usize,
    /// Copies for the next known read.
    queue: Vec<Pending>,
    /// Copies of the read in flight.
    asked: Vec<Pending>,
    /// When the read in flight, or the last one, began, and when the next one may begin (`next_read`).
    read_began: Instant,
    read_at: Instant,
    /// The tags of the known read in flight, and of that of a list (`confirm`).
    reading: Option<u64>,
    listing: Option<u64>,
    /// History copies that found the queue full: history waits.
    waiting: VecDeque<Pending>,
    /// The bytes of the copies in `queue`, `asked` and `waiting`.
    held_bytes: u64,
    /// The bodies of refetches that no acknowledged epoch is known to hold.
    refetched: Vec<Refetched>,
    /// Of each reading that runs, the rejects that the day of its relay has already.
    rejected: HashMap<(RelayId, bool), BTreeMap<String, u32>>,
    shares: Shares,
    runner: Option<mpsc::UnboundedSender<Toward>>,
    refused: Option<mpsc::UnboundedSender<RelayId>>,
    board: Board,
    tally: stages::Tally,
    evidence: Option<Evidence>,
    heard: Heard,
    own_hosts: OwnHosts,
    look: Look,
    looks: JoinSet<(RelayId, look::Look)>,
    clock: Arc<dyn Clock>,
}

impl Stage {
    fn new(chains: ToChains, admission: Admission) -> Stage {
        Stage {
            chains,
            w_ms: 0,
            readings: Readings::default(),
            last_end_ms: 0,
            map: admission.map,
            tags: BTreeMap::new(),
            cold: admission.cold,
            reads: admission.reads,
            lists: VecDeque::new(),
            flies: HashMap::new(),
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
            refetched: Vec::new(),
            rejected: HashMap::new(),
            shares: admission.shares,
            runner: admission.runner,
            refused: admission.refused,
            board: admission.board,
            tally: admission.tally,
            evidence: admission.evidence,
            heard: admission.heard,
            look: admission.look,
            looks: JoinSet::new(),
            own_hosts: admission.own_hosts,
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

    fn take(&mut self, r: Report) -> Result<(), Closed> {
        match r {
            // Its own, which the loop takes from the channel (`stage`).
            Report::Mark { .. } => return Ok(()),
            Report::Copy { copy, permit } => self.copy(copy, permit)?,
            Report::Skipped(k) => self.skipped(&k),
            Report::Began(b) => {
                self.rejected
                    .insert((b.relay, b.looks_at == LooksAt::Live), BTreeMap::new());
                self.readings.began(b);
            }
            Report::Settled { relay, settled } => self.readings.settled(relay, settled),
            Report::Announced {
                relay,
                window,
                ids,
                gone,
                room,
                reply,
            } => {
                // An actor begins each reading before it reports on it.
                if let Some(of) = self.readings.of(relay) {
                    self.lists.push_back(List {
                        of,
                        window,
                        ids,
                        gone,
                        room,
                        reply,
                    });
                }
            }
            Report::Judge {
                from,
                not_given,
                so_far,
                reply,
                ..
            } => {
                self.rejects(so_far.relay, false, &so_far.rejected, so_far.ended_ms);
                self.readings.judge(so_far, from, not_given, reply);
            }
            Report::SoFar(e) => {
                self.rejects(e.relay, true, &e.rejected, e.ended_ms);
                self.readings.so_far(&e);
            }
            Report::Ended(e) => {
                let is_live = e.looks_at == LooksAt::Live;
                self.rejects(e.relay, is_live, &e.rejected, e.ended_ms);
                self.rejected.remove(&(e.relay, is_live));
                if is_live {
                    self.last_end_ms = self.last_end_ms.max(e.ended_ms);
                } else {
                    self.flies.retain(|_, relays| {
                        relays.remove(&e.relay);
                        !relays.is_empty()
                    });
                }
                let rows = self.heard.ended(&e);
                self.relay_checks(rows)?;
                self.tally.ended(e.end);
                self.readings.ended(e);
            }
            Report::Fetched {
                relay,
                missed,
                unsent,
                broken,
                rejected,
            } => {
                self.count_rejects(&rejected);
                self.board.rejected(relay, self.clock.now_ms(), &rejected);
                self.tell(Toward::Fetched {
                    relay,
                    missed,
                    unsent,
                    broken,
                });
            }
            Report::Dial(d) => {
                if let (addr::Kind::Live, Ok(o)) = (d.kind, &d.outcome) {
                    self.board.reached(d.relay, o.peer.map(|p| p.ip()));
                }
                let row = self.host(d.relay).map(|(e, host)| e.dial(&d, host));
                self.checks(row)?;
                if let Some(place) = self.board.place(d.relay) {
                    let rows = self.heard.dialled(&d, place);
                    self.relay_checks(rows)?;
                }
            }
            Report::Answered {
                relay, ms, answer, ..
            } => {
                let row = self.host(relay);
                let row = row.and_then(|(e, host)| e.answered(relay, host, ms, &answer));
                self.checks(row)?;
                let rows = self.heard.answered(relay, ms, &answer);
                self.relay_checks(rows)?;
            }
            Report::Delivered(d) => {
                if let Some((e, host)) = self.host(d.relay) {
                    e.delivered(&d, host);
                }
                let rows = self.heard.delivered(&d);
                self.relay_checks(rows)?;
            }
            // The actor paused the host in its table already; the rows share that pause.
            Report::Refused { relay, .. } => {
                if let Some(rows) = &self.refused {
                    let _ = rows.send(relay);
                }
            }
        }
        self.does()
    }

    /// Does what the readings say, in their order.
    fn does(&mut self) -> Result<(), Closed> {
        let out = self.readings.take();
        for item in out.items {
            self.send(item)?;
        }
        out.told
            .into_iter()
            .for_each(|told| self.tell(Toward::Reading(told)));
        Ok(())
    }

    fn tell(&self, t: Toward) {
        if let Some(runner) = &self.runner {
            // A runner that ended reads nothing.
            let _ = runner.send(t);
        }
    }

    /// One admitted copy. One of live waits for no read: with an id that the map does not know it goes to the chain as
    /// `Seen::Unsure`, which asks the record before the bodies of its epoch. One of the past then waits for the known read.
    fn copy(&mut self, copy: Admitted, permit: Permit) -> Result<(), Closed> {
        let of = match (permit.kind(), self.readings.of(copy.relay())) {
            (PoolKind::Live, _) => Of::Live,
            (_, Some(of)) => Of::Past(of),
            (_, None) => Of::Refetch,
        };
        if copy.method() == Method::Live {
            self.tally.live(copy.recv_ms());
        }
        self.metrics
            .count("extra_key", u64::from(copy.extra_keys()));
        let is_unsure = read_map(&self.map).lookup(&copy.event().id) == Seen::Unsure;
        let p = Pending { copy, permit, of };
        match of {
            Of::Live if is_unsure => self.write(p, By::Unchecked),
            Of::Live => self.write(p, By::Map),
            Of::Past(_) if !is_unsure => self.write(p, By::Map),
            Of::Past(of) => {
                self.readings.waits(of);
                self.queue_or_wait(p);
                Ok(())
            }
            Of::Refetch => {
                self.queue_or_wait(p);
                Ok(())
            }
        }
    }

    /// A copy of a stored kind at `skip`: its id enters the map as skipped when it is the SHA-256 of its content, so a relay
    /// that announces it is not asked for it. Its permit drops here.
    fn skipped(&mut self, k: &Skipped) {
        if write_map(&self.map).skip(&k.event) && self.readings.of(k.relay).is_none() {
            self.tell(Toward::Stored(vec![k.event.id]));
        }
    }

    /// The known read of the next list that the map cannot tell whole.
    fn next_list(&mut self) -> Option<Listing> {
        let list = self.lists.pop_front()?;
        let map = read_map(&self.map);
        let unsure = list.ids.iter().copied();
        let unsure: Vec<EventId> = unsure
            .filter(|id| map.lookup(id) == Seen::Unsure && !map.skipped(id))
            .collect();
        drop(map);
        self.listing = Some(self.tag());
        let found = (self.reads.listed)(list.window, unsure);
        Some(Box::pin(async move { (list, found.await) }))
    }

    /// `found`: the ids of `list` that the record knows. The map knows others, which came meanwhile or before; a skipped id
    /// is wanted from nobody; the actor asks for the rest.
    fn listed(&mut self, list: List, found: Vec<KnownId>) {
        self.listing = None;
        let found: HashMap<EventId, KnownId> = found.into_iter().map(|k| (k.id(), k)).collect();
        let (mut known, mut lacks) = (Vec::new(), Vec::new());
        let map = read_map(&self.map);
        for id in list.ids {
            match map.known_id(&id).or_else(|| found.get(&id).copied()) {
                Some(k) => known.push(k),
                None if map.skipped(&id) => {}
                None => lacks.push(id),
            }
        }
        drop(map);
        let at_ms = self.clock.now_ms();
        let announced = (known, list.gone);
        self.readings
            .announced((list.of, list.window), announced, list.room, at_ms);
        if let Some(relay) = self.readings.relay(list.of) {
            for id in &lacks {
                self.flies.entry(*id).or_default().insert(relay);
            }
        }
        let _ = list.reply.send(lacks);
    }

    /// A copy that the map did not know.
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
    fn next_read(&mut self, last: bool) -> Result<Option<InFlight>, Closed> {
        if self.queue.is_empty() || !self.asked.is_empty() || (self.rests() && !last) {
            return Ok(None);
        }
        self.look_again()?;
        self.asked = std::mem::take(&mut self.queue);
        if self.asked.is_empty() {
            return Ok(None);
        }
        let keys = |refetch: bool| {
            let of = self
                .asked
                .iter()
                .filter(|p| (p.of == Of::Refetch) == refetch);
            of.map(|p| Key::of(p.copy.event())).collect()
        };
        self.read_began = Instant::now();
        self.reading = Some(self.tag());
        Ok(Some((self.reads.bodies)(keys(false), keys(true))))
    }

    /// The copies in the queue and those that wait for room take no read when the map tells their id now.
    fn look_again(&mut self) -> Result<(), Closed> {
        for p in std::mem::take(&mut self.queue) {
            if let Some(p) = self.told_now(p)? {
                self.queue.push(p);
            }
        }
        while self.queue.len() < self.queue_max
            && let Some(p) = self.waiting.pop_front()
        {
            if let Some(p) = self.told_now(p)? {
                self.queue.push(p);
            }
        }
        self.gauge();
        self.does()
    }

    /// The answer of the read in flight: an id with a stored body is a known copy that needed the read; any other
    /// enters the map as new, so of two copies of one id in the batch only the first brings the body and the map answers
    /// the second. Then the others are looked up again: the later copies of a new id are no copies of a known id that
    /// needed the engine. A body that a refetch asked takes `stored` (`raise`).
    fn answered(&mut self, (known, stored): (HashSet<EventId>, Vec<Stored>)) -> Result<(), Closed> {
        let stored: HashMap<EventId, Stored> =
            stored.into_iter().map(|s| (EventId(s.id), s)).collect();
        let rest = (self.read_began.elapsed() * READ_REST).min(READ_RETRY_MAX);
        self.read_at = Instant::now() + rest;
        self.reading = None;
        for p in std::mem::take(&mut self.asked) {
            let of = p.of;
            self.held_bytes = self.held_bytes.saturating_sub(p.permit.bytes());
            if of == Of::Refetch {
                let stored = stored.get(&p.copy.event().id);
                self.raise(p, stored)?;
            } else if known.contains(&p.copy.event().id) {
                let seen = write_map(&self.map).stored(&p.copy);
                self.send_copy(p, seen, None, By::Read)?;
            } else {
                let seen = self.enter(&p);
                self.send_copy(p, seen, None, By::Absent)?;
            }
            self.waited(of);
        }
        self.look_again()
    }

    fn waited(&mut self, of: Of) {
        if let Of::Past(of) = of {
            self.readings.waited(of);
        }
    }

    /// A body that a refetch asked, with what `events` holds of its id: a richer body than the stored one goes with the
    /// stored insert day, any other says only that the relay has it. An id with no stored body, as after a prune, writes
    /// nothing: only its row goes. The map gets no entry, as a refetch can ask every id of a kind.
    fn raise(&mut self, p: Pending, stored: Option<&Stored>) -> Result<(), Closed> {
        let e = p.copy.event();
        let seen = read_map(&self.map).lookup(&e.id);
        let seen = match seen {
            // In an open epoch, when the read did not find it.
            known @ Seen::Known { .. } => known,
            _ if stored.is_some() => Seen::Known { sig8: None },
            _ => {
                self.tell(Toward::Stored(vec![e.id]));
                return Ok(());
            }
        };
        let raised = stored.and_then(|s| s.raised_by(p.copy.level()));
        self.refetched.push(Refetched {
            id: e.id,
            relay: p.copy.relay(),
            recv_ms: p.copy.recv_ms(),
            w_ms: self.w_ms,
        });
        self.send_copy(p, seen, raised, By::Map)
    }

    /// A copy that waits for a read: when the map tells its id now, it needs no read and goes on; else it comes back. The
    /// body of a refetch always needs the read.
    fn told_now(&mut self, p: Pending) -> Result<Option<Pending>, Closed> {
        let id = p.copy.event().id;
        if p.of == Of::Refetch || read_map(&self.map).lookup(&id) == Seen::Unsure {
            return Ok(Some(p));
        }
        let of = p.of;
        self.held_bytes = self.held_bytes.saturating_sub(p.permit.bytes());
        self.write(p, By::Map)?;
        self.waited(of);
        Ok(None)
    }

    /// A copy whose verdict is known or new by the map: it enters the map (a known id takes the fingerprint
    /// of this verified signature when it had none) and goes to the chain.
    fn write(&mut self, p: Pending, by: By) -> Result<(), Closed> {
        let seen = self.enter(&p);
        self.send_copy(p, seen, None, by)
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

    /// The copy goes on: to the chain, and one of the past to its reading. One of the past whose body is known goes to its
    /// reading alone.
    ///
    /// The permit goes with it: it holds the bytes of the rows until their epoch is acknowledged, or until they are written
    /// when they wait in a cold buffer while the total holds. `raised`: the insert day of the poorer stored row that this
    /// body makes richer.
    fn send_copy(
        &mut self,
        p: Pending,
        seen: Seen,
        raised: Option<u16>,
        by: By,
    ) -> Result<(), Closed> {
        let now = self.clock.now_ms();
        let how = by.decided(seen);
        let e = p.copy.event();
        let (relay, id, at, kind) = (p.copy.relay(), e.id, e.created_at, e.kind);
        let pubkey = e.pubkey;
        self.shares.copy(
            relay,
            &id,
            p.copy.method(),
            (seen == Seen::New).then_some(New {
                created_at: at,
                unsure: how == Decided::Unsure,
            }),
            now,
        );
        let is_asked = self.flies.get(&id).is_some_and(|r| r.contains(&relay));
        match how {
            Decided::Map | Decided::Read => {
                self.metrics.count("known", 1);
                if is_asked {
                    self.metrics.repeated_bytes.inc_by(p.permit.bytes());
                }
            }
            Decided::New => self.metrics.count("new", 1),
            // The chain decides it (`acknowledged`).
            Decided::Unsure => {}
        }
        // Before the copy goes: the W that covers it goes after it.
        self.tally.copy(now, p.copy.recv_ms(), how);
        if let Of::Past(of) = p.of {
            let is_new = seen == Seen::New;
            let came = if is_new {
                How::New
            } else {
                How::Served(pubkey)
            };
            self.readings
                .came(of, (at, id), kind, came, p.copy.recv_ms());
            if !is_new {
                return Ok(());
            }
        }
        let item = match (raised, seen, by) {
            (Some(day), ..) => Item::Raised(p.copy, day, p.permit),
            // No read checked it: the chain reads whether `events` holds its body.
            (None, Seen::New, By::Unchecked) => Item::Copy(p.copy, Seen::Unsure, p.permit),
            (None, ..) => Item::Copy(p.copy, seen, p.permit),
        };
        self.send(item)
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
    /// row, is written too. So a tag below `w_ms` whose copies are written in both lanes is done, and the map may drop its
    /// ids (`Recent::turn`). The epoch number cannot tell this: an id that enters while an epoch is in flight goes into the
    /// next one, and the stage reads only the newest acknowledgement. The same rule tells the bodies of a refetch, which go
    /// in the lane of history: their rows in `refetch` go after it.
    fn confirm(&mut self, lane: Lane, w_ms: i64) {
        let below = u64::try_from(w_ms).unwrap_or(0);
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
        if lane == Lane::Bulk {
            let over = |r: &mut Refetched| r.w_ms < w_ms && out(&r.relay, r.recv_ms);
            let stored: Vec<EventId> = self.refetched.extract_if(.., over).map(|r| r.id).collect();
            if !stored.is_empty() {
                self.tell(Toward::Stored(stored));
            }
        }
    }

    fn tick(&mut self, now: i64) -> Result<(), Closed> {
        let due = self.evidence.as_mut().map(Evidence::due);
        self.checks(due.into_iter().flatten())?;
        self.heard.tick(now);
        let board = &self.board;
        let due = (self.heard).due(now, LOOKS, board.relays(), |relay| board.url(relay));
        for (relay, url) in due {
            let look = (self.look)(url);
            self.looks.spawn(async move { (relay, look.await) });
        }
        self.stood();
        self.advance(now - GRACE_MS)
    }

    /// Moves W forward to `w_ms`: the chain puts it in the epoch that it seals next.
    fn advance(&mut self, w_ms: i64) -> Result<(), Closed> {
        if w_ms <= self.w_ms {
            return Ok(());
        }
        self.w_ms = w_ms;
        self.send(Item::Watermark(w_ms))
    }

    /// The evidence state and the registry host of `relay`, when collect writes `checks` rows and the relay has a host.
    fn host(&mut self, relay: RelayId) -> Option<(&mut Evidence, u32)> {
        let host = self.board.host(relay)?;
        Some((self.evidence.as_mut()?, host))
    }

    /// `checks` rows of the connections of collect: into the open epoch.
    fn checks(&self, rows: impl IntoIterator<Item = CheckRow>) -> Result<(), Closed> {
        let mut rows = rows.into_iter();
        rows.try_for_each(|row| self.send(Item::Check(Box::new(row))))
    }

    fn looked(&mut self, relay: RelayId, look: &look::Look) -> Result<(), Closed> {
        let place = self.board.place(relay);
        let now_ms = self.clock.now_ms();
        let rows = self.heard.looked(relay, look, place, now_ms);
        self.relay_checks(rows)
    }

    /// How the relays stand now, for the next tick of the rows.
    fn stood(&mut self) {
        let changed = self.heard.changed();
        self.board.standings().extend(changed);
    }

    fn relay_checks(&self, rows: Vec<RelayCheck>) -> Result<(), Closed> {
        let mut rows = rows.into_iter();
        rows.try_for_each(|mut row| {
            let url = self.board.url(row.relay);
            if url.is_none_or(|url| self.own_hosts.hold(&url)) {
                row.ip = None;
            }
            self.send(Item::RelayCheck(Box::new(row)))
        })
    }

    fn send(&self, item: Item) -> Result<(), Closed> {
        self.chains.send(item).map_err(|_| Closed)
    }

    /// What a reading rejected since it said so last counts now, and in the UTC day of `at_ms`: one of live lasts a day.
    fn rejects(&mut self, relay: RelayId, is_live: bool, all: &BTreeMap<String, u32>, at_ms: i64) {
        let before = self.rejected.entry((relay, is_live)).or_default();
        let since = |(why, n): (&String, &u32)| {
            let n = n.saturating_sub(before.get(why).copied().unwrap_or(0));
            (n > 0).then(|| (why.clone(), n))
        };
        let new: BTreeMap<String, u32> = all.iter().filter_map(since).collect();
        before.clone_from(all);
        self.count_rejects(&new);
        self.board.rejected(relay, at_ms, &new);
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

/// The map to read. No guard of it lives across an await, so the stage never holds the map while it waits. A panic
/// aborts a release build, so only a test can see the lock poisoned.
pub(super) fn read_map(map: &SharedMap) -> RwLockReadGuard<'_, Recent> {
    map.read().unwrap_or_else(PoisonError::into_inner)
}

/// The map to change; the actors' lookups give the full check until the guard drops.
pub(super) fn write_map(map: &SharedMap) -> RwLockWriteGuard<'_, Recent> {
    map.write().unwrap_or_else(PoisonError::into_inner)
}
